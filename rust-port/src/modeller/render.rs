//! Optional native offscreen rendering. Root binds returned buffers to revisions/artifacts.
//! No file publication, document mutation, LOD, or geometry qualification occurs here.
mod geometry;
mod gpu;
mod material;

use super::camera::Camera;
use super::mesh::{Matrix4, ModelAsset, ModelError, ModelResult};
use super::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderBackend {
    #[default]
    Auto,
    Vulkan,
    Gl,
    Metal,
    Dx12,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    Neutral,
    SourceColour,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RenderLimits {
    pub max_triangles: usize,
    pub max_pixels: u64,
    /// Explicit buffer/texture allocations, not a bound on opaque driver RSS.
    pub max_gpu_bytes: u64,
    pub max_cpu_bytes: u64,
    pub max_texture_bytes: u64,
    pub max_decoded_texture_bytes: u64,
    pub max_texture_dimension: u32,
    pub max_draw_calls: usize,
    pub max_clip_planes: usize,
    pub max_elapsed_ms: u64,
    pub max_position_error_mm: f64,
    pub backend: RenderBackend,
    pub force_fallback_adapter: bool,
}
impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            max_triangles: 5_000_000,
            max_pixels: 4_194_304,
            max_gpu_bytes: 1024 * 1024 * 1024,
            max_cpu_bytes: 1024 * 1024 * 1024,
            max_texture_bytes: 128 * 1024 * 1024,
            max_decoded_texture_bytes: 256 * 1024 * 1024,
            max_texture_dimension: 8192,
            max_draw_calls: 65_536,
            max_clip_planes: 8,
            max_elapsed_ms: 30_000,
            max_position_error_mm: 0.01,
            backend: RenderBackend::Auto,
            force_fallback_adapter: false,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct BackendInfo {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub driver: String,
    pub driver_info: String,
    pub wgpu_version: String,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct RenderTimings {
    pub prepare: f64,
    pub encode_submit: f64,
    pub readback: f64,
    pub total: f64,
}

/// Large buffers deliberately do not implement Serialize. Use metadata for small JSON.
#[derive(Debug)]
pub struct RenderedView {
    pub width: u32,
    pub height: u32,
    /// sRGB colour bytes, RGBA order; alpha zero on background.
    pub rgba: Vec<u8>,
    /// Zero background; otherwise one-based index into face_table. No MSAA/blending.
    pub face_ids: Vec<u32>,
    pub face_table: Arc<[FaceRef]>,
    /// Positive camera-forward millimetres, zero background (not ray distance).
    pub depth_mm: Vec<f32>,
    /// World-space shading normals; zero background or degenerate normal.
    pub normals_world: Vec<[f32; 3]>,
    pub camera: Camera,
    pub mode: RenderMode,
    pub world_to_clip: Matrix4,
    pub camera_origin_mm: [f64; 3],
    pub camera_forward: [f64; 3],
    pub geometry_origin_mm: [f64; 3],
    /// Admission estimate for f32 conversion/arithmetic; not a certified raster,
    /// interpolation or CPU pick-depth error bound.
    pub position_error_estimate_mm: f64,
    pub backend: BackendInfo,
    pub timings: RenderTimings,
    pub approximations: Vec<String>,
}
impl RenderedView {
    pub fn face_at(&self, pixel: [u32; 2]) -> ModelResult<Option<FaceRef>> {
        if pixel[0] >= self.width || pixel[1] >= self.height {
            return Err(error(
                "invalid_render_pixel",
                "pixel",
                "Pixel is outside this view",
                2,
            ));
        }
        let i = pixel[1] as usize * self.width as usize + pixel[0] as usize;
        let id = *self.face_ids.get(i).ok_or_else(|| {
            error(
                "invalid_render_buffer",
                "face_ids",
                "ID buffer length disagrees with dimensions",
                2,
            )
        })?;
        if id == 0 {
            return Ok(None);
        }
        self.face_table
            .get((id - 1) as usize)
            .copied()
            .map(Some)
            .ok_or_else(|| {
                error(
                    "invalid_render_buffer",
                    "face_ids",
                    "Pixel references an absent face",
                    2,
                )
            })
    }
    pub fn metadata(&self) -> Value {
        json!({"width":self.width,"height":self.height,"camera":self.camera,
            "mode":self.mode,"world_to_clip":self.world_to_clip,
            "camera_origin_mm":self.camera_origin_mm,"camera_forward":self.camera_forward,"geometry_origin_mm":self.geometry_origin_mm,
            "position_error_estimate_mm":self.position_error_estimate_mm,"backend":self.backend,
            "precision_scope":"f32 conversion/arithmetic admission estimate; excludes certified raster, interpolation and CPU pick-depth bounds",
            "timings_ms":self.timings,"approximations":self.approximations,
            "pixel_origin":"top_left","pixel_centres":"x+0.5,y+0.5",
            "depth_units":"positive_camera_forward_mm","background_id":0,"background_depth_mm":0,
            "id_table_index":"id-1","face_count":self.face_table.len(),"lod":false,
            "colour_encoding":"srgb_rgba8","normal_space":"world","samples":1})
    }
}

#[derive(Debug)]
pub struct DepthDifference {
    pub width: u32,
    pub height: u32,
    pub delta_mm: Vec<f32>,
    /// 0 neither, 1 both visible, 2 before only, 3 after only. Delta valid only at 1.
    pub visibility: Vec<u8>,
}
pub fn depth_difference(
    before: &RenderedView,
    after: &RenderedView,
) -> ModelResult<DepthDifference> {
    if before.camera != after.camera
        || before.width != after.width
        || before.height != after.height
        || before.width != before.camera.width
        || before.height != before.camera.height
    {
        return Err(error(
            "unmatched_render_cameras",
            "camera",
            "Depth difference requires the identical camera and resolution",
            2,
        ));
    }
    let n = (before.width as usize)
        .checked_mul(before.height as usize)
        .ok_or_else(|| budget("max_pixels", u64::MAX, 0))?;
    if [
        before.depth_mm.len(),
        after.depth_mm.len(),
        before.face_ids.len(),
        after.face_ids.len(),
    ]
    .iter()
    .any(|&x| x != n)
    {
        return Err(error(
            "invalid_render_buffer",
            "depth_mm",
            "Image lengths disagree with camera dimensions",
            2,
        ));
    }
    let mut delta_mm = reserved(n)?;
    let mut visibility = reserved(n)?;
    for i in 0..n {
        for v in [before, after] {
            if !v.depth_mm[i].is_finite()
                || v.face_ids[i] as usize > v.face_table.len()
                || (v.face_ids[i] == 0 && v.depth_mm[i] != 0.0)
                || (v.face_ids[i] != 0 && v.depth_mm[i] <= 0.0)
            {
                return Err(error(
                    "invalid_render_buffer",
                    "depth_mm",
                    "Invalid foreground/background depth",
                    2,
                ));
            }
        }
        let mask = match (before.face_ids[i] != 0, after.face_ids[i] != 0) {
            (false, false) => 0,
            (true, true) => 1,
            (true, false) => 2,
            (false, true) => 3,
        };
        let delta = if mask == 1 {
            after.depth_mm[i] - before.depth_mm[i]
        } else {
            0.0
        };
        if !delta.is_finite() {
            return Err(error(
                "invalid_render_buffer",
                "depth_mm",
                "Depth difference overflows f32",
                2,
            ));
        }
        visibility.push(mask);
        delta_mm.push(delta);
    }
    Ok(DepthDifference {
        width: before.width,
        height: before.height,
        delta_mm,
        visibility,
    })
}

#[derive(Debug)]
pub struct PreparedScene {
    renderer_id: u64,
    geometry: geometry::Geometry,
    batches: Vec<gpu::Batch>,
    materials: Vec<gpu::GpuMaterial>,
    source_error: Option<ModelError>,
    approximations: Vec<String>,
    leases: Vec<Lease>,
    prepare_ms: f64,
}
impl PreparedScene {
    pub fn triangle_count(&self) -> usize {
        self.geometry.faces.len()
    }
    pub fn bounds(&self) -> Option<[[f64; 3]; 2]> {
        self.geometry.bounds
    }
    pub fn prepare_ms(&self) -> f64 {
        self.prepare_ms
    }
    pub fn gpu_bytes(&self) -> u64 {
        self.leases.iter().map(|x| x.bytes).sum()
    }
    /// Source appearance can be unavailable while neutral geometry remains renderable.
    pub fn appearance_error(&self) -> Option<&ModelError> {
        self.source_error.as_ref()
    }
}

#[derive(Debug)]
pub struct Renderer {
    limits: RenderLimits,
    id: u64,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    camera_buffer: wgpu::Buffer,
    camera_group: wgpu::BindGroup,
    material_layout: wgpu::BindGroupLayout,
    neutral: gpu::GpuMaterial,
    targets: Option<gpu::Targets>,
    resident: Arc<AtomicU64>,
    _base_lease: Lease,
    backend: BackendInfo,
    initialization_ms: f64,
    faults: Arc<Mutex<Vec<String>>>,
}
impl Renderer {
    pub fn backend(&self) -> &BackendInfo {
        &self.backend
    }
    pub fn initialization_ms(&self) -> f64 {
        self.initialization_ms
    }
}

fn error(code: &str, field: &str, message: impl Into<String>, exit_code: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit_code);
    e.field = Some(field.into());
    e.hint = "Keep this observation unavailable; correct the named input/budget or use numerical observation. No document was changed.".into();
    e
}
fn budget(field: &str, actual: u64, limit: u64) -> ModelError {
    error(
        "render_budget_exceeded",
        field,
        format!(
            "Renderer needs {actual}; requested {field} is {limit}. Repeat with an explicit sufficient bound."
        ),
        2,
    )
}
fn enforce(field: &str, actual: u64, limit: u64) -> ModelResult<()> {
    if actual > limit {
        Err(budget(field, actual, limit))
    } else {
        Ok(())
    }
}
fn reserved<T>(n: usize) -> ModelResult<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|e| error("render_allocation", "max_cpu_bytes", e.to_string(), 3))?;
    Ok(v)
}
fn checked_mul(a: u64, b: u64, field: &str) -> ModelResult<u64> {
    a.checked_mul(b).ok_or_else(|| budget(field, u64::MAX, 0))
}
fn millis(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn deadline(start: Instant, limits: &RenderLimits) -> ModelResult<()> {
    enforce(
        "max_elapsed_ms",
        start.elapsed().as_millis().min(u64::MAX as u128) as u64,
        limits.max_elapsed_ms,
    )
}

#[derive(Debug)]
struct Lease {
    resident: Arc<AtomicU64>,
    bytes: u64,
}
impl Lease {
    fn acquire(resident: &Arc<AtomicU64>, bytes: u64, limit: u64) -> ModelResult<Self> {
        let mut current = resident.load(Ordering::Relaxed);
        loop {
            let next = current
                .checked_add(bytes)
                .ok_or_else(|| budget("max_gpu_bytes", u64::MAX, limit))?;
            enforce("max_gpu_bytes", next, limit)?;
            match resident.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => {
                    return Ok(Self {
                        resident: resident.clone(),
                        bytes,
                    });
                }
                Err(value) => current = value,
            }
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.resident.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

fn wait<F: Future>(future: F, timeout: Duration) -> ModelResult<F::Output> {
    struct ThreadWake(std::thread::Thread);
    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    let start = Instant::now();
    loop {
        if let Poll::Ready(x) = future.as_mut().poll(&mut cx) {
            return Ok(x);
        }
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(error(
                "render_timeout",
                "max_elapsed_ms",
                "GPU future exceeded the requested deadline",
                4,
            ));
        }
        std::thread::park_timeout(left.min(Duration::from_millis(20)));
    }
}

#[cfg(test)]
mod tests;
