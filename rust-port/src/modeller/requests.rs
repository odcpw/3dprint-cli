//! Bounded, compact agent requests over the native kernels. No model mutation.
use super::camera::Camera;
use super::check::{CheckOptions, check_asset};
use super::mesh::{ModelAsset, ModelError, ModelResult};
use super::observation::{self, ModelBinding, ObservationLimits, PresentedImage};
use super::pick::{self, PickOptions};
use super::spatial::{SpatialIndex, SpatialLimits};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

const RENDER_FALLBACK_HINT: &str = "Use a build with model-render and an available adapter for native surface images. Numerical observations and CPU sections remain available. For an explicit external configured Blender backend, use scene init --source SOURCE --height-mm HEIGHT --job NEW_SCENE, then scene render NEW_SCENE --views VIEWS_JSON. Supply the preserved source and intended height; docs/BLENDER_SCENE.md defines this separate normalization/camera contract. These images are not native observation/pick artifacts.";

const MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraRequest {
    Exact {
        camera: Camera,
    },
    /// Direction points from the eye toward the model. Bounds may specify a closeup.
    Fit {
        direction: [f64; 3],
        up: [f64; 3],
        width: u32,
        height: u32,
        #[serde(default)]
        padding_mm: f64,
        #[serde(default)]
        bounds_mm: Option<[[f64; 3]; 2]>,
        #[serde(default)]
        clip_planes: Vec<[f64; 4]>,
    },
}
impl CameraRequest {
    pub fn resolve(&self, model_bounds: [[f64; 3]; 2]) -> ModelResult<Camera> {
        let camera = match self {
            Self::Exact { camera } => camera.clone(),
            Self::Fit {
                direction,
                up,
                width,
                height,
                padding_mm,
                bounds_mm,
                clip_planes,
            } => {
                let mut camera = Camera::fit_orthographic(
                    bounds_mm.unwrap_or(model_bounds),
                    *direction,
                    *up,
                    *width,
                    *height,
                    *padding_mm,
                )?;
                camera.clip_planes = clip_planes.clone();
                camera
            }
        };
        camera.frame()?;
        Ok(camera)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickRequest {
    pub schema: String,
    pub observation: PathBuf,
    pub manifest_sha256: String,
    pub view: String,
    pub image: PresentedImage,
    pub pixel: [u32; 2],
    #[serde(default)]
    pub options: PickOptions,
    #[serde(default)]
    pub spatial_limits: SpatialLimits,
    #[serde(default)]
    pub observation_limits: ObservationLimits,
}

pub fn pick_from_request(
    asset: &ModelAsset,
    model: &ModelBinding,
    path: &Path,
) -> ModelResult<Value> {
    let start = Instant::now();
    let mut request: PickRequest = read_request(path)?;
    require_schema(&request.schema, "3dp/model-pick-request/1")?;
    resolve_relative(&mut request.observation, path);
    resolve_relative(&mut request.image.path, path);
    let bound = observation::read_sample(
        &request.observation,
        &request.manifest_sha256,
        model,
        &request.view,
        &request.image,
        request.pixel,
        &request.observation_limits,
    )?;
    let index = SpatialIndex::build(asset, &request.spatial_limits)?;
    let result = pick::pick(
        &index,
        &bound.camera.frame()?,
        request.pixel,
        &bound.saved,
        &request.options,
        &request.spatial_limits,
    )?;
    Ok(
        json!({"model":model,"observation":request.observation,"manifest_sha256":request.manifest_sha256,
        "view":request.view,"pixel":request.pixel,"pixel_origin":"top_left","result":result,
        "observation_implementation_sha256":bound.implementation_sha256,
        "implementation_sha256":implementation_sha256()?,"elapsed_ms":start.elapsed().as_secs_f64()*1000.,
        "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}}),
    )
}

pub fn check_from_request(
    asset: &ModelAsset,
    model: &ModelBinding,
    path: Option<&Path>,
) -> ModelResult<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        schema: String,
        #[serde(default)]
        options: CheckOptions,
    }
    let options = if let Some(path) = path {
        let request: Request = read_request(path)?;
        require_schema(&request.schema, "3dp/model-check-request/1")?;
        request.options
    } else {
        CheckOptions::default()
    };
    let start = Instant::now();
    let report = check_asset(asset, &options)?;
    Ok(
        json!({"model":model,"checks":report,"implementation_sha256":implementation_sha256()?,
        "elapsed_ms":start.elapsed().as_secs_f64()*1000.,"manufacturing_checks":"unchecked"}),
    )
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestedMode {
    #[default]
    Neutral,
    SourceColour,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewRequest {
    pub id: String,
    pub camera: CameraRequest,
    #[serde(default)]
    pub mode: RequestedMode,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionRequest {
    pub id: String,
    pub plane: [f64; 4],
    pub camera: CameraRequest,
    #[serde(default)]
    pub options: super::section::SectionOptions,
    #[serde(default)]
    pub image_limits: super::section_view::SectionViewLimits,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserveRequest {
    pub schema: String,
    #[serde(default)]
    pub views: Vec<ViewRequest>,
    #[serde(default)]
    pub sections: Vec<SectionRequest>,
    #[serde(default)]
    pub comparisons: Vec<observation::ComparisonRequest>,
    // Parsed as RenderLimits only when needed, preserving CPU-only section use.
    #[serde(default = "empty_object")]
    pub render_limits: Value,
    #[serde(default)]
    pub observation_limits: ObservationLimits,
    #[serde(default)]
    pub spatial_limits: SpatialLimits,
    #[serde(default = "default_transform_limit")]
    pub max_transformed_elements: u64,
}
fn empty_object() -> Value {
    json!({})
}
fn default_transform_limit() -> u64 {
    super::observe::DEFAULT_MAX_TRANSFORMED_ELEMENTS
}

pub fn observe_from_request(
    asset: &ModelAsset,
    model: &ModelBinding,
    path: &Path,
    output: &Path,
) -> ModelResult<Value> {
    let request: ObserveRequest = read_request(path)?;
    observe_typed_request(asset, model, request, path, output)
}

/// The edit boundary uses exactly the ordinary observation request after an
/// immutable geometry result has committed. `path` supplies the origin for
/// relative references; no temporary request file or second command is needed.
pub fn observe_typed_request(
    asset: &ModelAsset,
    model: &ModelBinding,
    mut request: ObserveRequest,
    path: &Path,
    output: &Path,
) -> ModelResult<Value> {
    let start = Instant::now();
    require_schema(&request.schema, "3dp/model-observe-request/1")?;
    let count = request
        .views
        .len()
        .checked_add(request.sections.len())
        .and_then(|n| n.checked_add(request.comparisons.len()))
        .ok_or_else(|| {
            error(
                "invalid_observation_request",
                "views",
                "View count overflow.",
                2,
            )
        })?;
    if count == 0 || count > request.observation_limits.max_views {
        return Err(error(
            "invalid_observation_request",
            "views",
            "Request views/sections/comparisons within max_views.",
            2,
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    for id in request
        .views
        .iter()
        .map(|v| &v.id)
        .chain(request.sections.iter().map(|s| &s.id))
        .chain(request.comparisons.iter().map(|c| &c.id))
    {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !ids.insert(id)
        {
            return Err(error(
                "invalid_observation_request",
                "id",
                "View/section/comparison IDs must be unique ASCII letters/digits/underscore/hyphen, up to 64 bytes.",
                2,
            ));
        }
    }
    for comparison in &mut request.comparisons {
        comparison.validate_request()?;
        if !request.views.iter().any(|v| v.id == comparison.after_view) {
            return Err(error(
                "invalid_observation_request",
                "after_view",
                "Comparison after_view must name a surface view generated by this request.",
                2,
            ));
        }
        resolve_relative(&mut comparison.before.observation, path);
    }
    let (low, high) = super::observe::bounds_with_budget(asset, request.max_transformed_elements)?;
    let cameras = request
        .views
        .iter()
        .map(|v| v.camera.resolve([low, high]))
        .collect::<ModelResult<Vec<_>>>()?;
    let section_cameras = request
        .sections
        .iter()
        .map(|s| s.camera.resolve([low, high]))
        .collect::<ModelResult<Vec<_>>>()?;
    let mut writer = observation::ObservationWriter::new(
        output,
        model.clone(),
        implementation_sha256()?,
        request.observation_limits,
    )?;
    let renderer_stats = render_views(
        asset,
        &request.views,
        &cameras,
        &request.render_limits,
        &mut writer,
    )?;
    for comparison in &request.comparisons {
        writer.add_comparison(comparison)?;
    }
    // The renderer is dropped before the CPU index is allocated; views are published one at a time.
    if !request.sections.is_empty() {
        let index = SpatialIndex::build(asset, &request.spatial_limits)?;
        for (request, camera) in request.sections.iter().zip(&section_cameras) {
            let report = super::section::section(&index, request.plane, &request.options)?;
            let image =
                super::section_view::render_section(&report, camera, &request.image_limits)?;
            writer.add_section(&request.id, camera, &report, &image)?;
        }
    }
    let mut result = writer.finish()?;
    // Templates are conveniences for the caller, never part of the hashed manifest.
    let observation = result["observation"].clone();
    let manifest = result["manifest_sha256"].clone();
    if let Some(views) = result["views"].as_array_mut() {
        for view in views {
            let template = json!({
                "schema":"3dp/model-pick-request/1", "observation":observation,
                "manifest_sha256":manifest, "view":view["id"],
                "image":{"path":view["image"],"width":view["width"],"height":view["height"],
                    "pixel_origin":view["pixel_origin"],"image_to_render":view["image_to_render"]},
                "pixel":[view["width"].as_u64().unwrap_or_default()/2,view["height"].as_u64().unwrap_or_default()/2],
            });
            view["pick_template"] = template;
        }
    }
    result["renderer"] = renderer_stats;
    result["elapsed_ms"] = json!(start.elapsed().as_secs_f64() * 1000.);
    result["observation_scope"] = json!("native_images_and_sections");
    Ok(result)
}

#[cfg(feature = "model-render")]
fn render_views(
    asset: &ModelAsset,
    views: &[ViewRequest],
    cameras: &[Camera],
    limits: &Value,
    writer: &mut observation::ObservationWriter,
) -> ModelResult<Value> {
    use super::render::{RenderLimits, RenderMode, Renderer};
    let limits: RenderLimits = serde_json::from_value(limits.clone()).map_err(|e| {
        error(
            "invalid_observation_request",
            "render_limits",
            e.to_string(),
            2,
        )
    })?;
    if views.is_empty() {
        return Ok(json!({"used":false}));
    }
    let mut renderer = Renderer::new(&limits).map_err(|mut e| {
        e.hint = format!("{} {}", e.hint, RENDER_FALLBACK_HINT);
        e
    })?;
    let scene = renderer.prepare(asset)?;
    for (request, camera) in views.iter().zip(cameras) {
        let mode = match request.mode {
            RequestedMode::Neutral => RenderMode::Neutral,
            RequestedMode::SourceColour => RenderMode::SourceColour,
        };
        let view = renderer.render(&scene, camera, mode)?;
        writer.add_view(&request.id, &view)?;
    }
    Ok(
        json!({"used":true,"backend":renderer.backend(),"initialization_ms":renderer.initialization_ms(),"prepare_ms":scene.prepare_ms()}),
    )
}
#[cfg(not(feature = "model-render"))]
fn render_views(
    _asset: &ModelAsset,
    views: &[ViewRequest],
    _cameras: &[Camera],
    limits: &Value,
    _writer: &mut observation::ObservationWriter,
) -> ModelResult<Value> {
    if views.is_empty() && limits == &json!({}) {
        return Ok(json!({"used":false}));
    }
    let mut e = error(
        "model_renderer_unavailable",
        "request",
        "This binary was built without the optional model-render backend.",
        3,
    );
    e.hint = RENDER_FALLBACK_HINT.into();
    Err(e)
}

pub fn read_request<T: DeserializeOwned>(path: &Path) -> ModelResult<T> {
    read_request_bound(path).map(|(request, _)| request)
}

/// Return the identity of exactly the bytes deserialized in this call.
pub fn read_request_bound<T: DeserializeOwned>(
    path: &Path,
) -> ModelResult<(T, crate::evidence::Artifact)> {
    read_request_snapshot(path).map(|(request, bytes)| {
        let artifact = crate::evidence::Artifact {
            path: path.to_path_buf(),
            sha256: crate::evidence::digest_bytes(&bytes),
        };
        (request, artifact)
    })
}

/// Keep the exact bytes we validated for immutable run artifacts and recovery.
pub(super) fn read_request_snapshot<T: DeserializeOwned>(path: &Path) -> ModelResult<(T, Vec<u8>)> {
    let metadata = fs::metadata(path).map_err(|e| {
        error(
            "model_request_io",
            "request",
            format!("{}: {e}", path.display()),
            2,
        )
    })?;
    if !metadata.is_file() || metadata.len() > MAX_REQUEST_BYTES {
        return Err(error(
            "invalid_model_request",
            "request",
            "Request must be a regular JSON file of at most 4 MiB.",
            2,
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options
        .open(path)
        .map_err(|e| error("model_request_io", "request", e.to_string(), 2))?;
    if !file
        .metadata()
        .map_err(|e| error("model_request_io", "request", e.to_string(), 2))?
        .is_file()
    {
        return Err(error(
            "invalid_model_request",
            "request",
            "Request changed to a nonregular file while opening.",
            2,
        ));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(metadata.len() as usize)
        .map_err(|_| {
            error(
                "model_request_budget",
                "request",
                "Cannot reserve bounded request buffer.",
                1,
            )
        })?;
    file.by_ref()
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| error("model_request_io", "request", e.to_string(), 2))?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return Err(error(
            "model_request_budget",
            "request",
            "Request exceeds 4 MiB.",
            1,
        ));
    }
    let request = serde_json::from_slice(&bytes).map_err(|e| {
        error(
            "invalid_model_request",
            "request",
            format!("{}: {e}", path.display()),
            2,
        )
    })?;
    Ok((request, bytes))
}
pub(super) fn require_schema(actual: &str, expected: &str) -> ModelResult<()> {
    if actual != expected {
        return Err(error(
            "invalid_model_request",
            "schema",
            format!("Expected {expected}; received {actual}."),
            2,
        ));
    }
    Ok(())
}
pub(super) fn resolve_relative(target: &mut PathBuf, request: &Path) {
    if target.is_relative() {
        *target = request.parent().unwrap_or(Path::new(".")).join(&*target);
    }
}
pub fn implementation_sha256() -> ModelResult<String> {
    let path = std::env::current_exe()
        .map_err(|e| error("model_implementation_identity", "binary", e.to_string(), 3))?;
    crate::evidence::digest(&path)
        .map_err(|e| error("model_implementation_identity", "binary", e.to_string(), 3))
}
fn error(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint="Read model help for the request schema; correct the named field and repeat against the same saved revision.".into();
    e
}

pub fn contract() -> Value {
    json!({"renderer_available":cfg!(feature="model-render"),"renderer":"wgpu-30.0.1",
        "observe_schema":"3dp/model-observe-request/1","pick_schema":"3dp/model-pick-request/1","check_schema":"3dp/model-check-request/1",
        "request_max_bytes":MAX_REQUEST_BYTES,"relative_paths":"relative to the JSON request file",
        "pick_images":"Exact original PNG bytes and dimensions only; cropped/resized images are refused. Request a closer camera instead.",
        "pixel_origin":"top_left","pixel_centres":"x+0.5,y+0.5","depth":"positive camera-forward millimetres",
        "camera_fit_direction":"eye toward target; orientation is supplied by the agent",
        "comparison_contract":{"array":"comparisons","before":"observation + manifest_sha256 + model + view","after_view":"surface view generated in this request","display_range_mm":"required positive finite number","difference":"after-before camera-forward mm; not displacement or correspondence","visibility":"0 neither, 1 both (delta valid), 2 before only, 3 after only","matching":"exact camera, resolution and render mode","budget":"comparisons share max_views/max_pixels/max_output_bytes"},
        "comparison_example":{"schema":"3dp/model-observe-request/1",
            "views":[{"id":"after","camera":{"type":"exact","camera":"<copy exact camera from before observation>"}}],
            "comparisons":[{"id":"depth_change","before":{"observation":"<published observation directory>",
                "manifest_sha256":"<returned manifest SHA-256>","model":{"document_id":"<id>",
                    "revision":"r0001","revision_sha256":"<returned revision SHA-256>"},"view":"before"},
                "after_view":"after","display_range_mm":1.0}]},
        "external_render_fallback":RENDER_FALLBACK_HINT,
        "check_scope":"Default per-object topology/cavity checks and all-object intersections; manufacturing remains unchecked.",
        "observe_example":{"schema":"3dp/model-observe-request/1","views":[{"id":"overview","camera":{"type":"fit","direction":[1.,1.,-0.6],"up":[0.,0.,1.],"width":1024,"height":1024,"padding_mm":5.}}]},
        "check_example":{"schema":"3dp/model-check-request/1","options":{"scope":"world"}},
        "pick_example":{"schema":"3dp/model-pick-request/1","observation":"observation-dir","manifest_sha256":"<returned manifest SHA-256>",
            "view":"overview","image":{"path":"<returned PNG path>","width":1024,"height":1024,"pixel_origin":"top_left",
            "image_to_render":[[1,0,0],[0,1,0],[0,0,1]]},"pixel":[512,512]}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_request_has_explicit_direction_and_cannot_ignore_typos() {
        let value = json!({"type":"fit","direction":[0,0,-1],"up":[0,1,0],"width":100,"height":50,"padding_mm":1.});
        let request: CameraRequest = serde_json::from_value(value.clone()).unwrap();
        let camera = request.resolve([[0., 0., 0.], [10., 10., 5.]]).unwrap();
        assert_eq!(camera.width, 100);
        assert!(camera.eye_mm[2] > camera.target_mm[2]);
        let mut wrong = value;
        wrong["padding_mmm"] = json!(10.);
        assert!(serde_json::from_value::<CameraRequest>(wrong).is_err());
    }
    #[test]
    fn relative_artifacts_follow_request_directory() {
        let mut path = PathBuf::from("image.png");
        resolve_relative(&mut path, Path::new("a/b/request.json"));
        assert_eq!(path, PathBuf::from("a/b/image.png"));
    }
    #[test]
    fn schema_is_exact() {
        assert!(require_schema("3dp/model-pick-request/2", "3dp/model-pick-request/1").is_err());
    }
}
