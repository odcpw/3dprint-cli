//! Revision-bound saved-view polygons: exact pixel IDs or neutral continuous
//! centroid visibility. Neither mode claims whole-face visibility or semantics.
use super::camera::{Camera, CameraFrame, dot, sub};
use super::mesh::{ModelAsset, ModelError, ModelResult};
use super::observation::{
    ModelBinding, ObservationLimits, PresentedImage, VerifiedView, read_bound_view,
};
use super::pick::{PickOptions, PickResult, SavedSample, pick};
use super::select::FaceSet;
use super::spatial::{FaceRef, SpatialIndex, SpatialLimits};
use serde::{Deserialize, Serialize};
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

pub const SCHEMA: &str = "3dp/model-view-polygon-request/1";
const PIXEL_RULE: &str = "Strictly interior top-left pixel centres (x+0.5,y+0.5) supply original full-resolution visible face IDs; exact polygon-boundary centres are excluded.";
const FACE_SCOPE: &str = "Whole returned source faces may extend beyond the polygon and may contain invisible regions; only sampled pixels assert visibility. Representative CPU picks do not certify every pixel.";
const CENTROID_RULE: &str = "Each included full-resolution source face has a world centroid strictly inside the top-left pixel polygon and an unambiguous nearest clipped CPU camera ray at that continuous image location.";
const CENTROID_SCOPE: &str = "Whole returned source faces may extend outside the polygon or have hidden portions. Only the face centroid is tested; faces whose centroids fall outside are absent even when other portions intersect.";
// Covers bounded diagnostics, examples, polygon/provenance copies and small ray scratch
// outside the explicit face/pixel/spatial arrays.
const METADATA_ALLOWANCE_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewPolygonMode {
    #[default]
    CentroidVisible,
    PixelIds,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewPolygonRequest {
    pub schema: String,
    pub observation: PathBuf,
    pub manifest_sha256: String,
    pub model: ModelBinding,
    pub view: String,
    pub image: PresentedImage,
    pub polygon: Vec<[f64; 2]>,
    #[serde(default)]
    pub mode: ViewPolygonMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ViewPolygonLimits {
    pub observation: ObservationLimits,
    pub spatial: SpatialLimits,
    /// Node-work allowance for building the shared BVH, independent of each ray's
    /// `spatial.max_node_visits` allowance.
    pub max_index_node_visits: u64,
    pub pick: PickOptions,
    pub max_polygon_vertices: usize,
    pub max_pixels: u64,
    pub max_selected_faces: usize,
    pub max_bytes: u64,
    pub max_input_bytes: u64,
    pub max_work_steps: u64,
    pub max_centroid_candidate_tests: u64,
    pub max_centroid_node_visits: u64,
    pub max_elapsed_ms: u64,
    pub max_examples: usize,
    pub max_representative_picks: usize,
    pub boundary_margin_px: f64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}
impl Default for ViewPolygonLimits {
    fn default() -> Self {
        let mut spatial = SpatialLimits::default();
        spatial.max_candidate_tests = 100_000;
        spatial.max_node_visits = 1_000_000;
        Self {
            observation: ObservationLimits::default(),
            spatial,
            max_index_node_visits: SpatialLimits::default().max_node_visits,
            pick: PickOptions::default(),
            max_polygon_vertices: 128,
            max_pixels: 4_194_304,
            max_selected_faces: 100_000,
            max_bytes: 512 * 1024 * 1024,
            max_input_bytes: 256 * 1024 * 1024,
            max_work_steps: 256_000_000,
            max_centroid_candidate_tests: 64_000_000,
            max_centroid_node_visits: 128_000_000,
            max_elapsed_ms: 30_000,
            max_examples: 16,
            max_representative_picks: 16,
            boundary_margin_px: 0.75,
            cancellation: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LocatedViewDiagnostic {
    pub kind: String,
    pub pixel: [u32; 2],
    pub face: Option<FaceRef>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RepresentativePick {
    Unique {
        pixel: [u32; 2],
        face: FaceRef,
        position_mm: [f64; 3],
    },
    Ambiguous {
        pixel: [u32; 2],
        face: FaceRef,
        candidates: usize,
        reasons: Vec<String>,
    },
    Background {
        pixel: [u32; 2],
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct CentroidProof {
    pub face: FaceRef,
    pub pixel: [f64; 2],
    pub position_mm: [f64; 3],
    pub depth_mm: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewPolygonProvenance {
    pub schema: &'static str,
    pub model: ModelBinding,
    pub observation: PathBuf,
    pub manifest_sha256: String,
    pub implementation_sha256: String,
    pub image_sha256: String,
    pub view: String,
    pub mode: ViewPolygonMode,
    pub camera: Camera,
    pub pixel_origin: &'static str,
    pub polygon: Vec<[f64; 2]>,
    pub pixel_rule: &'static str,
    pub face_scope: &'static str,
    pub polygon_inside_pixels: u64,
    pub foreground_pixels: u64,
    pub background_pixels: u64,
    pub boundary_centres_excluded: u64,
    pub near_boundary_pixels: u64,
    pub selected_faces: u64,
    pub membership_sha256: String,
    pub representative_picks: Vec<RepresentativePick>,
    pub centroid_examples: Vec<CentroidProof>,
    pub centroid_tested_faces: u64,
    pub centroid_occluded_faces: u64,
    pub centroid_tied_faces: u64,
    /// Centroid rays whose numerical result was unresolved and therefore excluded.
    pub centroid_unresolved_faces: u64,
    /// `not_a_centroid_query`, `all_centroids_resolved`, or
    /// `partial_unresolved_centroids`; this never asserts whole-face visibility.
    pub centroid_visibility_coverage: &'static str,
    pub centroid_outside_faces: u64,
    pub centroid_candidate_tests: u64,
    pub centroid_node_visits: u64,
    pub cpu_checked_faces: u64,
    pub representative_faces_unchecked: u64,
    pub ambiguous_representatives: u64,
    pub diagnostics: Vec<LocatedViewDiagnostic>,
    pub diagnostics_truncated: bool,
    pub work_steps: u64,
}

#[derive(Debug, Clone)]
pub struct ViewPolygonSelection {
    pub set: FaceSet,
    pub provenance: ViewPolygonProvenance,
}

#[derive(Clone, Copy)]
struct FacePixel {
    face: FaceRef,
    pixel: [u32; 2],
    margin_px: f64,
}

struct Work<'a> {
    start: Instant,
    limits: &'a ViewPolygonLimits,
    steps: u64,
}
impl Work<'_> {
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(error(
                "selection_view_cancelled",
                "cancellation",
                "Visible polygon selection was cancelled.",
                130,
            ));
        }
        if self.limits.max_elapsed_ms == 0
            || self.start.elapsed().as_millis() >= u128::from(self.limits.max_elapsed_ms)
        {
            return Err(budget(
                "max_elapsed_ms",
                "Visible polygon selection exceeded the total deadline.",
            ));
        }
        Ok(())
    }
    fn charge(&mut self, units: u64) -> ModelResult<()> {
        let old = self.steps;
        self.steps = self
            .steps
            .checked_add(units)
            .ok_or_else(|| budget("max_work_steps", "Work count overflow."))?;
        if self.steps > self.limits.max_work_steps {
            return Err(budget(
                "max_work_steps",
                "Visible polygon selection exceeded CPU work budget.",
            ));
        }
        if self.steps / 4096 != old / 4096 || units == 0 {
            self.check()?;
        }
        Ok(())
    }
    fn remaining_ms(&self) -> ModelResult<u64> {
        self.check()?;
        let elapsed = self.start.elapsed().as_millis();
        Ok(u64::try_from((u128::from(self.limits.max_elapsed_ms) - elapsed).max(1)).unwrap_or(1))
    }
}

fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Keep this selection unresolved; use the original bound image or request a closer view with explicit budgets.".into();
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    error("selection_view_invalid", field, message, 2)
}
fn conflict(field: &str, message: impl Into<String>) -> ModelError {
    error("selection_view_stale", field, message, 5)
}
fn budget(field: &str, message: impl Into<String>) -> ModelError {
    error("selection_view_budget_exceeded", field, message, 2)
}
fn visibility_mismatch(pixel: [u32; 2], cause: &ModelError) -> ModelError {
    let mut e = error(
        "selection_view_visibility_mismatch",
        "image",
        format!(
            "Saved visibility at pixel ({},{}) disagrees with the full-resolution CPU surface: {}",
            pixel[0], pixel[1], cause.message
        ),
        2,
    );
    e.hint="Keep this polygon selection unresolved. Source-colour MASK or overlapping surfaces can differ from geometry-only CPU rays; request a neutral saved view with the same model/camera and repeat. Do not turn a mismatched or ambiguous pixel into a confident seed.".into();
    e
}

fn neutral_required() -> ModelError {
    let mut e = error(
        "selection_view_appearance_unsupported",
        "mode",
        "Continuous centroid visibility requires a neutral saved observation; source-colour MASK visibility has no matching CPU alpha ray rule.",
        2,
    );
    e.hint = "Create a neutral saved view with the exact bound model and camera, then repeat centroid_visible. Do not use a source-colour ID as a continuous-geometry visibility proof.".into();
    e
}

fn build_index(asset: &ModelAsset, limits: &SpatialLimits) -> ModelResult<SpatialIndex> {
    SpatialIndex::build(asset, limits).map_err(|mut e| {
        if e.code == "spatial_budget_exceeded" && e.field.as_deref() == Some("max_node_visits") {
            e.field = Some("max_index_node_visits".into());
            e.message = "Spatial index build exceeds max_index_node_visits.".into();
        }
        e
    })
}

fn validate_face_table(
    asset: &ModelAsset,
    table: &[FaceRef],
    work: &mut Work<'_>,
) -> ModelResult<()> {
    for (i, face) in table.iter().enumerate() {
        work.charge(1)?;
        let object = asset.objects.get(face.object).ok_or_else(|| {
            conflict(
                "face_table",
                format!(
                    "Saved face-table entry {i} names absent object {}.",
                    face.object
                ),
            )
        })?;
        if object.mesh != face.mesh
            || asset
                .meshes
                .get(face.mesh)
                .is_none_or(|mesh| face.face >= mesh.triangles.len())
        {
            return Err(conflict(
                "face_table",
                format!(
                    "Saved face-table entry {i} does not name a face of the current object and mesh."
                ),
            ));
        }
    }
    Ok(())
}

fn checked_bytes(count: u64, width: u64) -> ModelResult<u64> {
    count
        .checked_mul(width)
        .ok_or_else(|| budget("max_bytes", "Selection byte count overflow."))
}
fn memory(used: u64, add: u64, limit: u64) -> ModelResult<u64> {
    let total = used
        .checked_add(add)
        .ok_or_else(|| budget("max_bytes", "Selection memory count overflow."))?;
    if total > limit {
        Err(budget(
            "max_bytes",
            format!("Selection needs {total} bytes; max_bytes is {limit}."),
        ))
    } else {
        Ok(total)
    }
}
fn reserve<T>(vec: &mut Vec<T>, extra: usize) -> ModelResult<()> {
    vec.try_reserve_exact(extra)
        .map_err(|_| budget("max_bytes", "Cannot reserve bounded selection buffer."))
}

fn polygon_valid(
    polygon: &[[f64; 2]],
    width: u32,
    height: u32,
    work: &mut Work<'_>,
) -> ModelResult<()> {
    let n = polygon.len();
    if n < 3 || n > work.limits.max_polygon_vertices {
        return Err(invalid(
            "polygon",
            "Require 3..=max_polygon_vertices vertices.",
        ));
    }
    for i in 0..n {
        work.charge(1)?;
        let p = polygon[i];
        let q = polygon[(i + 1) % n];
        if !p.iter().all(|v| v.is_finite())
            || p[0] < 0.
            || p[1] < 0.
            || p[0] > f64::from(width)
            || p[1] > f64::from(height)
        {
            return Err(invalid(
                "polygon",
                format!("Vertex {i} must be finite and inside the original image frame."),
            ));
        }
        if p == q {
            return Err(invalid(
                "polygon",
                format!("Edge {i} has repeated endpoints."),
            ));
        }
    }
    let mut twice_area = 0.0;
    for i in 0..n {
        let a = polygon[i];
        let b = polygon[(i + 1) % n];
        twice_area += a[0] * b[1] - b[0] * a[1];
        let c = polygon[(i + 2) % n];
        let u = [b[0] - a[0], b[1] - a[1]];
        let v = [c[0] - b[0], c[1] - b[1]];
        if cross(u, v) == 0. && u[0] * v[0] + u[1] * v[1] < 0. {
            return Err(invalid(
                "polygon",
                format!("Edges meeting at vertex {} backtrack.", (i + 1) % n),
            ));
        }
    }
    if twice_area == 0. || !twice_area.is_finite() {
        return Err(invalid(
            "polygon",
            "Polygon has zero or unrepresentable signed area.",
        ));
    }
    for i in 0..n {
        for j in i + 1..n {
            work.charge(1)?;
            if j == i + 1 || (i == 0 && j == n - 1) {
                continue;
            }
            if segments_intersect(
                polygon[i],
                polygon[(i + 1) % n],
                polygon[j],
                polygon[(j + 1) % n],
            ) {
                return Err(invalid(
                    "polygon",
                    format!("Edges {i} and {j} intersect or touch."),
                ));
            }
        }
    }
    Ok(())
}
fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}
fn orientation(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    cross([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]])
}
fn on_segment(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> bool {
    orientation(a, b, p) == 0.
        && p[0] >= a[0].min(b[0])
        && p[0] <= a[0].max(b[0])
        && p[1] >= a[1].min(b[1])
        && p[1] <= a[1].max(b[1])
}
fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let o1 = orientation(a, b, c);
    let o2 = orientation(a, b, d);
    let o3 = orientation(c, d, a);
    let o4 = orientation(c, d, b);
    (o1 == 0. && on_segment(a, b, c))
        || (o2 == 0. && on_segment(a, b, d))
        || (o3 == 0. && on_segment(c, d, a))
        || (o4 == 0. && on_segment(c, d, b))
        || ((o1 > 0.) != (o2 > 0.) && (o3 > 0.) != (o4 > 0.))
}

fn edge_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let length2 = d[0] * d[0] + d[1] * d[1];
    let t = (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / length2).clamp(0., 1.);
    (p[0] - (a[0] + t * d[0])).hypot(p[1] - (a[1] + t * d[1]))
}
fn classify(
    p: [f64; 2],
    polygon: &[[f64; 2]],
    work: &mut Work<'_>,
) -> ModelResult<(bool, bool, f64)> {
    let mut inside = false;
    let mut boundary = false;
    let mut margin = f64::INFINITY;
    for i in 0..polygon.len() {
        work.charge(1)?;
        let a = polygon[i];
        let b = polygon[(i + 1) % polygon.len()];
        if on_segment(a, b, p) {
            boundary = true;
        }
        margin = margin.min(edge_distance(p, a, b));
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let crossing = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < crossing {
                inside = !inside;
            }
        }
    }
    Ok((inside && !boundary, boundary, margin))
}

fn diagnostic(
    out: &mut Vec<LocatedViewDiagnostic>,
    truncated: &mut bool,
    limits: &ViewPolygonLimits,
    kind: &str,
    pixel: [u32; 2],
    face: Option<FaceRef>,
    detail: &str,
) -> ModelResult<()> {
    if out.len() == limits.max_examples {
        *truncated = true;
        return Ok(());
    }
    reserve(out, 1)?;
    out.push(LocatedViewDiagnostic {
        kind: kind.into(),
        pixel,
        face,
        detail: detail.into(),
    });
    Ok(())
}

/// Select saved visible IDs, and independently cross-check bounded representative samples.
/// The caller must provide the current model binding obtained from verified document load.
pub fn select_visible_polygon(
    asset: &ModelAsset,
    current: &ModelBinding,
    request: &ViewPolygonRequest,
    limits: &ViewPolygonLimits,
) -> ModelResult<ViewPolygonSelection> {
    let mut work = Work {
        start: Instant::now(),
        limits,
        steps: 0,
    };
    work.check()?;
    if request.schema != SCHEMA {
        return Err(invalid("schema", format!("Expected {SCHEMA}.")));
    }
    if &request.model != current {
        return Err(conflict(
            "model",
            "Saved observation belongs to a different document revision.",
        ));
    }
    if request.polygon.len() < 3 || request.polygon.len() > limits.max_polygon_vertices {
        return Err(invalid(
            "polygon",
            "Require 3..=max_polygon_vertices vertices.",
        ));
    }
    if !limits.boundary_margin_px.is_finite()
        || limits.boundary_margin_px < 0.
        || limits.boundary_margin_px > 4.
        || limits.max_representative_picks == 0
        || limits.max_representative_picks > 64
        || limits.max_examples > 256
        || limits.max_polygon_vertices > 4096
        || limits.max_bytes == 0
        || limits.max_input_bytes == 0
    {
        return Err(invalid(
            "limits",
            "Require bounded positive resources, at most 64 representative picks, 256 examples and 4096 polygon vertices, and finite boundary_margin_px in [0,4].",
        ));
    }
    let view = read_bound_view(
        &request.observation,
        &request.manifest_sha256,
        &request.model,
        &request.view,
        &request.image,
        &limits.observation,
        limits.max_input_bytes,
        &mut |units| work.charge(units),
    )?;
    work.check()?;
    if view.model != *current {
        return Err(conflict(
            "model",
            "Verified view model differs from current revision.",
        ));
    }
    let width = view.camera.width;
    let height = view.camera.height;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > limits.max_pixels
        || view.face_ids.len() as u64 != pixels
        || view.depth_mm.len() as u64 != pixels
    {
        return Err(budget(
            "max_pixels",
            "Verified original view exceeds polygon pixel budget or has inconsistent buffers.",
        ));
    }
    validate_face_table(asset, &view.face_table, &mut work)?;
    polygon_valid(&request.polygon, width, height, &mut work)?;
    if request.mode == ViewPolygonMode::CentroidVisible {
        if view.mode != "neutral" {
            return Err(neutral_required());
        }
        return select_centroid(asset, current, request, limits, view, work);
    }
    let mut candidates: Vec<FacePixel> = Vec::new();
    let mut background: Option<[u32; 2]> = None;
    let mut inside_count = 0u64;
    let mut foreground_count = 0u64;
    let mut background_count = 0u64;
    let mut boundary_count = 0u64;
    let mut near_boundary_count = 0u64;
    let mut diagnostics = Vec::new();
    let mut diagnostics_truncated = false;
    let x0 = request
        .polygon
        .iter()
        .map(|p| p[0].floor() as u32)
        .min()
        .unwrap()
        .saturating_sub(1);
    let x1 = request
        .polygon
        .iter()
        .map(|p| p[0].ceil() as u32)
        .max()
        .unwrap()
        .saturating_add(1)
        .min(width);
    let y0 = request
        .polygon
        .iter()
        .map(|p| p[1].floor() as u32)
        .min()
        .unwrap()
        .saturating_sub(1);
    let y1 = request
        .polygon
        .iter()
        .map(|p| p[1].ceil() as u32)
        .max()
        .unwrap()
        .saturating_add(1)
        .min(height);
    let loaded_bytes = checked_bytes(pixels, 8)?
        .checked_add(checked_bytes(
            view.face_table.len() as u64,
            size_of::<FaceRef>() as u64,
        )?)
        .and_then(|n| n.checked_add(METADATA_ALLOWANCE_BYTES))
        .ok_or_else(|| budget("max_bytes", "Verified view byte count overflow."))?;
    memory(0, loaded_bytes, limits.max_bytes)?;
    let box_pixels = u64::from(x1 - x0) * u64::from(y1 - y0);
    let candidate_bytes = checked_bytes(box_pixels, size_of::<FacePixel>() as u64)?;
    memory(loaded_bytes, candidate_bytes, limits.max_bytes)?;
    reserve(
        &mut candidates,
        usize::try_from(box_pixels)
            .map_err(|_| budget("max_pixels", "Bounding pixel count exceeds address space."))?,
    )?;
    let candidate_capacity_bytes =
        checked_bytes(candidates.capacity() as u64, size_of::<FacePixel>() as u64)?;
    memory(loaded_bytes, candidate_capacity_bytes, limits.max_bytes)?;
    for y in y0..y1 {
        for x in x0..x1 {
            let (inside, on_boundary, margin) = classify(
                [f64::from(x) + 0.5, f64::from(y) + 0.5],
                &request.polygon,
                &mut work,
            )?;
            let index = (u64::from(y) * u64::from(width) + u64::from(x)) as usize;
            let id = view.face_ids[index];
            let face = if id == 0 {
                None
            } else {
                view.face_table.get((id - 1) as usize).copied()
            };
            if on_boundary {
                boundary_count += 1;
                diagnostic(
                    &mut diagnostics,
                    &mut diagnostics_truncated,
                    limits,
                    "polygon_boundary_centre",
                    [x, y],
                    face,
                    "Pixel centre lies exactly on polygon edge; excluded from membership.",
                )?;
            }
            if !inside {
                continue;
            }
            inside_count += 1;
            if margin <= limits.boundary_margin_px {
                near_boundary_count += 1;
                diagnostic(
                    &mut diagnostics,
                    &mut diagnostics_truncated,
                    limits,
                    "near_polygon_boundary",
                    [x, y],
                    face,
                    "Included pixel centre is within the declared polygon-edge margin; membership may alias at the edge.",
                )?;
            }
            if let Some(face) = face {
                foreground_count += 1;
                candidates.push(FacePixel {
                    face,
                    pixel: [x, y],
                    margin_px: margin,
                });
            } else {
                background_count += 1;
                if background.is_none() {
                    background = Some([x, y]);
                }
            }
        }
    }
    work.check()?;
    // Sort each exact face together; prefer the sampled centre farthest from the
    // polygon edge as its CPU check. Sorting is bounded by max_pixels and charged.
    work.charge(checked_bytes(candidates.len() as u64, 24)?)?;
    candidates.sort_unstable_by(|a, b| {
        a.face
            .cmp(&b.face)
            .then_with(|| b.margin_px.total_cmp(&a.margin_px))
            .then_with(|| a.pixel.cmp(&b.pixel))
    });
    let mut representatives = Vec::new();
    let mut faces = Vec::new();
    let unique_cap = candidates.len().min(limits.max_selected_faces);
    let base = memory(loaded_bytes, candidate_capacity_bytes, limits.max_bytes)?;
    let output_bytes = checked_bytes(
        unique_cap as u64,
        (size_of::<FacePixel>() + size_of::<FaceRef>()) as u64,
    )?;
    memory(base, output_bytes, limits.max_bytes)?;
    reserve(&mut representatives, unique_cap)?;
    reserve(&mut faces, unique_cap)?;
    let actual_output_bytes = checked_bytes(
        representatives.capacity() as u64,
        size_of::<FacePixel>() as u64,
    )?
    .checked_add(checked_bytes(
        faces.capacity() as u64,
        size_of::<FaceRef>() as u64,
    )?)
    .ok_or_else(|| budget("max_bytes", "Selected-face byte count overflow."))?;
    memory(base, actual_output_bytes, limits.max_bytes)?;
    for candidate in &candidates {
        if faces.last().copied() == Some(candidate.face) {
            continue;
        }
        if faces.len() >= limits.max_selected_faces {
            return Err(budget(
                "max_selected_faces",
                "Visible polygon selects more faces than max_selected_faces.",
            ));
        }
        representatives.push(*candidate);
        faces.push(candidate.face);
    }
    drop(candidates);
    let set = FaceSet::from_sorted_unique(asset, faces)?;
    if view.mode == "source_colour" && representatives.len() > limits.max_representative_picks {
        let mut e = neutral_required();
        e.message = format!(
            "Source-colour view selected {} faces but only {} can receive CPU visibility checks; unresolved MASK visibility cannot be silently included.",
            representatives.len(),
            limits.max_representative_picks
        );
        return Err(e);
    }
    let mut picked = Vec::new();
    let mut ambiguous = 0u64;
    if !representatives.is_empty() || background.is_some() {
        let resident = memory(
            loaded_bytes,
            checked_bytes(
                representatives.len() as u64,
                (size_of::<FacePixel>() + size_of::<FaceRef>()) as u64,
            )?,
            limits.max_bytes,
        )?;
        let mut spatial = limits.spatial.clone();
        spatial.cancellation = limits.cancellation.clone();
        spatial.max_bytes = spatial
            .max_bytes
            .min(limits.max_bytes.saturating_sub(resident));
        spatial.max_elapsed_ms = spatial.max_elapsed_ms.min(work.remaining_ms()?);
        spatial.max_node_visits = limits.max_index_node_visits;
        let index = build_index(asset, &spatial)?;
        work.charge(index.triangles().len() as u64)?;
        let frame = view.camera.frame()?;
        let face_quota = limits.max_representative_picks.min(representatives.len());
        let mut sample_indices = Vec::new();
        reserve(&mut sample_indices, face_quota)?;
        for i in 0..face_quota {
            let at = if face_quota == 1 {
                representatives.len() / 2
            } else {
                i * (representatives.len() - 1) / (face_quota - 1)
            };
            sample_indices.push(at);
        }
        let include_background = background.is_some()
            && (representatives.is_empty() || face_quota < limits.max_representative_picks);
        reserve(&mut picked, face_quota + usize::from(include_background))?;
        for &at in &sample_indices {
            let sample = representatives[at];
            let idx = (u64::from(sample.pixel[1]) * u64::from(width) + u64::from(sample.pixel[0]))
                as usize;
            let saved = SavedSample {
                face: Some(sample.face),
                depth_mm: Some(f64::from(view.depth_mm[idx])),
            };
            let mut query = spatial.clone();
            query.max_node_visits = limits.spatial.max_node_visits;
            query.max_elapsed_ms = query.max_elapsed_ms.min(work.remaining_ms()?);
            work.charge(
                query
                    .max_candidate_tests
                    .saturating_add(query.max_node_visits),
            )?;
            let outcome = pick(&index, &frame, sample.pixel, &saved, &limits.pick, &query)
                .map_err(|mut e| {
                    if e.code == "pick_buffer_mismatch" {
                        return visibility_mismatch(sample.pixel, &e);
                    }
                    e.message = format!(
                        "Representative pixel ({},{}) face {:?}: {}",
                        sample.pixel[0], sample.pixel[1], sample.face, e.message
                    );
                    e
                })?;
            let representative = match outcome {
                PickResult::Unique { hit } if hit.face == sample.face => {
                    RepresentativePick::Unique {
                        pixel: sample.pixel,
                        face: sample.face,
                        position_mm: hit.position_mm,
                    }
                }
                PickResult::Ambiguous { hits, reasons }
                    if hits.iter().any(|h| h.face == sample.face) =>
                {
                    ambiguous += 1;
                    diagnostic(
                        &mut diagnostics,
                        &mut diagnostics_truncated,
                        limits,
                        "ambiguous_cpu_pick",
                        sample.pixel,
                        Some(sample.face),
                        "The bound saved ID is not a unique full-resolution CPU pick (seam, edge, tie or subpixel footprint).",
                    )?;
                    RepresentativePick::Ambiguous {
                        pixel: sample.pixel,
                        face: sample.face,
                        candidates: hits.len(),
                        reasons,
                    }
                }
                _ => {
                    return Err(conflict(
                        "face_ids",
                        "Representative saved face disagrees with the current CPU-visible surface.",
                    ));
                }
            };
            picked.push(representative);
            work.check()?;
        }
        if include_background {
            let pixel = background.unwrap();
            let saved = SavedSample {
                face: None,
                depth_mm: None,
            };
            let mut query = spatial.clone();
            query.max_node_visits = limits.spatial.max_node_visits;
            query.max_elapsed_ms = query.max_elapsed_ms.min(work.remaining_ms()?);
            work.charge(
                query
                    .max_candidate_tests
                    .saturating_add(query.max_node_visits),
            )?;
            match pick(&index, &frame, pixel, &saved, &limits.pick, &query).map_err(|e| {
                if e.code == "pick_buffer_mismatch" {
                    visibility_mismatch(pixel, &e)
                } else {
                    e
                }
            })? {
                PickResult::Background => picked.push(RepresentativePick::Background { pixel }),
                _ => {
                    return Err(conflict(
                        "face_ids",
                        "Saved background contradicts current CPU-visible geometry.",
                    ));
                }
            }
        }
    }
    work.check()?;
    let unchecked = representatives.len().saturating_sub(face_quota_for(
        representatives.len(),
        limits.max_representative_picks,
    )) as u64;
    let provenance = ViewPolygonProvenance {
        schema: SCHEMA,
        model: current.clone(),
        observation: request.observation.clone(),
        manifest_sha256: request.manifest_sha256.clone(),
        implementation_sha256: view.implementation_sha256,
        image_sha256: view.image_sha256,
        view: request.view.clone(),
        mode: ViewPolygonMode::PixelIds,
        camera: view.camera,
        pixel_origin: "top_left",
        polygon: request.polygon.clone(),
        pixel_rule: PIXEL_RULE,
        face_scope: FACE_SCOPE,
        polygon_inside_pixels: inside_count,
        foreground_pixels: foreground_count,
        background_pixels: background_count,
        boundary_centres_excluded: boundary_count,
        near_boundary_pixels: near_boundary_count,
        selected_faces: set.len() as u64,
        membership_sha256: set.membership_sha256(),
        centroid_examples: Vec::new(),
        centroid_tested_faces: 0,
        centroid_occluded_faces: 0,
        centroid_tied_faces: 0,
        centroid_unresolved_faces: 0,
        centroid_visibility_coverage: "not_a_centroid_query",
        centroid_outside_faces: 0,
        centroid_candidate_tests: 0,
        centroid_node_visits: 0,
        cpu_checked_faces: representatives.len() as u64 - unchecked,
        representative_picks: picked,
        representative_faces_unchecked: unchecked,
        ambiguous_representatives: ambiguous,
        diagnostics,
        diagnostics_truncated,
        work_steps: work.steps,
    };
    Ok(ViewPolygonSelection { set, provenance })
}
fn face_quota_for(faces: usize, max: usize) -> usize {
    faces.min(max)
}

fn centroid_ray_interval(
    frame: &CameraFrame,
    origin: [f64; 3],
    direction: [f64; 3],
) -> ModelResult<(f64, f64)> {
    let rate = dot(direction, frame.forward);
    let origin_depth = dot(sub(origin, frame.origin_mm), frame.forward);
    let near = ((frame.near_mm - origin_depth) / rate).max(0.);
    let far = (frame.far_mm - origin_depth) / rate;
    if !rate.is_finite() || rate <= 0. || !near.is_finite() || !far.is_finite() || far <= near {
        return Err(invalid(
            "camera",
            "Centroid ray has an unrepresentable clipping interval.",
        ));
    }
    Ok((near, far))
}

fn select_centroid(
    asset: &ModelAsset,
    current: &ModelBinding,
    request: &ViewPolygonRequest,
    limits: &ViewPolygonLimits,
    view: VerifiedView,
    mut work: Work<'_>,
) -> ModelResult<ViewPolygonSelection> {
    if !limits.pick.tie_tolerance_mm.is_finite()
        || limits.pick.tie_tolerance_mm < 0.
        || limits.pick.max_hits == 0
        || view.camera.clip_planes.len() > limits.pick.max_clip_planes
    {
        return Err(invalid(
            "limits.pick",
            "Centroid mode requires finite nonnegative tie tolerance, positive max_hits and a bounded camera clip-plane count.",
        ));
    }
    let pixels = u64::from(view.camera.width) * u64::from(view.camera.height);
    let loaded_bytes = checked_bytes(pixels, 8)?
        .checked_add(checked_bytes(
            view.face_table.len() as u64,
            size_of::<FaceRef>() as u64,
        )?)
        .and_then(|n| n.checked_add(METADATA_ALLOWANCE_BYTES))
        .ok_or_else(|| budget("max_bytes", "Verified view byte count overflow."))?;
    let output_cap = limits.max_selected_faces.min(limits.spatial.max_triangles);
    let planned_output = checked_bytes(output_cap as u64, size_of::<FaceRef>() as u64)?;
    let resident = memory(loaded_bytes, planned_output, limits.max_bytes)?;
    let mut spatial = limits.spatial.clone();
    spatial.cancellation = limits.cancellation.clone();
    spatial.max_bytes = spatial
        .max_bytes
        .min(limits.max_bytes.saturating_sub(resident));
    spatial.max_elapsed_ms = spatial.max_elapsed_ms.min(work.remaining_ms()?);
    spatial.max_node_visits = limits.max_index_node_visits;
    let index = build_index(asset, &spatial)?;
    work.charge(index.triangles().len() as u64)?;
    let frame = view.camera.frame()?;
    let mut faces = Vec::new();
    reserve(
        &mut faces,
        index.triangles().len().min(limits.max_selected_faces),
    )?;
    let actual_output = checked_bytes(faces.capacity() as u64, size_of::<FaceRef>() as u64)?;
    memory(loaded_bytes, actual_output, limits.max_bytes)?;
    let mut examples = Vec::new();
    let mut diagnostics = Vec::new();
    let mut diagnostics_truncated = false;
    let mut tested = 0u64;
    let mut occluded = 0u64;
    let mut tied = 0u64;
    let mut unresolved = 0u64;
    let mut outside = 0u64;
    let mut candidate_tests = 0u64;
    let mut node_visits = 0u64;
    for triangle in index.triangles() {
        work.charge(1)?;
        let centre =
            std::array::from_fn(|k| triangle.positions.iter().map(|p| p[k] / 3.).sum::<f64>());
        if !frame.contains(centre)? {
            outside += 1;
            continue;
        }
        let projected = frame.project(centre)?;
        let (inside, on_boundary, margin) =
            classify([projected[0], projected[1]], &request.polygon, &mut work)?;
        if !inside {
            outside += 1;
            if on_boundary {
                diagnostic(
                    &mut diagnostics,
                    &mut diagnostics_truncated,
                    limits,
                    "centroid_on_polygon_boundary",
                    [projected[0].floor() as u32, projected[1].floor() as u32],
                    Some(triangle.face),
                    "Projected centroid lies exactly on the polygon boundary; face excluded.",
                )?;
            }
            continue;
        }
        tested += 1;
        let pixel = [projected[0].floor() as u32, projected[1].floor() as u32];
        if margin <= limits.boundary_margin_px {
            diagnostic(
                &mut diagnostics,
                &mut diagnostics_truncated,
                limits,
                "centroid_near_polygon_boundary",
                pixel,
                Some(triangle.face),
                "Projected centroid is near the polygon boundary; membership follows the exact centroid rule.",
            )?;
        }
        let (origin, direction) = frame.ray([projected[0], projected[1]])?;
        let (near, far) = centroid_ray_interval(&frame, origin, direction)?;
        let mut query = spatial.clone();
        query.max_node_visits = limits.spatial.max_node_visits;
        query.max_elapsed_ms = query.max_elapsed_ms.min(work.remaining_ms()?);
        let remaining_work = limits
            .max_work_steps
            .saturating_sub(work.steps)
            .saturating_sub(limits.pick.max_hits as u64);
        if remaining_work < 2 {
            return Err(budget(
                "max_work_steps",
                "No aggregate CPU work remains for a centroid ray.",
            ));
        }
        query.max_candidate_tests = query
            .max_candidate_tests
            .min(
                limits
                    .max_centroid_candidate_tests
                    .saturating_sub(candidate_tests),
            )
            .min(remaining_work / 4);
        query.max_node_visits = query
            .max_node_visits
            .min(limits.max_centroid_node_visits.saturating_sub(node_visits))
            .min(remaining_work.saturating_sub(query.max_candidate_tests));
        let (outcome, stats) = index.ray_hits_clipped_observed(
            origin,
            direction,
            near,
            far,
            limits.pick.max_hits,
            frame.clip_planes(),
            &query,
        );
        candidate_tests = candidate_tests
            .checked_add(stats.candidate_tests)
            .ok_or_else(|| {
                budget(
                    "max_centroid_candidate_tests",
                    "Centroid ray candidate count overflow.",
                )
            })?;
        node_visits = node_visits.checked_add(stats.node_visits).ok_or_else(|| {
            budget(
                "max_centroid_node_visits",
                "Centroid ray node count overflow.",
            )
        })?;
        work.charge(stats.candidate_tests.saturating_add(stats.node_visits))?;
        let hits = match outcome {
            Ok(hits) => hits,
            Err(e) if e.code == "spatial_numerical_ambiguity" => {
                unresolved += 1;
                diagnostic(
                    &mut diagnostics,
                    &mut diagnostics_truncated,
                    limits,
                    "centroid_ray_numerically_unresolved",
                    pixel,
                    Some(triangle.face),
                    &e.message,
                )?;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut nearest = None;
        let mut nearest_distance = f64::INFINITY;
        let mut tie = false;
        for hit in hits {
            work.charge(1)?;
            if !frame.contains(hit.position_mm)? {
                continue;
            }
            if nearest.is_none() {
                nearest_distance = hit.distance_mm;
                nearest = Some(hit);
            } else if hit.distance_mm - nearest_distance <= limits.pick.tie_tolerance_mm {
                tie = true;
            } else {
                break;
            }
        }
        if tie {
            tied += 1;
            diagnostic(
                &mut diagnostics,
                &mut diagnostics_truncated,
                limits,
                "centroid_nearest_tie",
                pixel,
                Some(triangle.face),
                "Multiple clipped CPU faces tie at the centroid ray; none is admitted from this ray.",
            )?;
            continue;
        }
        let Some(hit) = nearest else {
            occluded += 1;
            continue;
        };
        if hit.face != triangle.face {
            occluded += 1;
            continue;
        }
        if faces.len() >= limits.max_selected_faces {
            return Err(budget(
                "max_selected_faces",
                "Centroid-visible polygon selects more faces than max_selected_faces.",
            ));
        }
        faces.push(triangle.face);
        if examples.len() < limits.max_examples {
            reserve(&mut examples, 1)?;
            examples.push(CentroidProof {
                face: triangle.face,
                pixel: [projected[0], projected[1]],
                position_mm: hit.position_mm,
                depth_mm: frame.project(hit.position_mm)?[2],
            });
        }
    }
    work.check()?;
    faces.sort_unstable();
    faces.dedup();
    let set = FaceSet::from_sorted_unique(asset, faces)?;
    let provenance = ViewPolygonProvenance {
        schema: SCHEMA,
        model: current.clone(),
        observation: request.observation.clone(),
        manifest_sha256: request.manifest_sha256.clone(),
        implementation_sha256: view.implementation_sha256,
        image_sha256: view.image_sha256,
        view: request.view.clone(),
        mode: ViewPolygonMode::CentroidVisible,
        camera: view.camera,
        pixel_origin: "top_left",
        polygon: request.polygon.clone(),
        pixel_rule: CENTROID_RULE,
        face_scope: CENTROID_SCOPE,
        polygon_inside_pixels: 0,
        foreground_pixels: 0,
        background_pixels: 0,
        boundary_centres_excluded: 0,
        near_boundary_pixels: 0,
        selected_faces: set.len() as u64,
        membership_sha256: set.membership_sha256(),
        representative_picks: Vec::new(),
        centroid_examples: examples,
        centroid_tested_faces: tested,
        centroid_occluded_faces: occluded,
        centroid_tied_faces: tied,
        centroid_unresolved_faces: unresolved,
        centroid_visibility_coverage: if unresolved > 0 || tied > 0 {
            "partial_unresolved_centroids"
        } else {
            "all_centroids_resolved"
        },
        centroid_outside_faces: outside,
        centroid_candidate_tests: candidate_tests,
        centroid_node_visits: node_visits,
        cpu_checked_faces: set.len() as u64,
        representative_faces_unchecked: 0,
        ambiguous_representatives: 0,
        diagnostics,
        diagnostics_truncated,
        work_steps: work.steps,
    };
    Ok(ViewPolygonSelection { set, provenance })
}

#[cfg(test)]
mod tests;
