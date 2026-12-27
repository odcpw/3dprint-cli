//! FM14 `model prepare`: one bounded, declared preparation recipe over ordinary edits.
//!
//! A `3dp/model-prepare-request/1` states the intent (target height, protected and fragile
//! feature names, minimum wall, base intent, QIDI profiles, budgets). It expands to a FIXED
//! list of eight steps, returned before anything runs and again with the result:
//!
//! 1. `scale_place`: one declared whole-object similarity (uniform scale + translation, baked);
//! 2. `check`: all eight FM04 checks;
//! 3. `repair`: FM08 local repair of located defects (skipped when the check is clear);
//! 4. `thicken`: FR thickness map, then F10 `inflate` of thin UNPROTECTED regions and of
//!    protected fragile features the request explicitly permits (protected thin regions are
//!    reported, never edited);
//! 5. `base`: flatten (cut cap), plinth, or attached base (FM06/FM07), optional blend;
//! 6. `export`: checked export with the feature map (3MF carries named triangle sets);
//! 7. `slice`: the existing offline QIDI route (`3dp slice --route qidi`) on that exact export;
//! 8. `feedback`: LF located feedback mapped to the named features.
//!
//! Every step is an ordinary request through the existing transaction/export/slice/feedback
//! code with its own request file, reply, effects and budget. A failed step stops the recipe
//! with the exact step, reason and last good revision; nothing is labelled ready. A rerun from
//! one step (`--resume RUN --from-step NAME`) walks the document back with ordinary undos and
//! requires every earlier step's expansion to be unchanged. There is no search: alternatives
//! are the calling agent's choice.
use super::adapters::export as export_adapter;
use super::feature::{self, FeatureLimits, Resolution};
use super::measure::artefact::{ArtefactRule, Witness};
use super::measure::fragile::FragileProfile;
use super::measure::wallmap::{self, MeshGraph};
use super::mesh::{IDENTITY, ImportLimits, ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::operations::{self, DeclaredMapping, MappingStore};
use super::select::FaceSet;
use super::select_store::{self, SelectionRef, SelectionStoreLimits};
use super::spatial::{FaceRef, SpatialIndex, SpatialLimits};
use super::{requests, selection_requests, store, transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const REQUEST_SCHEMA: &str = "3dp/model-prepare-request/1";
pub const RESULT_SCHEMA: &str = "3dp/model-prepare-result/1";
pub const PROFILE_SCHEMA: &str = "3dp/model-prepare-profile/1";
pub const DEFAULT_PROFILE: &str = include_str!("prepare-profile.toml");
/// Every step name in recipe order. `text` is in a plan only when the request asks for text.
pub const STEPS: [&str; 9] = [
    "scale_place",
    "check",
    "repair",
    "thicken",
    "base",
    "text",
    "export",
    "slice",
    "feedback",
];
const ALL_CHECKS: [&str; 8] = [
    "degenerate_faces",
    "duplicate_faces",
    "boundary_edges",
    "nonmanifold_edges",
    "nonmanifold_vertices",
    "winding_coherence",
    "shell_orientation",
    "intersections",
];

// ------------------------------------------------------------------ profile

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareProfile {
    pub schema: String,
    pub total_max_elapsed_s: u64,
    pub step_budget_s: BTreeMap<String, u64>,
    pub edit: EditProfile,
    pub check: CheckProfile,
    pub thicken: ThickenProfile,
    pub base: BaseProfile,
    pub export: ExportProfile,
    pub residual: ResidualProfile,
    pub views: ViewsProfile,
    /// Default QIDI process and filaments for a figurine; the embedded values when absent.
    #[serde(default)]
    pub slice: Option<SliceProfile>,
    /// Recovery-template sizes; the embedded values when absent.
    #[serde(default)]
    pub guidance: Option<GuidanceProfile>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SliceProfile {
    pub default_process: String,
    pub default_filaments: String,
    pub default_reason: String,
    pub stock_process: String,
    pub stock_note: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidanceProfile {
    pub release_margin_mm: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditProfile {
    pub max_bytes: u64,
    pub max_work_steps: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckProfile {
    pub max_elapsed_ms: u64,
    pub intersection_max_elapsed_ms: u64,
    pub max_candidate_tests: u64,
    pub max_node_visits: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThickenProfile {
    pub max_displacement_mm: f64,
    pub falloff_mm: f64,
    pub tolerance_mm: f64,
    pub opposite_max_angle_deg: f64,
    pub smoothing_iterations: u32,
    pub max_passes: u32,
    pub candidate_limit: usize,
    pub auto_kinds: Vec<String>,
    pub skip_reasons: Vec<String>,
    pub min_thin_area_mm2: f64,
    pub min_confidence: f32,
    pub auto_min_length_factor: f64,
    /// Sub-printable crease/sheet/contact artefacts (`measure::artefact`): a witnessed face
    /// thinner than this is excluded from thin statistics and residuals and counted apart.
    pub artefact_max_mm: f64,
    pub artefact_sheet_max_angle_deg: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseProfile {
    pub overlap_mm: f64,
    pub margin_mm: f64,
    pub segments: u32,
    pub contact_tolerance_mm: f64,
    pub contact_normal_z: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportProfile {
    pub format: String,
    pub max_stl_position_error_mm: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResidualProfile {
    pub gap_kinds: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewsProfile {
    pub image_px: u32,
    pub padding_mm: f64,
    pub overview: Vec<ViewDirection>,
    pub closeup_direction: [f64; 3],
    pub closeup_margin_mm: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewDirection {
    pub id: String,
    pub direction: [f64; 3],
    pub up: [f64; 3],
}

impl PrepareProfile {
    pub fn parse(text: &str) -> ModelResult<Self> {
        let profile: Self = toml::from_str(text)
            .map_err(|e| fail("prepare_invalid_profile", "profile", e.to_string(), 2))?;
        if profile.schema != PROFILE_SCHEMA {
            return Err(fail(
                "prepare_invalid_profile",
                "profile.schema",
                format!("Profile schema must be {PROFILE_SCHEMA}"),
                2,
            ));
        }
        for step in STEPS {
            if !profile.step_budget_s.get(step).is_some_and(|s| *s > 0) {
                return Err(fail(
                    "prepare_invalid_profile",
                    "profile.step_budget_s",
                    format!("Profile needs a positive budget for step {step}"),
                    2,
                ));
            }
        }
        Ok(profile)
    }
    pub fn default_profile() -> Self {
        Self::parse(DEFAULT_PROFILE).expect("embedded prepare profile parses")
    }
    pub fn slice_defaults(&self) -> SliceProfile {
        self.slice
            .clone()
            .unwrap_or_else(|| Self::default_profile().slice.expect("embedded profile has [slice]"))
    }
    pub fn guidance_values(&self) -> GuidanceProfile {
        self.guidance
            .clone()
            .unwrap_or_else(|| Self::default_profile().guidance.expect("embedded profile has [guidance]"))
    }
}

// ------------------------------------------------------------------ request

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeightReference {
    /// The finished object, base included.
    #[default]
    Overall,
    /// The sculpture alone, before the base step.
    Model,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MinWall {
    #[serde(default)]
    pub mm: Option<f64>,
    /// Bind the minimum wall to the slice process profile: the sum of these JSON pointers.
    #[serde(default)]
    pub from_process: bool,
    #[serde(default)]
    pub pointers: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairIntent {
    #[serde(default)]
    pub skip: bool,
    /// Extra fields of a `3dp/model-repair-request/1` (for example max_edge_length_mm).
    #[serde(default)]
    pub parameters: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThickenIntent {
    #[serde(default)]
    pub skip: bool,
    /// Protected fragile features this request explicitly allows `inflate` to reshape.
    #[serde(default)]
    pub permit: Vec<String>,
    /// Unprotected features to thicken explicitly (in addition to automatic targets).
    #[serde(default)]
    pub targets: Vec<String>,
    /// Thicken unprotected thin FR candidates automatically (default true).
    #[serde(default)]
    pub auto: Option<bool>,
    #[serde(default)]
    pub max_displacement_mm: Option<f64>,
    #[serde(default)]
    pub falloff_mm: Option<f64>,
    #[serde(default)]
    pub tolerance_mm: Option<f64>,
    #[serde(default)]
    pub max_passes: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MagnetRecess {
    pub diameter_mm: f64,
    pub depth_mm: f64,
    pub min_wall_mm: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BaseIntent {
    None,
    /// Cut the lowest `cut_depth_mm` off flat and cap it; the cap lands on z = 0.
    Flatten { cut_depth_mm: f64 },
    /// Cut flat, then extend the section downward into a plinth of `height_mm`.
    Plinth {
        cut_depth_mm: f64,
        height_mm: f64,
        #[serde(default)]
        footprint_offset_mm: f64,
    },
    /// Union a base of `height_mm` under the sculpture (z 0..height), optionally cutting the
    /// sculpture flat first, rounding the join and recessing a magnet pocket underneath.
    Attached {
        height_mm: f64,
        #[serde(default)]
        cut_depth_mm: f64,
        #[serde(default)]
        shape: Option<String>,
        #[serde(default)]
        margin_mm: Option<f64>,
        #[serde(default)]
        width_mm: Option<f64>,
        #[serde(default)]
        depth_mm: Option<f64>,
        #[serde(default)]
        overlap_mm: Option<f64>,
        #[serde(default)]
        blend_radius_mm: Option<f64>,
        #[serde(default)]
        blend_band_mm: Option<f64>,
        #[serde(default)]
        magnet_recess: Option<MagnetRecess>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportIntent {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub max_stl_position_error_mm: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SliceIntent {
    /// QIDI process file under profiles/qidi-q2 (or absolute); the profile's figurine default
    /// when omitted.
    #[serde(default)]
    pub process: Option<String>,
    #[serde(default)]
    pub filaments: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
    /// Engineered project directory for the attempt; default RUN/slice-project.
    #[serde(default)]
    pub project: Option<PathBuf>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptances {
    /// Protected features whose measured thin walls the user explicitly accepts.
    #[serde(default)]
    pub protected_thin: Vec<String>,
    /// Fragile features whose slicer support contacts the user explicitly accepts.
    #[serde(default)]
    pub fragile_support_contacts: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    #[serde(default)]
    pub total_s: Option<u64>,
    #[serde(default)]
    pub steps: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareRequest {
    pub schema: String,
    pub request_id: String,
    pub expected_parent: ModelBinding,
    #[serde(default)]
    pub intent: Option<String>,
    pub target_height_mm: f64,
    #[serde(default)]
    pub height_reference: HeightReference,
    #[serde(default)]
    pub center_xy_mm: Option<[f64; 2]>,
    #[serde(default)]
    pub protect: Vec<String>,
    #[serde(default)]
    pub fragile: Vec<String>,
    pub min_wall: MinWall,
    #[serde(default)]
    pub repair: RepairIntent,
    #[serde(default)]
    pub thicken: ThickenIntent,
    pub base: BaseIntent,
    #[serde(default)]
    pub export: ExportIntent,
    #[serde(default)]
    pub slice: SliceIntent,
    #[serde(default)]
    pub accept: Acceptances,
    #[serde(default)]
    pub budgets: Budgets,
    /// Optional attached text after the base: each item is the parameters of one `text` edit
    /// (TEXT.md). Without `min_stroke_mm` and `line_width`, both come from the slice process's
    /// outer wall line width (hash-bound).
    #[serde(default)]
    pub text: Vec<Value>,
}

pub struct PrepareArgs {
    pub document: PathBuf,
    pub request: Option<PathBuf>,
    pub height_mm: Option<f64>,
    pub base_mm: Option<f64>,
    pub wall_mm: Option<f64>,
    pub protect: Vec<String>,
    pub fragile: Vec<String>,
    pub output: PathBuf,
    pub profile: Option<PathBuf>,
    pub plan_only: bool,
    pub resume: Option<PathBuf>,
    pub from_step: Option<String>,
}

// ------------------------------------------------------------------ errors and small helpers

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Read the located field; change the prepare request (with a fresh request_id) and run again into a new --output.".into();
    e
}
fn io(path: &Path, e: std::io::Error) -> ModelError {
    fail("prepare_io", "output", format!("{}: {e}", path.display()), 4)
}
fn write_json(path: &Path, value: &Value) -> ModelResult<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| fail("prepare_io", "output", e.to_string(), 4))?;
    fs::write(path, bytes).map_err(|e| io(path, e))
}
fn r6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}
fn err_json(e: &ModelError) -> Value {
    json!({"code":e.code,"message":e.message,"exit":e.exit_code,"field":e.field,"hint":e.hint})
}
fn binding_of(value: &Value) -> Option<ModelBinding> {
    serde_json::from_value(value.clone()).ok()
}
/// First array found under `key` anywhere in a reply (effects nest differently per edit kind).
fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(v) = map.get(key) {
                return Some(v);
            }
            map.values().find_map(|v| find_key(v, key))
        }
        Value::Array(items) => items.iter().find_map(|v| find_key(v, key)),
        _ => None,
    }
}
fn max_number_under(value: &Value, key: &str) -> Option<f64> {
    let mut best: Option<f64> = None;
    fn walk(v: &Value, key: &str, best: &mut Option<f64>) {
        match v {
            Value::Object(map) => {
                for (k, x) in map {
                    if k == key
                        && let Some(n) = x.as_f64()
                    {
                        *best = Some(best.map_or(n, |b: f64| b.max(n)));
                    }
                    walk(x, key, best);
                }
            }
            Value::Array(items) => items.iter().for_each(|x| walk(x, key, best)),
            _ => {}
        }
    }
    walk(value, key, &mut best);
    best
}

fn world_bounds(asset: &ModelAsset) -> Option<[[f64; 3]; 2]> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for object in &asset.objects {
        let mesh = &asset.meshes[object.mesh];
        for t in &mesh.triangles {
            for &v in t {
                let p = operations::world(&object.transform, mesh.positions[v as usize]);
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
    }
    lo[0].is_finite().then_some([lo, hi])
}

fn face_count(asset: &ModelAsset) -> usize {
    asset
        .objects
        .iter()
        .map(|o| asset.meshes[o.mesh].triangles.len())
        .sum()
}

/// Face index in FaceRef order (object, then face) as the FR map files use it.
fn object_offsets(asset: &ModelAsset) -> Vec<usize> {
    let mut out = Vec::with_capacity(asset.objects.len());
    let mut total = 0;
    for o in &asset.objects {
        out.push(total);
        total += asset.meshes[o.mesh].triangles.len();
    }
    out
}

fn world_face(asset: &ModelAsset, f: FaceRef) -> [[f64; 3]; 3] {
    let object = &asset.objects[f.object];
    let mesh = &asset.meshes[object.mesh];
    mesh.triangles[f.face].map(|v| operations::world(&object.transform, mesh.positions[v as usize]))
}

fn triangle_area(t: [[f64; 3]; 3]) -> f64 {
    let a = [t[1][0] - t[0][0], t[1][1] - t[0][1], t[1][2] - t[0][2]];
    let b = [t[2][0] - t[0][0], t[2][1] - t[0][1], t[2][2] - t[0][2]];
    let c = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    0.5 * (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt()
}

fn faces_of(asset: &ModelAsset) -> impl Iterator<Item = FaceRef> + '_ {
    asset.objects.iter().enumerate().flat_map(move |(o, object)| {
        (0..asset.meshes[object.mesh].triangles.len()).map(move |face| FaceRef {
            object: o,
            mesh: object.mesh,
            face,
        })
    })
}

// ------------------------------------------------------------------ plan (fixed expansion)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    pub index: usize,
    pub name: String,
    pub budget_s: u64,
    pub operations: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub start: ModelBinding,
    pub start_bounds_mm: [[f64; 3]; 2],
    pub uniform_scale: f64,
    pub pivot_mm: [f64; 3],
    pub translate_mm: [f64; 3],
    pub expected_height_mm: f64,
    pub min_wall_mm: f64,
    pub min_wall_source: Value,
    pub steps: Vec<PlanStep>,
    /// The QIDI process/filaments chosen and why (absent in results written before this field).
    #[serde(default)]
    pub slice_settings: Value,
}

fn resolve_process(root: &Path, name: &str) -> PathBuf {
    let p = PathBuf::from(name);
    if p.is_absolute() {
        p
    } else {
        root.join("profiles/qidi-q2").join(name)
    }
}

/// The QIDI process and filaments the slice step uses, where each came from and why.
pub fn slice_settings(req: &PrepareRequest, profile: &PrepareProfile) -> Value {
    let d = profile.slice_defaults();
    let (process, process_origin) = match &req.slice.process {
        Some(p) => (p.clone(), "request"),
        None => (d.default_process.clone(), "profile default ([slice] default_process)"),
    };
    let (filaments, filaments_origin) = match &req.slice.filaments {
        Some(f) => (f.clone(), "request"),
        None => (d.default_filaments.clone(), "profile default ([slice] default_filaments)"),
    };
    let reason = if process == d.default_process {
        d.default_reason.clone()
    } else if process == d.stock_process {
        d.stock_note.clone()
    } else {
        format!("Chosen by the request; the figurine default is {} ({})", d.default_process, d.default_reason)
    };
    json!({"process":process,"process_origin":process_origin,"filaments":filaments,"filaments_origin":filaments_origin,
        "machine":req.slice.machine,"is_figurine_default":process == d.default_process,"default_process":d.default_process,"reason":reason})
}

/// Number at a JSON pointer, accepting QIDI's quoted numbers.
fn pointer_number(doc: &Value, pointer: &str) -> Option<f64> {
    let v = doc.pointer(pointer)?;
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .or_else(|| {
            v.as_array()
                .and_then(|a| a.first())
                .and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok())))
        })
}

fn min_wall(req: &PrepareRequest, process: &str, root: &Path) -> ModelResult<(f64, Value)> {
    match (req.min_wall.mm, req.min_wall.from_process) {
        (Some(mm), false) if mm.is_finite() && mm > 0.0 => {
            Ok((mm, json!({"origin":"request min_wall.mm (declared design value)"})))
        }
        (None, true) => {
            let path = resolve_process(root, process);
            let bytes = fs::read(&path).map_err(|e| {
                fail("prepare_profile_missing", "slice.process", format!("{}: {e}", path.display()), 3)
            })?;
            let doc: Value = serde_json::from_slice(&bytes).map_err(|e| {
                fail("prepare_invalid_request", "slice.process", format!("{}: {e}", path.display()), 2)
            })?;
            let pointers = req.min_wall.pointers.clone().unwrap_or_else(|| {
                vec!["/outer_wall_line_width".into(), "/inner_wall_line_width".into()]
            });
            let mut sum = 0.0;
            for p in &pointers {
                sum += pointer_number(&doc, p).ok_or_else(|| {
                    fail("prepare_invalid_request", "min_wall.pointers", format!("{} has no number at {p}", path.display()), 2)
                })?;
            }
            if !(sum.is_finite() && sum > 0.0) {
                return Err(fail("prepare_invalid_request", "min_wall", "Profile wall widths sum to no positive value", 2));
            }
            let sha = crate::evidence::digest_bytes(&bytes);
            Ok((sum, json!({"origin":"slice process profile","path":path,"sha256":sha,"pointers":pointers})))
        }
        _ => Err(fail(
            "prepare_invalid_request",
            "min_wall",
            "Give exactly one of min_wall.mm (positive) or min_wall.from_process: true",
            2,
        )),
    }
}

/// The Q2 line width text strokes are measured against: the process's outer wall line width.
fn process_line_width(process: &str, root: &Path) -> ModelResult<(f64, Value)> {
    let path = resolve_process(root, process);
    let bytes = fs::read(&path)
        .map_err(|e| fail("prepare_profile_missing", "slice.process", format!("{}: {e}", path.display()), 3))?;
    let doc: Value = serde_json::from_slice(&bytes)
        .map_err(|e| fail("prepare_invalid_request", "slice.process", format!("{}: {e}", path.display()), 2))?;
    let pointer = "/outer_wall_line_width";
    let mm = pointer_number(&doc, pointer)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| fail("prepare_invalid_request", "text", format!("{} has no positive number at {pointer}", path.display()), 2))?;
    let sha = crate::evidence::digest_bytes(&bytes);
    Ok((mm, json!({"origin":"slice process profile","path":path,"sha256":sha,"pointer":pointer})))
}

fn budget_s(req: &PrepareRequest, profile: &PrepareProfile, step: &str) -> u64 {
    req.budgets
        .steps
        .get(step)
        .copied()
        .unwrap_or_else(|| profile.step_budget_s[step])
}

fn base_numbers(req: &PrepareRequest, profile: &PrepareProfile) -> ModelResult<(f64, f64, f64)> {
    // (plane z where the sculpture's lowest point is placed, final-height delta, cut plane z)
    let positive = |v: f64, field: &str| -> ModelResult<f64> {
        if v.is_finite() && v >= 0.0 {
            Ok(v)
        } else {
            Err(fail("prepare_invalid_request", field, "must be finite and not negative", 2))
        }
    };
    Ok(match &req.base {
        BaseIntent::None => (0.0, 0.0, f64::NAN),
        BaseIntent::Flatten { cut_depth_mm } => {
            let c = positive(*cut_depth_mm, "base.cut_depth_mm")?;
            if c == 0.0 {
                return Err(fail("prepare_invalid_request", "base.cut_depth_mm", "flatten needs a positive cut depth", 2));
            }
            (-c, -c, 0.0)
        }
        BaseIntent::Plinth { cut_depth_mm, height_mm, .. } => {
            let c = positive(*cut_depth_mm, "base.cut_depth_mm")?;
            let h = positive(*height_mm, "base.height_mm")?;
            if h == 0.0 || c == 0.0 {
                return Err(fail("prepare_invalid_request", "base", "a plinth needs a positive cut depth and height", 2));
            }
            (h - c, h - c, h)
        }
        BaseIntent::Attached { height_mm, cut_depth_mm, overlap_mm, .. } => {
            let h = positive(*height_mm, "base.height_mm")?;
            let c = positive(*cut_depth_mm, "base.cut_depth_mm")?;
            let o = positive(overlap_mm.unwrap_or(profile.base.overlap_mm), "base.overlap_mm")?;
            if h == 0.0 || o == 0.0 || o >= h {
                return Err(fail("prepare_invalid_request", "base", "an attached base needs height > overlap > 0", 2));
            }
            (h - o - c, h - o - c, if c > 0.0 { h - o } else { f64::NAN })
        }
    })
}

fn ellipse_uv(segments: u32) -> Vec<[f64; 2]> {
    let n = segments.max(8) / 4 * 4;
    (0..n)
        .map(|k| {
            // Exact extremes at the quarter points, as polygon_prism requires.
            match (4 * k) / n {
                _ if k == 0 => [1.0, 0.5],
                _ if 4 * k == n => [0.5, 1.0],
                _ if 2 * k == n => [0.0, 0.5],
                _ if 4 * k == 3 * n => [0.5, 0.0],
                _ => {
                    let a = std::f64::consts::TAU * k as f64 / n as f64;
                    [0.5 + 0.5 * a.cos(), 0.5 + 0.5 * a.sin()]
                }
            }
        })
        .collect()
}

fn expand(
    req: &PrepareRequest,
    profile: &PrepareProfile,
    asset: &ModelAsset,
    root: &Path,
) -> ModelResult<Plan> {
    let bounds = world_bounds(asset)
        .ok_or_else(|| fail("prepare_invalid_model", "document", "The model has no faces", 2))?;
    let h0 = bounds[1][2] - bounds[0][2];
    if !(h0 > 0.0) {
        return Err(fail("prepare_invalid_model", "document", "The model has no height", 2));
    }
    if !(req.target_height_mm.is_finite() && req.target_height_mm > 0.0) {
        return Err(fail("prepare_invalid_request", "target_height_mm", "must be positive", 2));
    }
    let (plane_z, delta, cut_z) = base_numbers(req, profile)?;
    let sculpture = match req.height_reference {
        HeightReference::Overall => req.target_height_mm - delta,
        HeightReference::Model => req.target_height_mm,
    };
    if !(sculpture > 0.0) {
        return Err(fail(
            "prepare_invalid_request",
            "target_height_mm",
            "The base intent leaves no positive sculpture height for this target",
            2,
        ));
    }
    let s = sculpture / h0;
    let cx = bounds[0][0] + (bounds[1][0] - bounds[0][0]) / 2.0;
    let cy = bounds[0][1] + (bounds[1][1] - bounds[0][1]) / 2.0;
    let centre = req.center_xy_mm.unwrap_or([0.0, 0.0]);
    let pivot = [cx, cy, bounds[0][2]];
    let translate = [centre[0] - cx, centre[1] - cy, plane_z - bounds[0][2]];
    let slice = slice_settings(req, profile);
    let process = slice["process"].as_str().unwrap_or_default().to_string();
    let (min_wall_mm, min_wall_source) = min_wall(req, &process, root)?;
    let mut steps = Vec::new();
    let mut add = |name: &str, operations: Vec<Value>| {
        steps.push(PlanStep {
            index: steps.len() + 1,
            name: name.into(),
            budget_s: budget_s(req, profile, name),
            operations,
        });
    };
    add(
        "scale_place",
        vec![json!({"op":"similarity","selection":"all faces","parameters":{"uniform_scale":s,"pivot_mm":pivot,"translate_mm":translate,"store":"bake"},
            "declared":"protected features move only through this mapping; their local bytes become exactly world(baked, p)"})],
    );
    add(
        "check",
        vec![json!({"op":"model check","checks":ALL_CHECKS,"limits":profile.check})],
    );
    add(
        "repair",
        vec![json!({"op":"model repair","skip":req.repair.skip,"when":"the check is not clear","allow_near":"every protected feature (pinned, never in a window)",
            "parameters":req.repair.parameters})],
    );
    let t = &profile.thicken;
    let inflate = json!({"min_wall_mm":min_wall_mm,
        "max_displacement_mm":req.thicken.max_displacement_mm.unwrap_or(t.max_displacement_mm),
        "falloff_mm":req.thicken.falloff_mm.unwrap_or(t.falloff_mm),
        "tolerance_mm":req.thicken.tolerance_mm.unwrap_or(t.tolerance_mm),
        "opposite_max_angle_deg":t.opposite_max_angle_deg,"smoothing_iterations":t.smoothing_iterations,
        "max_passes":req.thicken.max_passes.unwrap_or(t.max_passes)});
    add(
        "thicken",
        if req.thicken.skip {
            vec![json!({"op":"skip"})]
        } else {
            vec![
                json!({"op":"model fragile","min_wall_mm":min_wall_mm,"candidate_limit":t.candidate_limit}),
                json!({"op":"inflate","targets":{"permitted_fragile":req.thicken.permit,"explicit":req.thicken.targets,
                    "auto_unprotected":req.thicken.auto.unwrap_or(true),"auto_kinds":t.auto_kinds,"skip_reasons":t.skip_reasons,
                    "min_confidence":t.min_confidence,"auto_min_length_factor":t.auto_min_length_factor,
                    "min_thin_area_mm2":t.min_thin_area_mm2,"artefact_rule":artefact_rule(t).describe(),
                    "gap_kinds":profile.residual.gap_kinds,
                    "rule":"Use permitted fragile features and explicit targets with measured thin area. Automatic edits require medium or high confidence, a matching kind, p10 below minimum wall and no overlap with protected, declared-gap or permitted features."},
                    "parameters":inflate,"min_wall_source":min_wall_source}),
            ]
        },
    );
    // Base, in the frame produced by step 1.
    let sx = s * (bounds[1][0] - bounds[0][0]);
    let sy = s * (bounds[1][1] - bounds[0][1]);
    let cut = |z: f64, closure: Value| {
        json!({"op":"cut","parameters":{"plane":{"point_mm":[0.0,0.0,z],"normal":[0.0,0.0,1.0]},"keep":"positive",
            "snap_tolerance_mm":1e-9,"closure":closure,"max_loop_vertices":8192,"max_miter_ratio":4}})
    };
    let base_ops = match &req.base {
        BaseIntent::None => vec![json!({"op":"none"})],
        BaseIntent::Flatten { .. } => vec![cut(cut_z, json!({"kind":"cap"}))],
        BaseIntent::Plinth { height_mm, footprint_offset_mm, .. } => vec![cut(
            cut_z,
            json!({"kind":"plinth","height_mm":height_mm,"footprint_offset_mm":footprint_offset_mm}),
        )],
        BaseIntent::Attached {
            height_mm,
            shape,
            margin_mm,
            width_mm,
            depth_mm,
            blend_radius_mm,
            blend_band_mm,
            magnet_recess,
            ..
        } => {
            let mut ops = Vec::new();
            if cut_z.is_finite() {
                ops.push(cut(cut_z, json!({"kind":"cap"})));
            }
            let margin = margin_mm.unwrap_or(profile.base.margin_mm);
            let w = width_mm.unwrap_or(sx + 2.0 * margin);
            let d = depth_mm.unwrap_or(sy + 2.0 * margin);
            let shape_name = shape.clone().unwrap_or_else(|| "ellipse".into());
            let primitive_shape = match (shape_name.as_str(), magnet_recess) {
                ("ellipse", None) => json!({"kind":"elliptic_cylinder","segments":profile.base.segments}),
                ("box", None) => json!({"kind":"box"}),
                (kind @ ("ellipse" | "box"), Some(m)) => {
                    let outline = if kind == "box" {
                        vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
                    } else {
                        ellipse_uv(profile.base.segments)
                    };
                    json!({"kind":"polygon_prism","outline_uv":outline,
                        "holes":[{"id":"magnet","shape":{"kind":"circle","center_xy_mm":centre,"diameter_mm":m.diameter_mm,"segments":64},
                            "depth_mm":m.depth_mm,"open_at":"bottom"}],"min_wall_mm":m.min_wall_mm})
                }
                _ => {
                    return Err(fail("prepare_invalid_request", "base.shape", "shape must be ellipse or box", 2));
                }
            };
            ops.push(json!({"op":"construct","parameters":{"operation":"union","primitive":{"id":"base","shape":primitive_shape,
                "center_xy_mm":centre,"z_min_mm":0.0,"width_mm":w,"depth_mm":d,"height_mm":height_mm}}}));
            if let Some(r) = blend_radius_mm {
                ops.push(json!({"op":"blend","parameters":{"radius_mm":r,"band_width_mm":blend_band_mm.unwrap_or(2.5 * r),"base_top_z_mm":height_mm}}));
            }
            ops
        }
    };
    add("base", base_ops);
    if !req.text.is_empty() {
        let mut ops = Vec::new();
        let mut line: Option<(f64, Value)> = None;
        for (i, item) in req.text.iter().enumerate() {
            let mut parameters = item.clone();
            let Some(object) = parameters.as_object_mut() else {
                return Err(fail("prepare_invalid_request", "text", format!("text[{i}] must be an object of text edit parameters"), 2));
            };
            if !object.contains_key("line_width") {
                if line.is_none() {
                    line = Some(process_line_width(&process, root)?);
                }
                let (mm, source) = line.clone().expect("line width resolved");
                object.insert("line_width".into(), json!({"mm":mm,"source":source}));
                object.entry("min_stroke_mm").or_insert(json!(mm));
            }
            serde_json::from_value::<transaction::transaction_text::TextParams>(parameters.clone()).map_err(|e| {
                fail("prepare_invalid_request", "text", format!("text[{i}]: {e}"), 2)
            })?;
            ops.push(json!({"op":"text","parameters":parameters}));
        }
        add("text", ops);
    }
    let format = req
        .export
        .format
        .clone()
        .unwrap_or_else(|| profile.export.format.clone());
    if format != "3mf" && format != "stl" {
        return Err(fail("prepare_invalid_request", "export.format", "format must be 3mf or stl", 2));
    }
    add(
        "export",
        vec![json!({"op":"model export","format":format,"attribute_loss":"allow_reported",
            "max_stl_position_error_mm": (format == "stl").then(|| req.export.max_stl_position_error_mm.unwrap_or(profile.export.max_stl_position_error_mm))})],
    );
    add(
        "slice",
        vec![json!({"op":"3dp slice","route":"qidi","process":slice["process"],"filaments":slice["filaments"],"machine":req.slice.machine,
            "offline":true,"input":"the exact export mesh of step 6"})],
    );
    add(
        "feedback",
        vec![json!({"op":"model feedback","fragile":req.fragile})],
    );
    let expected_height = sculpture + delta;
    Ok(Plan {
        start: req.expected_parent.clone(),
        start_bounds_mm: bounds,
        uniform_scale: s,
        pivot_mm: pivot,
        translate_mm: translate,
        expected_height_mm: expected_height,
        min_wall_mm,
        min_wall_source,
        steps,
        slice_settings: slice,
    })
}

// ------------------------------------------------------------------ run state

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StepRecord {
    pub index: usize,
    pub name: String,
    /// completed | failed | not_run | reused
    pub status: String,
    pub elapsed_s: f64,
    pub budget_s: u64,
    pub revision_before: Option<ModelBinding>,
    pub revision_after: Option<ModelBinding>,
    /// Every revision this step published, in order (edits and feature metadata).
    pub published: Vec<ModelBinding>,
    pub operations: Vec<Value>,
    pub summary: Value,
    pub failure: Option<Value>,
}

struct Ctx<'a> {
    document: PathBuf,
    run: PathBuf,
    root: PathBuf,
    req: &'a PrepareRequest,
    profile: &'a PrepareProfile,
    plan: &'a Plan,
    started: Instant,
    total_s: u64,
    rid: String,
    head: ModelBinding,
    seq: usize,
    // Facts later steps and the final verification need.
    mappings: Vec<DeclaredMapping>,
    after_scale: Option<ModelBinding>,
    check_clear: bool,
    export: Option<Value>,
    slice: Option<Value>,
    feedback: Option<Value>,
    thin: Value,
    permitted: Vec<String>,
    /// Structured detail of a refusing operation (located defects, per-window tolerances).
    failure_details: Option<Value>,
    /// The head when this invocation began running steps (after any rewind): features revised
    /// since the start are verified against their membership here.
    baseline: ModelBinding,
}

impl Ctx<'_> {
    fn remaining_ms(&self, step_started: Instant, step_budget_s: u64) -> ModelResult<u64> {
        let total_left = (self.total_s * 1000).saturating_sub(self.started.elapsed().as_millis() as u64);
        let step_left = (step_budget_s * 1000).saturating_sub(step_started.elapsed().as_millis() as u64);
        let left = total_left.min(step_left);
        if left == 0 {
            return Err(fail(
                "prepare_budget_exhausted",
                "budgets",
                "The step or run time budget is exhausted before the next operation",
                1,
            ));
        }
        Ok(left)
    }
    fn next_dir(&mut self, step: &PlanStep, op: &str) -> ModelResult<PathBuf> {
        self.seq += 1;
        let dir = self
            .run
            .join("steps")
            .join(format!("{:02}-{}", step.index, step.name))
            .join(format!("{:02}-{op}", self.seq));
        fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        Ok(dir)
    }
    fn request_id(&self, op: &str) -> String {
        format!("{}-s{:02}-{op}", self.rid, self.seq)
    }
    fn refresh_head(&mut self) -> ModelResult<ModelBinding> {
        let status = store::status(&self.document)?;
        self.head = ModelBinding::from_status(&status)?;
        Ok(self.head.clone())
    }
    fn check_options(&self, left_ms: u64) -> Value {
        let c = &self.profile.check;
        json!({"scope":"world","limits":{"max_elapsed_ms":c.max_elapsed_ms.min(left_ms)},
            "intersections":{"scope":"all_objects","limits":{"max_candidate_tests":c.max_candidate_tests,
                "max_node_visits":c.max_node_visits,"max_elapsed_ms":c.intersection_max_elapsed_ms.min(left_ms)}}})
    }

    /// One ordinary `model select` of every face of the current head.
    fn select_all(&mut self, dir: &Path) -> ModelResult<Value> {
        let path = dir.join("select-all.json");
        write_json(&path, &json!({"schema":"3dp/model-selection-request/1","model":self.head,"query":{"kind":"all"}}))?;
        let reply = selection_requests::select_from_request(&self.document, None, &path, &ImportLimits::default())?;
        write_json(&dir.join("select-all-reply.json"), &reply)?;
        Ok(reply["selection"].clone())
    }

    /// One ordinary `model edit` (a single operation) against the current head.
    fn edit(
        &mut self,
        step: &PlanStep,
        step_started: Instant,
        record: &mut StepRecord,
        op: &str,
        selection: Value,
        edit: Value,
        require: bool,
    ) -> ModelResult<Value> {
        let dir = self.next_dir(step, op)?;
        let left = self.remaining_ms(step_started, step.budget_s)?;
        let mut request = json!({"schema":"3dp/model-edit-request/1","request_id":self.request_id(op),
            "expected_parent":self.head,"operations":[{"id":op,"selection":selection,"edit":edit}],
            "limits":{"max_bytes":self.profile.edit.max_bytes,"max_work_steps":self.profile.edit.max_work_steps,"max_elapsed_ms":left}});
        if require {
            request["require"] = json!({"checks":ALL_CHECKS,"options":self.check_options(left)});
        }
        let path = dir.join("request.json");
        write_json(&path, &request)?;
        let t = Instant::now();
        let result = transaction::edit_from_request_with_mode(&self.document, &path, false);
        let elapsed = t.elapsed().as_secs_f64();
        match result {
            Ok(reply) => {
                write_json(&dir.join("reply.json"), &reply)?;
                if reply["edit"]["replayed"] == true {
                    return Err(fail(
                        "prepare_request_id_reused",
                        "request_id",
                        format!("Edit {} replayed an earlier recorded result; use a fresh prepare request_id", self.request_id(op)),
                        5,
                    ));
                }
                let resulting = binding_of(&reply["model"]).ok_or_else(|| {
                    fail("prepare_unexpected_reply", "edit", "Edit reply carries no resulting model", 4)
                })?;
                self.head = resulting.clone();
                record.published.push(resulting.clone());
                record.operations.push(json!({"op":op,"request":path,"reply":dir.join("reply.json"),
                    "outcome":"published","resulting":resulting,"elapsed_s":r6(elapsed)}));
                Ok(reply)
            }
            Err(e) => {
                write_json(&dir.join("error.json"), &err_json(&e))?;
                record.operations.push(json!({"op":op,"request":path,"outcome":"refused","error":err_json(&e),"elapsed_s":r6(elapsed)}));
                Err(e)
            }
        }
    }

    /// One `model feature` declaration (an unprotected, recipe-named target) on the head.
    fn declare(&mut self, step: &PlanStep, record: &mut StepRecord, name: &str, selection: &SelectionRef, kind: &str) -> ModelResult<()> {
        let dir = self.next_dir(step, "feature")?;
        let path = dir.join("request.json");
        write_json(&path, &json!({"schema":"3dp/model-feature-request/1","expected_parent":self.head,
            "declaration":{"name":name,"selections":[selection.id],"protect":false,"kind":kind,
                "description":"Declared by model prepare as an automatic thickening target"}}))?;
        let reply = selection_requests::feature_from_request(&self.document, &path)?;
        write_json(&dir.join("reply.json"), &reply)?;
        let resulting = binding_of(&reply["model"])
            .ok_or_else(|| fail("prepare_unexpected_reply", "feature", "Feature reply carries no model", 4))?;
        self.head = resulting.clone();
        record.published.push(resulting.clone());
        record.operations.push(json!({"op":"feature","name":name,"selection":selection.id,"resulting":resulting}));
        Ok(())
    }
}

// ------------------------------------------------------------------ thickness statistics

/// Per-face thickness (mm), confidence and status (low 7 bits; bit 7 = interpolated), plus
/// the artefact witness of every measured face below the artefact floor (global face index).
struct ThicknessMap {
    thickness: Vec<f32>,
    confidence: Vec<f32>,
    status: Vec<u8>,
    artefacts: BTreeMap<usize, Witness>,
    /// Measured faces below the floor that were probed for a witness.
    artefact_probed: usize,
}

fn artefact_rule(t: &ThickenProfile) -> ArtefactRule {
    ArtefactRule { max_mm: t.artefact_max_mm, sheet_max_angle_deg: t.artefact_sheet_max_angle_deg }
}

/// Witness every measured face below the artefact floor by re-casting its cone through the
/// asset's own BVH (`wallmap::near_zero_witness`).
fn classify_artefacts(asset: &ModelAsset, map: &mut ThicknessMap, rule: &ArtefactRule, built: Option<(&MeshGraph, &SpatialIndex)>) -> ModelResult<()> {
    let candidates: Vec<usize> = (0..map.thickness.len())
        .filter(|&i| map.status[i] == 0 && f64::from(map.thickness[i]) < rule.max_mm)
        .collect();
    map.artefact_probed = candidates.len();
    if candidates.is_empty() {
        return Ok(());
    }
    let profile = FragileProfile::default_profile();
    let owned;
    let (graph, index) = match built {
        Some(b) => b,
        None => {
            owned = (
                MeshGraph::build(asset, profile.limits.max_faces)?,
                SpatialIndex::build(asset, &SpatialLimits { max_elapsed_ms: 120_000, ..SpatialLimits::default() })?,
            );
            (&owned.0, &owned.1)
        }
    };
    if graph.face_count() != map.thickness.len() {
        return Err(fail("prepare_thickness_map_mismatch", "thicken", format!(
            "The thickness map has {} faces; the measured revision has {}", map.thickness.len(), graph.face_count()), 5));
    }
    let mut stack = Vec::new();
    for i in candidates {
        if let Some(w) = wallmap::near_zero_witness(graph, index, &profile.wall, rule, i as u32, &mut stack).witness {
            map.artefacts.insert(i, w);
        }
    }
    Ok(())
}

fn read_map(dir: &Path) -> ModelResult<ThicknessMap> {
    let read = |name: &str| fs::read(dir.join(name)).map_err(|e| io(&dir.join(name), e));
    let f32s = |b: Vec<u8>| -> Vec<f32> {
        b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().expect("4 bytes"))).collect()
    };
    Ok(ThicknessMap {
        thickness: f32s(read("thickness-map.f32le")?),
        confidence: f32s(read("thickness-confidence.f32le")?),
        status: read("thickness-status.u8")?,
        artefacts: BTreeMap::new(),
        artefact_probed: 0,
    })
}

fn compute_map(asset: &ModelAsset, rule: &ArtefactRule) -> ModelResult<ThicknessMap> {
    let profile = FragileProfile::default_profile();
    let index = SpatialIndex::build(asset, &SpatialLimits { max_elapsed_ms: 120_000, ..SpatialLimits::default() })?;
    let graph = MeshGraph::build(asset, profile.limits.max_faces)?;
    let map = wallmap::compute(&graph, &index, &profile.wall, None)?;
    let mut out = ThicknessMap {
        status: (0..map.thickness.len())
            .map(|i| map.status[i] as u8 | if map.interpolated[i] { 0x80 } else { 0 })
            .collect(),
        thickness: map.thickness,
        confidence: map.confidence,
        artefacts: BTreeMap::new(),
        artefact_probed: 0,
    };
    classify_artefacts(asset, &mut out, rule, Some((&graph, &index)))?;
    Ok(out)
}

#[derive(Debug, Clone, Default, Serialize)]
struct ThinStats {
    faces: u64,
    measured_faces: u64,
    thin_faces: u64,
    thin_area_mm2: f64,
    min_measured_mm: Option<f64>,
    p10_measured_mm: Option<f64>,
    /// Measured faces classified as crease/sheet/contact artefacts: excluded above.
    artefact_faces: u64,
    artefact_area_mm2: f64,
    artefact_witnesses: BTreeMap<&'static str, u64>,
    artefact_min_mm: Option<f64>,
    /// Centroid (world mm) of the thinnest artefact face.
    artefact_min_at_mm: Option<[f64; 3]>,
}

fn thin_stats(asset: &ModelAsset, map: &ThicknessMap, faces: &[FaceRef], below: f64, min_conf: f32) -> ThinStats {
    let offsets = object_offsets(asset);
    let mut s = ThinStats { faces: faces.len() as u64, ..Default::default() };
    let mut values = Vec::new();
    for &f in faces {
        let i = offsets[f.object] + f.face;
        if i >= map.thickness.len() {
            continue;
        }
        let measured = map.status[i] & 0x7f == 0 && map.status[i] & 0x80 == 0;
        if !measured || map.confidence[i] < min_conf {
            continue;
        }
        let t = f64::from(map.thickness[i]);
        if !t.is_finite() {
            continue;
        }
        if let Some(w) = map.artefacts.get(&i) {
            s.artefact_faces += 1;
            let tri = world_face(asset, f);
            s.artefact_area_mm2 += triangle_area(tri);
            *s.artefact_witnesses.entry(w.name()).or_default() += 1;
            if s.artefact_min_mm.is_none_or(|m| t < m) {
                s.artefact_min_mm = Some(t);
                s.artefact_min_at_mm = Some(std::array::from_fn(|k| r6((tri[0][k] + tri[1][k] + tri[2][k]) / 3.0)));
            }
            continue;
        }
        s.measured_faces += 1;
        values.push(t);
        if t < below {
            s.thin_faces += 1;
            s.thin_area_mm2 += triangle_area(world_face(asset, f));
        }
    }
    values.sort_by(f64::total_cmp);
    s.min_measured_mm = values.first().map(|v| r6(*v));
    s.p10_measured_mm = (!values.is_empty()).then(|| r6(values[values.len() / 10]));
    s.thin_area_mm2 = r6(s.thin_area_mm2);
    s.artefact_area_mm2 = r6(s.artefact_area_mm2);
    s.artefact_min_mm = s.artefact_min_mm.map(r6);
    s
}

fn resolved_sets(
    document: &Path,
    binding: &ModelBinding,
    asset: &ModelAsset,
) -> ModelResult<(Vec<feature::ResolvedFeature>, Vec<feature::FeatureDeclaration>)> {
    let (_, record) = store::read_records(document, Some(&binding.revision), &ImportLimits::default())?;
    let resolved = feature::resolve_features(document, &record, binding, asset, &FeatureLimits::default())?;
    Ok((resolved, record.features))
}

/// Two revisions hold the same content: every record field except identity and edit trace.
fn same_content(document: &Path, a: &ModelBinding, b: &ModelBinding) -> ModelResult<bool> {
    if a == b {
        return Ok(true);
    }
    let strip = |binding: &ModelBinding| -> ModelResult<Value> {
        let (_, record) = store::read_records(document, Some(&binding.revision), &store::unbounded_limits())?;
        let mut v = serde_json::to_value(&record).map_err(|e| fail("prepare_io", "resume", e.to_string(), 4))?;
        for key in ["revision", "parent", "edit"] {
            v[key] = Value::Null;
        }
        Ok(v)
    };
    Ok(strip(a)? == strip(b)?)
}


/// The revisions from `head` back to (excluding) `ancestor` when every one of them holds exactly
/// the ancestor's geometry (feature metadata revisions only); None otherwise.
fn metadata_chain(document: &Path, head: &ModelBinding, ancestor: &ModelBinding) -> ModelResult<Option<Vec<ModelBinding>>> {
    let geometry = |binding: &ModelBinding| -> ModelResult<(Value, Option<ModelBinding>)> {
        let (_, record) = store::read_records(document, Some(&binding.revision), &store::unbounded_limits())?;
        let v = serde_json::to_value(&record).map_err(|e| fail("prepare_io", "resume", e.to_string(), 4))?;
        let keep = ["meshes", "objects", "materials", "textures", "source", "counts", "lineage", "source_to_mm_z_up", "normalization"];
        Ok((json!(keep.iter().map(|k| (k.to_string(), v[*k].clone())).collect::<serde_json::Map<String, Value>>()), record.parent))
    };
    let (manifest, _) = store::read_records(document, None, &store::unbounded_limits())?;
    let (want, _) = geometry(ancestor)?;
    let mut chain = Vec::new();
    let mut at = head.clone();
    for _ in 0..manifest.revisions.len() {
        if at == *ancestor {
            return Ok(Some(chain));
        }
        let (g, parent) = geometry(&at)?;
        if g != want {
            return Ok(None);
        }
        chain.push(at.clone());
        match parent {
            Some(p) => at = p,
            None => return Ok(None),
        }
    }
    Ok(None)
}

// ------------------------------------------------------------------ steps

fn step_scale_place(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let op = &step.operations[0];
    let dir = ctx.run.join("steps").join(format!("{:02}-{}", step.index, step.name));
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    let selection = ctx.select_all(&dir)?;
    let reply = ctx.edit(
        step,
        started,
        record,
        "similarity",
        json!({"kind":"stored","selection":selection}),
        json!({"kind":"similarity","parameters":op["parameters"]}),
        false,
    )?;
    let mappings: Vec<DeclaredMapping> = find_key(&reply, "mappings")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    if mappings.is_empty() {
        return Err(fail("prepare_unexpected_reply", "scale_place", "The similarity edit recorded no mapping", 4));
    }
    ctx.mappings = mappings.clone();
    ctx.after_scale = Some(ctx.head.clone());
    record.summary = json!({"uniform_scale":ctx.plan.uniform_scale,"pivot_mm":ctx.plan.pivot_mm,"translate_mm":ctx.plan.translate_mm,
        "mappings":mappings,"moved_vertices":find_key(&reply,"moved_vertices"),
        "max_world_displacement_mm":find_key(&reply,"max_world_displacement_mm")});
    Ok(())
}

fn step_check(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let dir = ctx.next_dir(step, "check")?;
    let left = ctx.remaining_ms(started, step.budget_s)?;
    let path = dir.join("request.json");
    write_json(&path, &json!({"schema":"3dp/model-check-request/1","options":ctx.check_options(left)}))?;
    let (asset, status) = store::load_document_with_status(&ctx.document, Some(&ctx.head.revision), &ImportLimits::default())?;
    let binding = ModelBinding::from_status(&status)?;
    let reply = requests::check_from_request(&asset, &binding, Some(&path))?;
    write_json(&dir.join("reply.json"), &reply)?;
    ctx.check_clear = reply["checks"]["all_clear"] == true;
    let sections: Vec<Value> = reply["checks"]["checks"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| json!({"check":s["check"],"status":s["status"],"findings":s["findings"],"inconclusive":s["inconclusive"],
                    "located_examples":s["examples"].as_array().map(|e| e.iter().take(4).map(|x| x["location_mm"].clone()).collect::<Vec<_>>())}))
                .collect()
        })
        .unwrap_or_default();
    record.operations.push(json!({"op":"model check","request":path,"reply":dir.join("reply.json")}));
    record.summary = json!({"all_clear":ctx.check_clear,"sections":sections,"elapsed_ms":reply["elapsed_ms"]});
    Ok(())
}

fn step_repair(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    if ctx.check_clear {
        record.summary = json!({"outcome":"not_needed","reason":"step 2 found all eight checks clear"});
        return Ok(());
    }
    if ctx.req.repair.skip {
        return Err(fail(
            "prepare_repair_skipped_with_defects",
            "repair.skip",
            "The model has located defects and the request skips repair; the checked export would refuse",
            1,
        ));
    }
    let dir = ctx.next_dir(step, "repair")?;
    let _ = ctx.remaining_ms(started, step.budget_s)?;
    let mut request = json!({"schema":"3dp/model-repair-request/1","request_id":ctx.request_id("repair"),
        "expected_parent":ctx.head,"allow_near":ctx.req.protect});
    for (k, v) in &ctx.req.repair.parameters {
        if ["schema", "request_id", "expected_parent", "propose", "plan_only"].contains(&k.as_str()) {
            return Err(fail("prepare_invalid_request", "repair.parameters", format!("{k} is set by the recipe"), 2));
        }
        request[k] = v.clone();
    }
    let path = dir.join("request.json");
    write_json(&path, &request)?;
    let reply = super::repair_run::run(&ctx.document, &path, false)?;
    write_json(&dir.join("reply.json"), &reply)?;
    let status = reply["status"].as_str().unwrap_or("").to_string();
    record.operations.push(json!({"op":"model repair","request":path,"reply":dir.join("reply.json"),"status":status}));
    record.summary = json!({"status":status,"export_ready":reply["export_ready"],"changed":reply["changed"],
        "windows":reply["windows"].as_array().map(|w| w.len()),"method":reply["method"],"backend":reply["backend"]});
    let before = ctx.head.clone();
    let after = ctx.refresh_head()?;
    if after != before {
        record.published.push(after);
    }
    match status.as_str() {
        "repaired" | "no_op" => Ok(()),
        "partially_repaired" => {
            Err(fail(
                "prepare_repair_partial",
                "repair",
                "Repair left located findings (partially_repaired); a checked export needs all eight checks clear",
                1,
            ))
        }
        _ => {
            let r = &reply["refusal"];
            let mut details = serde_json::Map::new();
            for key in ["located", "windows_over_tolerance", "required_max_deviation_mm", "suggested_max_deviation_mm",
                "required_is_lower_bound", "all_raises_reasonable", "guidance"] {
                if !r[key].is_null() {
                    details.insert(key.into(), r[key].clone());
                }
            }
            if !reply["windows"].is_null() {
                details.insert("windows".into(), reply["windows"].clone());
            }
            details.insert("repair_reply".into(), dir.join("reply.json").display().to_string().into());
            ctx.failure_details = Some(Value::Object(details));
            Err(fail(
                r["code"].as_str().unwrap_or("prepare_repair_refused"),
                "repair",
                r["message"].as_str().unwrap_or("Repair refused"),
                r["exit"].as_i64().unwrap_or(1) as i32,
            ))
        }
    }
}

fn reply_path(record: &StepRecord) -> Value {
    record.operations.last().map(|o| o["reply"].clone()).unwrap_or(Value::Null)
}

fn overlap(a: &FaceSet, b: &FaceSet) -> u64 {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    small.faces().iter().filter(|f| large.contains(**f)).count() as u64
}

fn step_thicken(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    if ctx.req.thicken.skip {
        record.summary = json!({"outcome":"skipped by request"});
        return Ok(());
    }
    let t = ctx.profile.thicken.clone();
    let inflate_params = step.operations[1]["parameters"].clone();
    let min_wall = ctx.plan.min_wall_mm;
    let tol = inflate_params["tolerance_mm"].as_f64().unwrap_or(t.tolerance_mm);
    let below = min_wall - tol;
    // (a) FR thickness map and fragile candidates on the head, published as selections.
    let dir = ctx.next_dir(step, "fragile")?;
    let _ = ctx.remaining_ms(started, step.budget_s)?;
    let out = dir.join("fragile");
    let reply = super::fragile_run::run(super::fragile_run::FragileArgs {
        document: ctx.document.clone(),
        revision: ctx.head.revision.clone(),
        min_wall_mm: Some(min_wall),
        output: Some(out.clone()),
        profile: None,
        offset: 0,
        limit: t.candidate_limit.clamp(1, super::fragile_run::MAX_PAGE),
        images: false,
    })?;
    write_json(&dir.join("reply.json"), &reply)?;
    record.operations.push(json!({"op":"model fragile","output":out,"reply":dir.join("reply.json"),
        "candidates":reply["candidates"]["total"],"thin_regions":reply["thin_regions"]["count"]}));
    let mut map = read_map(&out)?;
    let measured_binding = ctx.head.clone();
    let (asset, _) = store::load_document_with_status(&ctx.document, Some(&measured_binding.revision), &ImportLimits::default())?;
    let rule = artefact_rule(&t);
    rule.validate().map_err(|e| fail("prepare_profile_invalid", "thicken.artefact_max_mm", e, 2))?;
    classify_artefacts(&asset, &mut map, &rule, None)?;
    let (resolved, declarations) = resolved_sets(&ctx.document, &measured_binding, &asset)?;
    let gap_kinds = &ctx.profile.residual.gap_kinds;
    let is_gap = |name: &str| {
        declarations
            .iter()
            .any(|d| d.name == name && d.kind.as_ref().is_some_and(|k| gap_kinds.contains(k)))
    };
    // (b) Per-feature thin statistics before.
    let mut before = serde_json::Map::new();
    for f in &resolved {
        if let Resolution::Resolved { set, .. } = &f.status {
            before.insert(f.name.clone(), json!(thin_stats(&asset, &map, set.faces(), below, t.min_confidence)));
        }
    }
    // (c) Targets.
    let mut targets: Vec<(String, Vec<String>)> = Vec::new(); // (feature name, permits)
    let mut reported: Vec<Value> = Vec::new();
    for name in &ctx.permitted {
        let thin = before.get(name).and_then(|s| s["thin_area_mm2"].as_f64()).unwrap_or(0.0);
        if thin >= t.min_thin_area_mm2 {
            targets.push((name.clone(), vec![name.clone()]));
        } else {
            reported.push(json!({"feature":name,"outcome":"permitted but not thin","thin_area_mm2":thin}));
        }
    }
    for name in &ctx.req.thicken.targets {
        targets.push((name.clone(), Vec::new()));
    }
    let mut auto_selections: Vec<(String, SelectionRef)> = Vec::new();
    if ctx.req.thicken.auto.unwrap_or(true) {
        let blockers: Vec<(&str, &FaceSet, &str)> = resolved
            .iter()
            .filter_map(|f| match &f.status {
                Resolution::Resolved { set, .. } if f.protect || is_gap(&f.name) || ctx.permitted.contains(&f.name) => {
                    let why = if ctx.permitted.contains(&f.name) {
                        "permitted feature (thickened as a whole)"
                    } else if is_gap(&f.name) {
                        "declared gap"
                    } else {
                        "protected feature"
                    };
                    Some((f.name.as_str(), set, why))
                }
                _ => None,
            })
            .collect();
        let items = reply["candidates"]["items"].as_array().cloned().unwrap_or_default();
        for item in items {
            let rank = item["rank"].as_u64().unwrap_or(0);
            let kind = item["kind"].as_str().unwrap_or("");
            let p10 = item["metrics"]["p10_thickness_mm"].as_f64().unwrap_or(f64::INFINITY);
            let reasons: Vec<String> = item["reasons"]
                .as_array()
                .map(|r| r.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let mut entry = json!({"rank":rank,"kind":kind,"p10_thickness_mm":p10,"reasons":reasons,
                "bounds_mm":item["metrics"]["bounds_mm"],"selection":item["selection"]["id"]});
            if !(p10 < min_wall) {
                continue; // not thin at the declared minimum: nothing to do or report
            }
            if !t.auto_kinds.iter().any(|k| k == kind) {
                entry["outcome"] = json!("reported, kind not thickened automatically");
                reported.push(entry);
                continue;
            }
            let length = item["metrics"]["length_mm"].as_f64().unwrap_or(0.0);
            entry["length_mm"] = json!(length);
            if length < t.auto_min_length_factor * min_wall {
                // Shorter than the wall it would need: a surface bump or tuft, not a feature.
                entry["outcome"] = json!("reported, shorter than auto_min_length_factor x min wall (surface detail)");
                reported.push(entry);
                continue;
            }
            entry["confidence"] = item["confidence"].clone();
            entry["median_confidence"] = item["metrics"]["median_confidence"].clone();
            entry["faces"] = item["metrics"]["faces"].clone();
            if reasons.iter().any(|r| t.skip_reasons.contains(r))
                || !matches!(item["confidence"].as_str(), Some("medium" | "high"))
                || !entry["median_confidence"].as_f64().is_some_and(|c| c >= f64::from(t.min_confidence))
            {
                entry["review_required"] = json!(true);
                entry["outcome"] = json!("reported, low confidence or possible self-contact");
                reported.push(entry);
                continue;
            }
            let Ok(selection) = serde_json::from_value::<SelectionRef>(item["selection"].clone()) else {
                continue;
            };
            let (_, set) = select_store::read_selection(
                &ctx.document,
                &selection,
                &asset,
                &measured_binding,
                &SelectionStoreLimits::default(),
            )?;
            if let Some((name, _, why)) = blockers.iter().find(|(_, b, _)| overlap(&set, b) > 0) {
                entry["outcome"] = json!(format!("reported, overlaps {why} {name}"));
                reported.push(entry);
                continue;
            }
            entry["outcome"] = json!("selected for automatic thickening");
            entry["target"] = json!(format!("thin-auto-r{rank}"));
            reported.push(entry);
            auto_selections.push((format!("thin-auto-r{rank}"), selection));
        }
    }
    // Name automatic targets as ordinary (unprotected) features so they carry through edits.
    for (name, selection) in &auto_selections {
        if declarations.iter().any(|d| &d.name == name) {
            return Err(fail("prepare_feature_name_taken", "thicken", format!("Feature name {name} already exists"), 5));
        }
        ctx.declare(step, record, name, selection, "thin_target")?;
        targets.push((name.clone(), Vec::new()));
    }
    // Protected (non-permitted) thin regions: reported, never edited.
    let mut protected_thin = Vec::new();
    for f in &resolved {
        if f.protect && !ctx.permitted.contains(&f.name) {
            let Some(s) = before.get(&f.name) else {
                continue; // unresolved: reported by validation and the final preservation check
            };
            if s["thin_area_mm2"].as_f64().unwrap_or(0.0) >= t.min_thin_area_mm2 {
                protected_thin.push(json!({"feature":f.name,"stats":s}));
            }
        }
    }
    // The classification is recorded before any inflate, so a failed target still shows it.
    record.summary = json!({"min_wall_mm":min_wall,"min_wall_source":ctx.plan.min_wall_source,
        "targets_planned":targets.iter().map(|(n, p)| json!({"feature":n,"permit":p})).collect::<Vec<_>>(),
        "candidates":reported,"protected_thin_regions":protected_thin,"features_before":before});
    // (d) One inflate edit per target, through the ordinary transaction.
    let mut inflated = Vec::new();
    for (name, permits) in &targets {
        let mut params = inflate_params.clone();
        if let Some(src) = ctx.plan.min_wall_source.get("sha256") {
            params["min_wall_source"] = json!({"path":ctx.plan.min_wall_source["path"],"sha256":src,"pointers":ctx.plan.min_wall_source["pointers"]});
        }
        params["permit"] = json!(permits
            .iter()
            .map(|p| json!({"feature":p,"max_displacement_mm":params["max_displacement_mm"]}))
            .collect::<Vec<_>>());
        match ctx.edit(
            step,
            started,
            record,
            "inflate",
            json!({"kind":"feature","name":name}),
            json!({"kind":"inflate","parameters":params}),
            true,
        ) {
            Ok(reply) => {
                let report = find_key(&reply, "inflate").cloned().unwrap_or(Value::Null);
                inflated.push(json!({"feature":name,"permit":permits,"outcome":"thickened",
                    "max_travel_mm":report["max_world_displacement_mm"],"passes":report["passes"],
                    "core_before":report["core_before"],"core_after":report["core_after"],"gate":report["gate"],
                    "reply":reply_path(record)}));
            }
            Err(e) if e.code == "edit_no_change" => {
                inflated.push(json!({"feature":name,"permit":permits,"outcome":"not_needed","reason":e.message}));
            }
            Err(e) => {
                let automatic = auto_selections.iter().any(|(target, _)| target == name);
                let details = json!({"feature":name,"automatic":automatic,"message":e.message,
                    "code":e.code,"falloff_mm":inflate_params["falloff_mm"],
                    "operation":record.operations.last(),"measurement":e.details});
                // No geometry was published for this inferred target. Preserve the
                // refusal as a blocking finding while gathering offline slice evidence.
                // A named user target, collision or other edit failure still stops here.
                if automatic && e.code == "edit_thickness_unmeasured" {
                    inflated.push(json!({"feature":name,"outcome":"unmeasured","details":details}));
                    continue;
                }
                ctx.failure_details = Some(details);
                record.summary["targets"] = json!(inflated);
                return Err(e);
            }
        }
    }
    // (e) Thickness after, on the same feature names (computed fresh on the new head).
    let mut after = serde_json::Map::new();
    if inflated.iter().any(|i| i["outcome"] == "thickened") {
        let (asset_after, status) = store::load_document_with_status(&ctx.document, Some(&ctx.head.revision), &ImportLimits::default())?;
        let binding = ModelBinding::from_status(&status)?;
        let map_after = compute_map(&asset_after, &rule)?;
        let (resolved_after, _) = resolved_sets(&ctx.document, &binding, &asset_after)?;
        for f in &resolved_after {
            if let Resolution::Resolved { set, .. } = &f.status {
                after.insert(f.name.clone(), json!(thin_stats(&asset_after, &map_after, set.faces(), below, t.min_confidence)));
            }
        }
    }
    let mut whole_before = {
        let all: Vec<FaceRef> = faces_of(&asset).collect();
        json!(thin_stats(&asset, &map, &all, below, t.min_confidence))
    };
    // A ray that reaches the probe limit gives a lower bound, not a measured exit.
    for field in ["sampled_faces", "at_least_probe_faces", "unresolved_faces", "complete"] {
        whole_before[field] = reply["coverage"]["wall"][field].clone();
    }
    ctx.thin = json!({"min_wall_mm":min_wall,"thin_below_mm":below,"measured_on":measured_binding,
        "artefacts":{"rule":rule.describe(),"probed_faces":map.artefact_probed,"artefact_faces":map.artefacts.len(),
            "excluded_from":"thin_faces, thin_area_mm2, min/p10 and the protected_thin_region residual"},
        "whole_model_before":whole_before,"features_before":before,"features_after":after,"protected_thin":protected_thin});
    record.summary = json!({"min_wall_mm":min_wall,"min_wall_source":ctx.plan.min_wall_source,"targets":inflated,
        "candidates":reported,"protected_thin_regions":protected_thin,"whole_model_before":whole_before});
    Ok(())
}

fn step_base(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let ops = step.operations.clone();
    let mut done = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let kind = op["op"].as_str().unwrap_or("none");
        if kind == "none" {
            continue;
        }
        let dir = ctx
            .run
            .join("steps")
            .join(format!("{:02}-{}", step.index, step.name))
            .join(format!("select-{i}"));
        fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        let selection = ctx.select_all(&dir)?;
        let (asset, _) = store::load_document_with_status(&ctx.document, Some(&ctx.head.revision), &ImportLimits::default())?;
        let material = if asset.materials.is_empty() { Value::Null } else { json!(0) };
        let mut parameters = op["parameters"].clone();
        match kind {
            "cut" => parameters["style"] = json!({"material":material,"colour":null}),
            "construct" => parameters["primitive"]["material"] = material,
            _ => {}
        }
        drop(asset);
        let reply = ctx.edit(
            step,
            started,
            record,
            kind,
            json!({"kind":"stored","selection":selection}),
            json!({"kind":kind,"parameters":parameters}),
            true,
        )?;
        done.push(json!({"op":kind,"removed_faces":find_key(&reply,"removed_faces"),
            "generated_faces":find_key(&reply,"generated_faces"),"added_volume_mm3":find_key(&reply,"added_volume_mm3")}));
    }
    record.summary = json!({"intent":ctx.req.base,"operations":done});
    Ok(())
}

fn step_text(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let ops = step.operations.clone();
    let mut done = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let dir = ctx
            .run
            .join("steps")
            .join(format!("{:02}-{}", step.index, step.name))
            .join(format!("select-{i}"));
        fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        let selection = ctx.select_all(&dir)?;
        let reply = ctx.edit(
            step,
            started,
            record,
            "text",
            json!({"kind":"stored","selection":selection}),
            json!({"kind":"text","parameters":op["parameters"].clone()}),
            true,
        )?;
        let text = find_key(&reply, "text").cloned().unwrap_or(Value::Null);
        let plan = &text["plan"];
        done.push(json!({"text":plan["text"],"mode":plan["mode"],"font":plan["font"],
            "footprint_area_mm2":plan["footprint_area_mm2"],"legibility":plan["legibility"],
            "attachment":plan["attachment"],"volume_change_mm3":text["volume_change_mm3"],
            "expected_volume_change_mm3":plan["expected_volume_change_mm3"],"cap_area_mm2":text["cap_area_mm2"],
            "generated_faces":text["generated_faces"],"generated_membership_sha256":text["generated_membership_sha256"],
            "glyph_cross_check":text["glyph_cross_check"],"backend":text["backend"]}));
    }
    record.summary = json!({"items":done});
    Ok(())
}

fn step_export(ctx: &mut Ctx, step: &PlanStep, started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let dir = ctx.next_dir(step, "export")?;
    let op = &step.operations[0];
    let left = ctx.remaining_ms(started, step.budget_s)?;
    // The checked export runs all eight checks on the source and on the reopened bytes with the
    // same limits the recipe's edits use (the interactive defaults stop early on 1M faces).
    let mut request = json!({"schema":"3dp/model-export-request/1","model":ctx.head,"format":op["format"],"attribute_loss":"allow_reported",
        "limits":{"max_work_steps":ctx.profile.edit.max_work_steps,"max_admitted_bytes":ctx.profile.edit.max_bytes,
            "max_elapsed_ms":left,"check":ctx.check_options(left)}});
    if op["format"] == "stl" {
        request["max_stl_position_error_mm"] = op["max_stl_position_error_mm"].clone();
    }
    let path = dir.join("request.json");
    write_json(&path, &request)?;
    let reply = export_adapter::export_from_request(&ctx.document, None, &path, &ImportLimits::default())?;
    write_json(&dir.join("reply.json"), &reply)?;
    let record_path = PathBuf::from(reply["record"]["path"].as_str().unwrap_or_default());
    let export_dir = record_path
        .parent()
        .ok_or_else(|| fail("prepare_unexpected_reply", "export", "Export reply names no record", 4))?
        .to_path_buf();
    let name = export_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let format = reply["format"].as_str().unwrap_or("stl").to_string();
    let mesh = export_dir.join(format!("model.{format}"));
    let mesh_sha = crate::evidence::digest(&mesh).map_err(|e| io(&mesh, e))?;
    let map: Value = fs::read(export_dir.join("feature-map.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let names: Vec<Value> = map["features"]
        .as_array()
        .map(|f| f.iter().map(|x| json!({"id":x["feature_id"],"name":x["name"],"protect":x["protect"],"mapping":x["mapping"]["mapping"],"faces":x["mapping"]["faces"]})).collect())
        .unwrap_or_default();
    let info = json!({"name":name,"directory":export_dir,"mesh":mesh,"mesh_sha256":mesh_sha,"format":format,
        "triangles":reply["triangles"],"record":reply["record"],"feature_map_complete":map["complete"],"features":names,
        "triangle_sets":reply["record"].get("triangle_sets").cloned().unwrap_or(Value::Null)});
    record.operations.push(json!({"op":"model export","request":path,"reply":dir.join("reply.json")}));
    record.summary = info.clone();
    ctx.export = Some(info);
    Ok(())
}

fn label_from(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' { c } else { '-' }
        })
        .collect();
    out.truncate(48);
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() { "prepare".into() } else { trimmed }
}

fn step_slice(ctx: &mut Ctx, step: &PlanStep, _started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let export = ctx.export.clone().ok_or_else(|| fail("prepare_missing_export", "slice", "No export to slice", 1))?;
    let dir = ctx.next_dir(step, "slice")?;
    let project = match &ctx.req.slice.project {
        Some(p) => p.clone(),
        None => ctx.run.join("slice-project"),
    };
    fs::create_dir_all(&project).map_err(|e| io(&project, e))?;
    let label = ctx
        .req
        .slice
        .label
        .clone()
        .unwrap_or_else(|| label_from(&format!("{}-{}", ctx.rid, export["name"].as_str().unwrap_or("e"))));
    let exe = std::env::current_exe().map_err(|e| fail("prepare_environment", "slice", e.to_string(), 3))?;
    let mut argv: Vec<String> = vec![
        "slice".into(),
        "--project".into(),
        project.display().to_string(),
        "--model".into(),
        export["mesh"].as_str().unwrap_or_default().into(),
        "--label".into(),
        label,
        "--route".into(),
        "qidi".into(),
        "--process".into(),
        ctx.plan.slice_settings["process"].as_str().unwrap_or_default().to_string(),
        "--filaments".into(),
        ctx.plan.slice_settings["filaments"].as_str().unwrap_or_default().to_string(),
    ];
    if let Some(m) = &ctx.req.slice.machine {
        argv.push("--machine".into());
        argv.push(m.clone());
    }
    write_json(&dir.join("argv.json"), &json!({"program":exe,"argv":argv}))?;
    let output = std::process::Command::new(&exe)
        .args(&argv)
        .current_dir(&ctx.root)
        .output()
        .map_err(|e| fail("prepare_environment", "slice", format!("{}: {e}", exe.display()), 3))?;
    fs::write(dir.join("stdout.json"), &output.stdout).map_err(|e| io(&dir, e))?;
    fs::write(dir.join("stderr.txt"), &output.stderr).map_err(|e| io(&dir, e))?;
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let code = output.status.code().unwrap_or(4);
    record.operations.push(json!({"op":"3dp slice","argv":argv,"exit":code,"stdout":dir.join("stdout.json"),"stderr":dir.join("stderr.txt")}));
    if code != 0 {
        let e = &body["error"];
        // The slicer can block before feedback runs. Keep its failed attempt and
        // layer evidence visible without promoting it to a successful slice.
        let mut details = json!({"attempt_directory":body["attempt_directory"],"failed_gate":body["failed_gate"],"hint":e["hint"]});
        if e["code"] == "model_island_foundations"
            && let Some(attempt) = body["attempt_directory"].as_str()
        {
            let path = Path::new(attempt).join("support-coverage.json");
            details["report"] = json!(path);
            if let Ok(bytes) = fs::read(&path)
                && let Ok(audit) = serde_json::from_slice::<Value>(&bytes)
            {
                details["sha256"] = json!(crate::evidence::digest_bytes(&bytes));
                for key in ["complete", "unsupported_component_count", "findings", "findings_truncated"] {
                    details[key] = audit[key].clone();
                }
            }
        }
        ctx.failure_details = Some(details);
        return Err(fail(
            e["code"].as_str().unwrap_or("prepare_slice_failed"),
            "slice",
            format!("3dp slice exited {code}: {}", e["message"].as_str().unwrap_or("no JSON error")),
            if (1..=5).contains(&code) || code == 130 { code } else { 4 },
        ));
    }
    let attempt = body["attempt_directory"].clone();
    let info = json!({"attempt_directory":attempt,"attempt":body["attempt"],"route":body["route"],
        "gcode":body["gcode"],"grams":body["grams"],"time_s":body["time_s"],"time_basis":body["time_basis"],
        "layer_height":body["layer_height"],"bbox_mm":body["bbox_mm"],"print_start":body["print_start"],
        "gates":body["gates"],"slicer_sha256":body["slicer_sha256"],"input_mesh_sha256":export["mesh_sha256"],
        "printing":false});
    record.summary = info.clone();
    ctx.slice = Some(info);
    Ok(())
}

fn step_feedback(ctx: &mut Ctx, step: &PlanStep, _started: Instant, record: &mut StepRecord) -> ModelResult<()> {
    let export = ctx.export.clone().ok_or_else(|| fail("prepare_missing_export", "feedback", "No export", 1))?;
    let slice = ctx.slice.clone().ok_or_else(|| fail("prepare_missing_slice", "feedback", "No slice", 1))?;
    let dir = ctx.next_dir(step, "feedback")?;
    let out = dir.join("feedback");
    let reply = super::feedback::run(super::feedback::FeedbackOptions {
        document: ctx.document.clone(),
        export: export["name"].as_str().unwrap_or_default().into(),
        slice: PathBuf::from(slice["attempt_directory"].as_str().unwrap_or_default()),
        fragile: ctx.req.fragile.clone(),
        output: out.clone(),
        policy: None,
    })?;
    write_json(&dir.join("reply.json"), &reply)?;
    record.operations.push(json!({"op":"model feedback","output":out,"reply":dir.join("reply.json")}));
    let (exit, error) = super::cli::result_status("model feedback", &reply);
    record.summary = json!({"placement":reply["placement"],"counts":reply["counts"],"feature_summary":reply["feature_summary"],
        "coverage":reply["coverage"],"feedback":out.join("feedback.json"),"feedback_sha256":reply["feedback"]["sha256"]});
    ctx.feedback = Some(reply);
    if let Some(e) = error {
        return Err(fail(&e.code, "feedback", e.message, exit));
    }
    Ok(())
}

// ------------------------------------------------------------------ final verification

/// Canonical world corners of a face (signed zero folded), as an exact multiset key.
fn key(corners: [[f64; 3]; 3]) -> [u64; 9] {
    let mut k = [0u64; 9];
    for (c, p) in corners.iter().enumerate() {
        for a in 0..3 {
            k[c * 3 + a] = (p[a] + 0.0).to_bits();
        }
    }
    k
}

/// A start-revision face as it must appear after the declared similarity.
fn mapped_start_face(asset: &ModelAsset, f: FaceRef, mappings: &[DeclaredMapping]) -> [[f64; 3]; 3] {
    let object = &asset.objects[f.object];
    let mesh = &asset.meshes[object.mesh];
    let m = mappings.iter().find(|m| m.object == f.object);
    mesh.triangles[f.face].map(|v| {
        let p = mesh.positions[v as usize];
        match m {
            Some(d) if d.store == MappingStore::Bake => {
                operations::world(&IDENTITY, operations::world(d.baked_matrix.as_ref().expect("bake matrix"), p))
            }
            Some(d) => operations::world(&d.child_transform, p),
            None => operations::world(&object.transform, p),
        }
    })
}

fn declared_world(d: &DeclaredMapping, p: [f64; 3]) -> [f64; 3] {
    operations::world(&d.world_mm, operations::world(&d.parent_transform, p))
}

#[derive(Debug, Serialize)]
struct Preservation {
    feature: String,
    protect: bool,
    permitted: bool,
    gap: bool,
    start_faces: u64,
    final_faces: Option<u64>,
    unchanged_up_to_mapping: bool,
    missing_or_changed: u64,
    extra: u64,
    /// max |declared W(start world) - final world| over the feature's corners (rounding only).
    max_deviation_from_declared_mm: f64,
    /// Set when the feature's membership was revised during this run (after the start revision):
    /// it is then verified against that revised membership, and this says what it gave up.
    #[serde(skip_serializing_if = "Option::is_none")]
    membership_revised: Option<Value>,
}

fn verify_features(ctx: &Ctx, start_asset: &ModelAsset, final_asset: &ModelAsset, final_binding: &ModelBinding) -> ModelResult<Vec<Preservation>> {
    let (start_resolved, start_decl) = resolved_sets(&ctx.document, &ctx.plan.start, start_asset)?;
    let (final_resolved, _) = resolved_sets(&ctx.document, final_binding, final_asset)?;
    // Features revised after the start (between a refusal and this resumed run) are verified
    // against their revised membership on the baseline, which already lies in the final frame.
    let baseline = if ctx.baseline != ctx.plan.start {
        let (asset, _) = store::load_document_with_status(&ctx.document, Some(&ctx.baseline.revision), &ImportLimits::default())?;
        let (resolved, decl) = resolved_sets(&ctx.document, &ctx.baseline, &asset)?;
        Some((asset, resolved, decl))
    } else {
        None
    };
    let gap_kinds = &ctx.profile.residual.gap_kinds;
    let mut out = Vec::new();
    for f in &start_resolved {
        let gap = start_decl
            .iter()
            .any(|d| d.name == f.name && d.kind.as_ref().is_some_and(|k| gap_kinds.contains(k)));
        if !f.protect && !gap {
            continue;
        }
        let Resolution::Resolved { set, .. } = &f.status else {
            continue;
        };
        let mut expected: Vec<[u64; 9]> = set.faces().iter().map(|&x| key(mapped_start_face(start_asset, x, &ctx.mappings))).collect();
        let start_revisions = start_decl.iter().find(|d| d.id == f.feature_id).map_or(0, |d| d.revisions.len());
        let mut membership_revised = None;
        let mut still_protected = f.protect;
        if let Some((b_asset, b_resolved, b_decl)) = &baseline
            && let Some(d) = b_decl.iter().find(|d| d.id == f.feature_id)
            && d.revisions.len() > start_revisions
        {
            still_protected = d.protect;
            let revised: Vec<[u64; 9]> = match b_resolved.iter().find(|r| r.feature_id == f.feature_id).map(|r| &r.status) {
                Some(Resolution::Resolved { set: b_set, .. }) => b_set.faces().iter().map(|&x| key(world_face(b_asset, x))).collect(),
                _ => Vec::new(),
            };
            let start_keys: std::collections::BTreeSet<[u64; 9]> = expected.iter().copied().collect();
            let revised_keys: std::collections::BTreeSet<[u64; 9]> = revised.iter().copied().collect();
            membership_revised = Some(json!({"at":ctx.baseline,"start_faces":start_keys.len(),"revised_faces":revised_keys.len(),
                "released_faces":start_keys.difference(&revised_keys).count(),"added_faces":revised_keys.difference(&start_keys).count(),
                "protect":d.protect,"reasons":d.revisions[start_revisions..].iter().map(|r| r.reason.clone()).collect::<Vec<_>>()}));
            expected = revised;
        }
        if !still_protected && !gap {
            continue;
        }
        let mut deviation = 0.0f64;
        for &x in set.faces() {
            if let Some(d) = ctx.mappings.iter().find(|m| m.object == x.object) {
                let object = &start_asset.objects[x.object];
                let mesh = &start_asset.meshes[object.mesh];
                let mapped = mapped_start_face(start_asset, x, &ctx.mappings);
                for (c, &v) in mesh.triangles[x.face].iter().enumerate() {
                    let w = declared_world(d, mesh.positions[v as usize]);
                    for a in 0..3 {
                        deviation = deviation.max((w[a] - mapped[c][a]).abs());
                    }
                }
            }
        }
        let final_set = final_resolved.iter().find(|r| r.feature_id == f.feature_id).and_then(|r| match &r.status {
            Resolution::Resolved { set, .. } => Some(set),
            Resolution::Unresolved { .. } => None,
        });
        let (unchanged, missing, extra, final_faces) = match final_set {
            None => (false, set.len() as u64, 0, None),
            Some(fs_) => {
                let mut actual: Vec<[u64; 9]> = fs_.faces().iter().map(|&x| key(world_face(final_asset, x))).collect();
                expected.sort_unstable();
                actual.sort_unstable();
                let (mut i, mut j, mut common) = (0, 0, 0u64);
                while i < expected.len() && j < actual.len() {
                    match expected[i].cmp(&actual[j]) {
                        std::cmp::Ordering::Equal => {
                            common += 1;
                            i += 1;
                            j += 1;
                        }
                        std::cmp::Ordering::Less => i += 1,
                        std::cmp::Ordering::Greater => j += 1,
                    }
                }
                let missing = expected.len() as u64 - common;
                let extra = actual.len() as u64 - common;
                (missing == 0 && extra == 0, missing, extra, Some(fs_.len() as u64))
            }
        };
        out.push(Preservation {
            feature: f.name.clone(),
            protect: f.protect,
            permitted: ctx.permitted.contains(&f.name),
            gap,
            start_faces: set.len() as u64,
            final_faces,
            unchanged_up_to_mapping: unchanged,
            missing_or_changed: missing,
            extra,
            max_deviation_from_declared_mm: deviation,
            membership_revised,
        });
    }
    Ok(out)
}

fn whole_model_change(ctx: &Ctx, start_asset: &ModelAsset, final_asset: &ModelAsset) -> Value {
    let mut expected: Vec<[u64; 9]> = faces_of(start_asset).map(|f| key(mapped_start_face(start_asset, f, &ctx.mappings))).collect();
    let mut actual: Vec<[u64; 9]> = faces_of(final_asset).map(|f| key(world_face(final_asset, f))).collect();
    expected.sort_unstable();
    actual.sort_unstable();
    let (mut i, mut j, mut common) = (0, 0, 0u64);
    while i < expected.len() && j < actual.len() {
        match expected[i].cmp(&actual[j]) {
            std::cmp::Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    json!({"start_faces":expected.len(),"final_faces":actual.len(),"unchanged_up_to_mapping":common,
        "start_faces_changed_or_removed":expected.len() as u64 - common,"final_faces_new_or_changed":actual.len() as u64 - common})
}

fn contact_area(asset: &ModelAsset, profile: &BaseProfile) -> (f64, f64) {
    let Some(b) = world_bounds(asset) else { return (0.0, 0.0) };
    let z0 = b[0][2];
    let mut area = 0.0;
    for f in faces_of(asset) {
        let t = world_face(asset, f);
        if t.iter().all(|p| (p[2] - z0).abs() <= profile.contact_tolerance_mm) {
            let a = [t[1][0] - t[0][0], t[1][1] - t[0][1], t[1][2] - t[0][2]];
            let c = [t[2][0] - t[0][0], t[2][1] - t[0][1], t[2][2] - t[0][2]];
            let n = [a[1] * c[2] - a[2] * c[1], a[2] * c[0] - a[0] * c[2], a[0] * c[1] - a[1] * c[0]];
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 0.0 && n[2] / len < -profile.contact_normal_z {
                area += 0.5 * len;
            }
        }
    }
    (z0, r6(area))
}

/// The default observation and before/after comparison share camera directions.
pub(super) fn overview_views(v: &ViewsProfile, bounds: Option<[[f64; 3]; 2]>) -> Vec<Value> {
    v.overview.iter().map(|d| json!({
        "id":d.id,"mode":"neutral","camera":{"type":"fit","direction":d.direction,"up":d.up,
        "width":v.image_px,"height":v.image_px,"padding_mm":v.padding_mm,"bounds_mm":bounds}
    })).collect()
}

fn render_views(ctx: &Ctx, before: &ModelBinding, after: &ModelBinding, closeups: &[(String, [[f64; 3]; 2], [f64; 3])]) -> Value {
    let attempt = || -> ModelResult<Value> {
        let (a0, s0) = store::load_document_with_status(&ctx.document, Some(&before.revision), &ImportLimits::default())?;
        let (a1, s1) = store::load_document_with_status(&ctx.document, Some(&after.revision), &ImportLimits::default())?;
        let (b0, b1) = (world_bounds(&a0).unwrap_or([[0.0; 3]; 2]), world_bounds(&a1).unwrap_or([[0.0; 3]; 2]));
        let union: [[f64; 3]; 2] = [
            std::array::from_fn(|k| b0[0][k].min(b1[0][k])),
            std::array::from_fn(|k| b0[1][k].max(b1[1][k])),
        ];
        let v = &ctx.profile.views;
        let mut views = overview_views(v, Some(union));
        for (name, b, direction) in closeups {
            let m = v.closeup_margin_mm;
            let id = format!("closeup-{}", label_from(name));
            let up = if direction[2].abs() > 0.95 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
            views.push(json!({"id":id,"mode":"neutral","camera":{"type":"fit","direction":direction,"up":up,
                "width":v.image_px,"height":v.image_px,"padding_mm":0.0,
                "bounds_mm":[[b[0][0]-m,b[0][1]-m,b[0][2]-m],[b[1][0]+m,b[1][1]+m,b[1][2]+m]]}}));
        }
        let request = json!({"schema":"3dp/model-observe-request/1","views":views});
        let dir = ctx.run.join("views");
        fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        let path = dir.join("views-request.json");
        write_json(&path, &request)?;
        let r0 = requests::observe_from_request(&a0, &ModelBinding::from_status(&s0)?, &path, &dir.join("before"))?;
        let r1 = requests::observe_from_request(&a1, &ModelBinding::from_status(&s1)?, &path, &dir.join("after"))?;
        let images = |r: &Value| -> Vec<Value> {
            r["views"].as_array().map(|vs| vs.iter().map(|x| json!({"id":x["id"],"image":x["image"]})).collect()).unwrap_or_default()
        };
        Ok(json!({"status":"rendered","before_revision":before,"after_revision":after,"request":path,
            "matched":"identical fit cameras over the union of both revisions' bounds",
            "before":images(&r0),"after":images(&r1)}))
    };
    attempt().unwrap_or_else(|e| json!({"status":"unavailable","error":err_json(&e)}))
}

// ------------------------------------------------------------------ entry point

fn load_profile(path: Option<&Path>) -> ModelResult<(PrepareProfile, Value)> {
    match path {
        None => Ok((
            PrepareProfile::default_profile(),
            json!({"source":"embedded","sha256":crate::evidence::digest_bytes(DEFAULT_PROFILE.as_bytes())}),
        )),
        Some(p) => {
            let bytes = fs::read(p).map_err(|e| fail("prepare_profile_missing", "profile", format!("{}: {e}", p.display()), 2))?;
            let text = String::from_utf8(bytes.clone()).map_err(|_| fail("prepare_invalid_profile", "profile", "Profile is not UTF-8", 2))?;
            Ok((PrepareProfile::parse(&text)?, json!({"source":p,"sha256":crate::evidence::digest_bytes(&bytes)})))
        }
    }
}

pub fn contract() -> Value {
    json!({"command":"model prepare --document DOC (--height-mm N [--base-mm N] [--wall-mm N] [--protect NAME] [--fragile NAME] | --request prepare.json) (--plan-only | --output NEW_RUN_DIR) [--profile FILE] [--resume PREVIOUS_RUN_DIR --from-step STEP]",
        "request_schema":REQUEST_SCHEMA,"result_schema":RESULT_SCHEMA,"profile_schema":PROFILE_SCHEMA,"steps":STEPS,"optional_steps":["text"],
        "expansion":"A fixed declared list of eight steps (nine when the request has text), returned before running (--plan-only) and with the result. Each step is an ordinary request: similarity edit, model check, model repair, model fragile + inflate edits, cut/construct/blend edits, text edits (only with request.text), model export, 3dp slice --route qidi (offline), model feedback.",
        "unmeasured_auto":"A refused automatic inflation without a measurable core leaves that region unchanged. An offline diagnostic slice can still run. The refusal blocks readiness.",
        "failure":"A failed step stops the recipe with the step, reason and last good revision; status failed, ready false, exit = the step's exit code. head states exactly what the head holds (it is left there for --resume). failure.details carries the refusing operation's located measurements; failure.recovery (also the envelope's recovery[]) gives real argv: recovery[0] resumes from the failed step with a request copy under RUN/next/, and a protected-defect refusal adds select (difference query over a feature binding) and feature-revise templates.",
        "slice_defaults":"slice.process/slice.filaments default to the profile's [slice] figurine process; slice_settings echoes the chosen process, its origin and the reason.",
        "ready":"True only when every step completed and no blocking residual remains (unresolved or changed protected feature, changed declared gap, protected thin region or fragile support contact not explicitly accepted, or any floating island in the slice, which cannot be accepted).",
        "rerun":"--resume RUN --from-step NAME: earlier steps' expansions must be unchanged; the document is walked back with ordinary model undo to the revision before that step. Feature-only revisions on top of the previous run's last revision are kept when nothing needs walking back; a protected feature revised that way is verified against its revised membership and reported as protected_membership_revised.",
        "defaults":PrepareProfile::default_profile(),
        "printing":false,
        "not_claimed":"A prepared, sliced candidate is not physical printability or acceptance; nothing here uploads or prints."})
}

/// Path checks only. Execution still enforces the actual worker and resource limits.
pub fn availability() -> Value {
    let worker = super::construct_worker::worker_path();
    let scratch = super::construct_worker::scratch_root();
    json!({
        "worker": worker.as_deref().is_ok_and(crate::machine::is_executable),
        "scratch_directory": scratch.is_ok(),
        "scratch_override": std::env::var_os("FMODELLER_WORKER_SCRATCH").is_some(),
    })
}

fn prepare_input(args: &PrepareArgs) -> ModelResult<(PrepareRequest, Vec<u8>)> {
    if let Some(path) = &args.request {
        return requests::read_request_snapshot(path);
    }
    let head = ModelBinding::from_status(&store::status(&args.document)?)?;
    let (_, record) = store::read_records(&args.document, Some(&head.revision), &ImportLimits::default())?;
    let mut protect = args.protect.clone();
    for feature in &record.features {
        if feature.protect && !protect.contains(&feature.name) {
            protect.push(feature.name.clone());
        }
    }
    let base = match args.base_mm {
        Some(h) => json!({"kind":"attached","height_mm":h}),
        None => json!({"kind":"none"}),
    };
    let wall = match args.wall_mm {
        Some(mm) => json!({"mm":mm}),
        None => json!({"from_process":true}),
    };
    let request = json!({
        "schema":REQUEST_SCHEMA, "request_id":uuid::Uuid::new_v4().to_string(),
        "expected_parent":head, "target_height_mm":args.height_mm,
        "protect":protect, "fragile":args.fragile, "min_wall":wall, "base":base,
    });
    let bytes = serde_json::to_vec_pretty(&request).map_err(|e| fail("prepare_io", "request", e.to_string(), 4))?;
    let typed = serde_json::from_slice(&bytes).map_err(|e| fail("prepare_invalid_request", "request", e.to_string(), 2))?;
    Ok((typed, bytes))
}

pub fn run(args: PrepareArgs) -> ModelResult<Value> {
    let started = Instant::now();
    let (profile, profile_source) = load_profile(args.profile.as_deref())?;
    let (req, request_bytes) = prepare_input(&args)?;
    requests::require_schema(&req.schema, REQUEST_SCHEMA)?;
    if req.request_id.is_empty()
        || req.request_id.len() > 80
        || !req.request_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(fail("prepare_invalid_request", "request_id", "request_id must be 1-80 ASCII letters, digits, '-' or '_'", 2));
    }
    for step in req.budgets.steps.keys() {
        if !STEPS.contains(&step.as_str()) {
            return Err(fail("prepare_invalid_request", "budgets.steps", format!("Unknown step {step}"), 2));
        }
    }
    if !args.plan_only {
        match fs::symlink_metadata(&args.output) {
            Ok(_) => {
                let mut e = fail("prepare_output_exists", "output", format!("{} already exists; a run never overwrites an earlier one", args.output.display()), 5);
                e.hint = "Choose a new --output directory.".into();
                return Err(e);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&args.output, e)),
        }
        let parent = args.output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return Err(fail("prepare_output_parent_missing", "output", format!("{} does not exist", parent.display()), 2));
        }
    }
    let root = crate::repository::root()
        .map_err(|e| fail("environment_unavailable", "root", format!("{}; set THREEDP_ROOT to the checkout", e.message), 3))?;
    let document = fs::canonicalize(&args.document)
        .map_err(|e| fail("prepare_invalid_request", "document", format!("{}: {e}", args.document.display()), 2))?;

    // Resume: the previous result fixes the original start and the reused steps.
    let previous: Option<Value> = match (&args.resume, &args.from_step) {
        (None, None) => None,
        (Some(dir), Some(step)) => {
            if !STEPS.contains(&step.as_str()) {
                return Err(fail("prepare_invalid_request", "from_step", format!("from-step must name one of {}", STEPS.join(", ")), 2));
            }
            let path = dir.join("result.json");
            let bytes = fs::read(&path).map_err(|e| fail("prepare_invalid_request", "resume", format!("{}: {e}", path.display()), 2))?;
            Some(serde_json::from_slice(&bytes).map_err(|e| fail("prepare_invalid_request", "resume", e.to_string(), 2))?)
        }
        _ => return Err(fail("prepare_invalid_request", "from_step", "--resume and --from-step go together", 2)),
    };

    // Feature names: protect must be declared, protected and resolved; fragile must exist.
    let start_binding = req.expected_parent.clone();
    let (start_asset, start_status) = store::load_document_with_status(&document, Some(&start_binding.revision), &ImportLimits::default())?;
    if ModelBinding::from_status(&start_status)? != start_binding {
        return Err(fail("model_artifact_changed", "expected_parent", "expected_parent does not name an exact revision of this document", 5));
    }
    let head = ModelBinding::from_status(&store::status(&document)?)?;
    if previous.is_none() && head != start_binding {
        let mut e = fail("model_parent_conflict", "expected_parent", format!("The document head is {}, not the expected parent {}", head.revision, start_binding.revision), 5);
        e.hint = "Run model status, review the newer revision and write the request against it.".into();
        return Err(e);
    }
    let (start_resolved, start_decl) = resolved_sets(&document, &start_binding, &start_asset)?;
    let boundary_warnings = naming_boundary_warnings(&document, &req, &start_decl)?;
    let mut validation = Vec::new();
    for name in &req.protect {
        match start_resolved.iter().find(|f| &f.name == name) {
            None => return Err(fail("prepare_feature_missing", "protect", format!("No feature named {name}; name it with model feature first"), 2)),
            Some(f) if !f.protect => return Err(fail("prepare_feature_not_protected", "protect", format!("Feature {name} is not protected; revise it with protect: true"), 2)),
            Some(f) => {
                if let Resolution::Unresolved { reason } = &f.status {
                    validation.push(json!({"feature":name,"blocking":true,"reason":format!("protected feature unresolved: {reason}")}));
                }
            }
        }
    }
    for name in req.fragile.iter().chain(&req.thicken.permit).chain(&req.thicken.targets) {
        if !start_decl.iter().any(|d| &d.name == name) {
            return Err(fail("prepare_feature_missing", "fragile", format!("No feature named {name}"), 2));
        }
    }
    for name in &req.thicken.permit {
        if !start_resolved.iter().any(|f| &f.name == name && f.protect) {
            return Err(fail("prepare_invalid_request", "thicken.permit", format!("Permit names protected features only; {name} is not protected"), 2));
        }
    }
    let plan = expand(&req, &profile, &start_asset, &root)?;
    let plan_value = serde_json::to_value(&plan).map_err(|e| fail("prepare_io", "plan", e.to_string(), 4))?;
    let original: Value = serde_json::from_slice(&request_bytes)
        .map_err(|e| fail("prepare_invalid_request", "request", e.to_string(), 2))?;
    let requires_worker = matches!(req.base, BaseIntent::Attached { .. }) || !req.text.is_empty();
    if args.plan_only {
        let base_review = if matches!(req.base, BaseIntent::Attached { .. }) {
            let (bottom, contact) = contact_area(&start_asset, &profile.base);
            json!({"source_bottom_z_mm":bottom, "source_flat_contact_mm2":contact,
                "effect":"Add a new base. This does not resize or replace an existing plinth.",
                "review":"Inspect the front and underside before adding a base. Omit --base-mm to retain the existing underside."})
        } else { Value::Null };
        return Ok(json!({"result_schema":RESULT_SCHEMA,"base_review":base_review,"status":"planned","ready":false,"plan":plan_value,
            "request_template":original, "requires_worker":requires_worker, "availability":availability(),
            "slice_settings":plan.slice_settings,"validation":validation,"boundary_warnings":boundary_warnings,
            "profile":profile_source,"printing":false}));
    }
    if requires_worker {
        let worker = super::construct_worker::worker_path()?;
        if !crate::machine::is_executable(&worker) {
            let mut e = fail("environment_unavailable", "worker_binary", format!("Missing FModeller worker at {}",worker.display()), 3);
            e.hint = "Use the 3dp launcher to build the companion or set FMODELLER_WORKER_BIN to its executable.".into();
            return Err(e);
        }
        super::construct_worker::scratch_root()?;
    }
    fs::create_dir(&args.output).map_err(|e| io(&args.output, e))?;
    let run_dir = fs::canonicalize(&args.output).map_err(|e| io(&args.output, e))?;
    let saved_request = run_dir.join("request.json");
    fs::write(&saved_request, &request_bytes).map_err(|e| io(&saved_request, e))?;
    let request_artifact = crate::evidence::Artifact {
        path: args.request.clone().unwrap_or(saved_request),
        sha256: crate::evidence::digest_bytes(&request_bytes),
    };
    write_json(&run_dir.join("plan.json"), &plan_value)?;

    let total_s = req.budgets.total_s.unwrap_or(profile.total_max_elapsed_s);
    let mut ctx = Ctx {
        document: document.clone(),
        run: run_dir.clone(),
        root: root.clone(),
        req: &req,
        profile: &profile,
        plan: &plan,
        started,
        total_s,
        rid: req.request_id.clone(),
        head: head.clone(),
        seq: 0,
        mappings: Vec::new(),
        after_scale: None,
        check_clear: false,
        export: None,
        slice: None,
        feedback: None,
        thin: Value::Null,
        permitted: req.thicken.permit.clone(),
        failure_details: None,
        baseline: head.clone(),
    };
    let mut records: Vec<StepRecord> = plan
        .steps
        .iter()
        .map(|s| StepRecord {
            index: s.index,
            name: s.name.clone(),
            status: "not_run".into(),
            budget_s: s.budget_s,
            ..Default::default()
        })
        .collect();
    let mut failure: Option<Value> = validation
        .iter()
        .find(|v| v["blocking"] == true)
        .map(|v| json!({"step":"validate","code":"prepare_protected_unresolved","message":v["reason"],"exit":1}));
    let mut first = 0usize;
    let mut rewind = Value::Null;
    if let (Some(prev), Some(from)) = (&previous, &args.from_step) {
        first = plan.steps.iter().position(|s| &s.name == from).ok_or_else(|| {
            fail("prepare_invalid_request", "from_step", format!("Step {from} is not in this request's plan"), 2)
        })?;
        let prev_plan: Plan = serde_json::from_value(prev["plan"].clone())
            .map_err(|e| fail("prepare_invalid_request", "resume", format!("previous plan: {e}"), 2))?;
        if prev_plan.start != plan.start {
            return Err(fail("prepare_invalid_request", "resume", "The previous run started from a different revision", 2));
        }
        if prev_plan.steps.len() < first {
            return Err(fail("prepare_rerun_earlier_step_changed", "from_step", "The previous plan has fewer steps than the rerun reuses", 2));
        }
        for i in 0..first {
            if prev_plan.steps[i] != plan.steps[i] {
                return Err(fail(
                    "prepare_rerun_earlier_step_changed",
                    "from_step",
                    format!("Step {} changed its expansion; rerun from the earliest changed step", plan.steps[i].name),
                    2,
                ));
            }
        }
        let prev_steps: Vec<StepRecord> = serde_json::from_value(prev["steps"].clone())
            .map_err(|e| fail("prepare_invalid_request", "resume", format!("previous steps: {e}"), 2))?;
        if prev_steps.len() < first || prev_steps.iter().zip(&plan.steps).take(first).any(|(r, s)| r.name != s.name) {
            return Err(fail("prepare_invalid_request", "resume", "Previous step records are missing or out of order", 2));
        }
        for i in 0..first {
            if prev_steps[i].status != "completed" && prev_steps[i].status != "reused" {
                return Err(fail("prepare_invalid_request", "from_step", format!("Previous step {} did not complete", prev_steps[i].name), 2));
            }
        }
        let prev_head: ModelBinding = serde_json::from_value(prev["last_good_revision"].clone())
            .map_err(|e| fail("prepare_invalid_request", "resume", format!("previous head: {e}"), 2))?;
        let target = prev_steps[..first]
            .iter()
            .rev()
            .find_map(|s| s.revision_after.clone())
            .unwrap_or(plan.start.clone());
        // Feature metadata revisions made on top of the previous run's last revision (for
        // example leaving located defects out of a protected feature) are kept when nothing
        // needs to be walked back.
        let mut on_prev: Vec<ModelBinding> = Vec::new();
        if prev_head != head {
            // Otherwise only an interrupted earlier walk-back (ordinary rewind undos) may sit on top.
            let (_, record) = store::read_records(&document, Some(&head.revision), &store::unbounded_limits())?;
            let interrupted_rewind = record
                .edit
                .as_ref()
                .is_some_and(|e| e.request_id.contains("-rewind-") && e.effects["kind"] == "undo");
            if !interrupted_rewind {
                on_prev = metadata_chain(&document, &head, &prev_head)?.ok_or_else(|| {
                    let mut error = fail("model_parent_conflict", "resume", format!("The document head {} has diverged from the previous run's last revision {}", head.revision, prev_head.revision), 5);
                    error.hint = "Review the current revision. Start a new plan on it and reapply any custom settings explicitly. Do not reuse old step results or undo unrelated edits.".into();
                    error.recovery.push(super::mesh::ModelRecovery {
                        argv: vec!["3dp".into(),"model".into(),"status".into(),"--document".into(),document.display().to_string()],
                        effect: "Inspect the current revision before preparing it.".into(),
                    });
                    error
                })?;
            }
        }
        // Feature-only revisions between the reused content and the head stay (no walk-back),
        // unless the previous run published one of them itself (an automatic declaration).
        let published_before: Vec<ModelBinding> = prev_steps.iter().flat_map(|s| s.published.clone()).collect();
        let kept = metadata_chain(&document, &head, &target)?
            .filter(|chain| chain.iter().all(|b| !published_before.contains(b)));
        if kept.is_none() && !on_prev.is_empty() {
            let mut e = fail(
                "prepare_resume_revisions_on_top",
                "from_step",
                format!(
                    "{} feature revision(s) sit on top of the previous run's last revision {}, and resuming from {from} would walk them back. Resume from the step that failed, or revise the features again after a walk-back.",
                    on_prev.len(),
                    prev_head.revision
                ),
                2,
            );
            e.hint = "Resume with --from-step set to the failed step of the previous run (its failure.step).".into();
            return Err(e);
        }
        let kept_on_top: Vec<ModelBinding> = kept.clone().unwrap_or_default();
        // Walk back with ordinary undos until the head holds exactly the content (geometry,
        // features and states) the last reused step produced. Earlier reruns leave undo
        // revisions in the history, so the walk compares content, never revision names.
        let dir = run_dir.join("rewind");
        fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        let mut undone = Vec::new();
        let (manifest, _) = store::read_records(&document, None, &store::unbounded_limits())?;
        let cap = manifest.revisions.len();
        let mut k = 0usize;
        while kept.is_none() && !same_content(&document, &ctx.head, &target)? {
            if k >= cap {
                return Err(fail(
                    "model_artifact_changed",
                    "resume",
                    format!("Undo history never reaches the content of {}", target.revision),
                    5,
                ));
            }
            let path = dir.join(format!("undo-{k:02}.json"));
            write_json(&path, &json!({"schema":"3dp/model-undo-request/1","request_id":format!("{}-rewind-{k:02}",req.request_id),"expected_parent":ctx.head}))?;
            let reply = transaction::undo_from_request(&document, &path)?;
            ctx.head = binding_of(&reply["model"]).ok_or_else(|| fail("prepare_unexpected_reply", "resume", "Undo reply has no model", 4))?;
            undone.push(json!({"undo_revision":ctx.head,"restored":reply["edit"]["effects"]["restored_from"]}));
            k += 1;
        }
        rewind = json!({"from_step":from,"undone":undone,"head":ctx.head,"kept_feature_revisions":kept_on_top});
        for i in 0..first {
            let mut r = prev_steps[i].clone();
            r.status = "reused".into();
            records[i] = r;
        }
        // Facts the reused steps established.
        let reused = |name: &str| prev_steps[..first].iter().find(|s| s.name == name);
        if let Some(s) = reused("scale_place") {
            ctx.mappings = serde_json::from_value(s.summary["mappings"].clone()).unwrap_or_default();
            ctx.after_scale = s.revision_after.clone();
        }
        if let Some(s) = reused("check") {
            ctx.check_clear = s.summary["all_clear"] == true;
        }
        if reused("thicken").is_some() {
            ctx.thin = prev["thickness"].clone();
        }
        if let Some(s) = reused("export") {
            ctx.export = Some(s.summary.clone());
        }
        if let Some(s) = reused("slice") {
            ctx.slice = Some(s.summary.clone());
        }
    }

    ctx.baseline = ctx.head.clone();
    type StepFn = fn(&mut Ctx, &PlanStep, Instant, &mut StepRecord) -> ModelResult<()>;
    let function = |name: &str| -> StepFn {
        match name {
            "scale_place" => step_scale_place,
            "check" => step_check,
            "repair" => step_repair,
            "thicken" => step_thicken,
            "base" => step_base,
            "text" => step_text,
            "export" => step_export,
            "slice" => step_slice,
            _ => step_feedback,
        }
    };
    if failure.is_none() {
        for i in first..plan.steps.len() {
            let step = &plan.steps[i];
            let t0 = Instant::now();
            let mut record = records[i].clone();
            record.revision_before = Some(ctx.head.clone());
            let total_left = (total_s * 1000).saturating_sub(started.elapsed().as_millis() as u64);
            let result = if total_left == 0 {
                Err(fail("prepare_budget_exhausted", "budgets.total_s", "The run's total time budget is exhausted", 1))
            } else {
                function(&step.name)(&mut ctx, step, t0, &mut record)
            };
            let result = result.and_then(|()| {
                if t0.elapsed().as_secs_f64() > step.budget_s as f64 {
                    Err(fail(
                        "prepare_step_budget_exhausted",
                        "budgets.steps",
                        format!("Step {} took {:.1} s, over its {} s budget", step.name, t0.elapsed().as_secs_f64(), step.budget_s),
                        1,
                    ))
                } else {
                    Ok(())
                }
            });
            // The head may have advanced inside a failed step (e.g. an inflate before a refusal).
            if let Ok(status) = store::status(&document)
                && let Ok(b) = ModelBinding::from_status(&status)
            {
                ctx.head = b;
            }
            record.elapsed_s = r6(t0.elapsed().as_secs_f64());
            record.revision_after = Some(ctx.head.clone());
            match result {
                Ok(()) => {
                    record.status = "completed".into();
                    records[i] = record;
                }
                Err(e) => {
                    record.status = "failed".into();
                    record.failure = Some(err_json(&e));
                    failure = Some(json!({"step":step.name,"index":step.index,"code":e.code,"message":e.message,"exit":e.exit_code,"field":e.field,"hint":e.hint}));
                    records[i] = record;
                    break;
                }
            }
        }
    }

    // A failed run says what the head holds and how to continue: real argv plus request templates.
    let mut head_statement = json!({"revision":ctx.head,"holds":"the candidate of this run"});
    if let Some(f) = failure.as_mut() {
        let (statement, recovery, next) = failure_guidance(&ctx, &records, f, &original, args.profile.as_deref())?;
        f["details"] = ctx.failure_details.clone().unwrap_or(Value::Null);
        f["recovery"] = json!(recovery);
        f["next"] = next;
        head_statement = statement;
    }

    // Final verification, residuals and readiness.
    let completed = failure.is_none() && records.iter().all(|r| r.status == "completed" || r.status == "reused");
    let final_binding = ctx.head.clone();
    let mut residuals: Vec<Value> = Vec::new();
    let mut preservation = Value::Null;
    let mut measurements = Value::Null;
    let mut views = json!({"status":"skipped","reason":"the recipe did not complete"});
    let verified = store::load_document_with_status(&document, Some(&final_binding.revision), &ImportLimits::default());
    if let Ok((final_asset, _)) = verified {
        match verify_features(&ctx, &start_asset, &final_asset, &final_binding) {
            Ok(list) => {
                for p in &list {
                    if p.gap && !p.unchanged_up_to_mapping {
                        residuals.push(json!({"kind":"declared_gap_changed","feature":p.feature,"blocking":true,
                            "detail":format!("{} of {} faces changed or removed, {} new", p.missing_or_changed, p.start_faces, p.extra)}));
                    } else if p.protect && !p.permitted && p.final_faces.is_none() {
                        residuals.push(json!({"kind":"protected_unresolved","feature":p.feature,"blocking":true}));
                    } else if p.protect && !p.permitted && !p.unchanged_up_to_mapping {
                        residuals.push(json!({"kind":"protected_changed","feature":p.feature,"blocking":true,
                            "detail":format!("{} of {} faces differ from the declared mapping", p.missing_or_changed, p.start_faces)}));
                    }
                    if let Some(m) = &p.membership_revised {
                        residuals.push(json!({"kind":"protected_membership_revised","feature":p.feature,"blocking":false,
                            "detail":format!("revised during this run: {} of {} start faces released from protection, {} added; tell the user", m["released_faces"], m["start_faces"], m["added_faces"]),
                            "revision":m}));
                    }
                }
                preservation = json!(list);
            }
            Err(e) => {
                residuals.push(json!({"kind":"preservation_unverified","blocking":true,"error":err_json(&e)}));
            }
        }
        let bounds = world_bounds(&final_asset);
        let (z0, contact) = contact_area(&final_asset, &profile.base);
        measurements = json!({"start_bounds_mm":plan.start_bounds_mm,"start_height_mm":r6(plan.start_bounds_mm[1][2]-plan.start_bounds_mm[0][2]),
            "final_bounds_mm":bounds,"final_dimensions_mm":bounds.map(|b| [r6(b[1][0]-b[0][0]),r6(b[1][1]-b[0][1]),r6(b[1][2]-b[0][2])]),
            "expected_height_mm":r6(plan.expected_height_mm),"final_faces":face_count(&final_asset),
            "bed_contact":{"z_mm":z0,"flat_downward_area_mm2":contact},
            "faces":whole_model_change(&ctx, &start_asset, &final_asset),
            "max_inflate_travel_mm":step_record(&records,"thicken").and_then(|r| max_number_under(&r.summary,"max_travel_mm")),
            "max_repair_deviation_mm":step_record(&records,"repair").and_then(|r| max_number_under(&r.summary,"max_deviation_mm"))});
        if completed {
            let mut closeups = Vec::new();
            if let Ok((resolved, _)) = resolved_sets(&document, &final_binding, &final_asset) {
                for f in &resolved {
                    if (req.fragile.contains(&f.name) || req.protect.contains(&f.name))
                        && let Resolution::Resolved { set, .. } = &f.status
                    {
                        let mut lo = [f64::INFINITY; 3];
                        let mut hi = [f64::NEG_INFINITY; 3];
                        let mut normal = [0.0f64; 3];
                        for &x in set.faces() {
                            let t = world_face(&final_asset, x);
                            let a = [t[1][0] - t[0][0], t[1][1] - t[0][1], t[1][2] - t[0][2]];
                            let b = [t[2][0] - t[0][0], t[2][1] - t[0][1], t[2][2] - t[0][2]];
                            normal[0] += a[1] * b[2] - a[2] * b[1];
                            normal[1] += a[2] * b[0] - a[0] * b[2];
                            normal[2] += a[0] * b[1] - a[1] * b[0];
                            for p in t {
                                for k in 0..3 {
                                    lo[k] = lo[k].min(p[k]);
                                    hi[k] = hi[k].max(p[k]);
                                }
                            }
                        }
                        // Look at the feature against its area-weighted outward normal; a
                        // closed or balanced feature (thin ear) falls back to the profile view.
                        let len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
                        let area: f64 = set.faces().iter().map(|&x| triangle_area(world_face(&final_asset, x))).sum();
                        let direction = if len > 0.5 * area {
                            normal.map(|c| -c / len)
                        } else {
                            ctx.profile.views.closeup_direction
                        };
                        if lo[0].is_finite() {
                            closeups.push((f.name.clone(), [lo, hi], direction));
                        }
                    }
                }
            }
            if let Some(before) = ctx.after_scale.clone() {
                views = render_views(&ctx, &before, &final_binding, &closeups);
            }
        }
    } else if let Err(e) = verified {
        residuals.push(json!({"kind":"preservation_unverified","blocking":true,"error":err_json(&e)}));
    }
    if let Some(protected_thin) = ctx.thin["protected_thin"].as_array() {
        for p in protected_thin {
            let name = p["feature"].as_str().unwrap_or_default();
            let accepted = req.accept.protected_thin.iter().any(|a| a == name);
            residuals.push(json!({"kind":"protected_thin_region","feature":name,"blocking":!accepted,"accepted":accepted,"stats":p["stats"]}));
        }
    }
    // Crease/sheet/contact artefacts on protected features: reported with their reason, never
    // blocking (they are not walls); a protected thin region beside them is listed above.
    if let Some(features) = ctx.thin["features_before"].as_object() {
        for (name, stats) in features {
            if req.protect.contains(name) && stats["artefact_faces"].as_u64().unwrap_or(0) > 0 {
                residuals.push(json!({"kind":"protected_thin_artefacts","feature":name,"blocking":false,
                    "reason":"crease, coincident-sheet or self-contact hits below the artefact floor; excluded from thin statistics",
                    "artefact_faces":stats["artefact_faces"],"artefact_area_mm2":stats["artefact_area_mm2"],
                    "witnesses":stats["artefact_witnesses"],"min_mm":stats["artefact_min_mm"],"at_mm":stats["artefact_min_at_mm"]}));
            }
        }
    }
    if let Some(targets) = records.iter().find(|r| r.name == "thicken")
        .and_then(|step| step.summary["targets"].as_array())
    {
        for item in targets.iter().filter(|item| item["outcome"] == "unmeasured") {
            residuals.push(json!({"kind":"edit_thickness_unmeasured","blocking":true,
                "feature":item["feature"],"details":item["details"],
                "recovery":"No inflation applied. Inspect this region and the reported falloff. Re-select a wider region on the current revision and verify the core before thickening. Do not treat this diagnostic slice as ready."}));
        }
    }
    if let Some(candidates) = records.iter().find(|r| r.name == "thicken")
        .and_then(|step| step.summary["candidates"].as_array())
    {
        for item in candidates.iter().filter(|item| item["review_required"] == true) {
            residuals.push(json!({"kind":"uncertain_thin_candidate","blocking":false,
                "selection":item["selection"],"bounds_mm":item["bounds_mm"],
                "faces":item["faces"],"confidence":item["confidence"],
                "reason":"Excluded from automatic thickening. Inspect the selection and wall measurement before editing."}));
        }
    }
    let mut feedback_summary = Value::Null;
    if let Some(fb) = &ctx.feedback {
        feedback_summary = fb["feature_summary"].clone();
        if let Some(rows) = fb["feature_summary"].as_array() {
            for row in rows {
                let contacts = row["fragile_support_contacts"].as_u64().unwrap_or(0);
                if row["fragile"] == true && contacts > 0 {
                    let name = row["name"].as_str().unwrap_or_default();
                    let accepted = req.accept.fragile_support_contacts.iter().any(|a| a == name);
                    residuals.push(json!({"kind":"fragile_support_contacts","feature":name,"count":contacts,
                        "max_area_mm2":row["worst"]["support_contact_max_area_mm2"],"blocking":!accepted,"accepted":accepted}));
                }
            }
        }
    }
    if let Some(audit) = failure.as_ref().filter(|f| f["code"] == "model_island_foundations").map(|f| &f["details"]) {
        for f in audit["findings"].as_array().into_iter().flatten() {
            let kind = if f["kind"] == "unsupported_model" { "floating_island" } else { "support_foundation" };
            residuals.push(json!({"kind":kind,"layer":f["layer"],"z_mm":f["z_mm"],"plate_bbox_xy_mm":f["xy_bounds_mm"],
                "source":"support-coverage","blocking":true,"accepted":false}));
        }
    }
    residuals.extend(floating_island_residuals(&records));
    let blocking: Vec<&Value> = residuals.iter().filter(|r| r["blocking"] == true).collect();
    let ready = completed && blocking.is_empty();
    let last_good = ctx.head.clone();
    let mut reasons = Vec::new();
    if let Some(f) = &failure {
        reasons.push(format!("step {} failed: {} ({})", f["step"].as_str().unwrap_or("?"), f["message"].as_str().unwrap_or(""), f["code"].as_str().unwrap_or("")));
    }
    for r in &blocking {
        reasons.push(format!("{} on {}", r["kind"].as_str().unwrap_or("residual"), r["feature"].as_str().unwrap_or("model")));
    }
    let result = json!({
        "result_schema":RESULT_SCHEMA,"request_id":req.request_id,"intent":req.intent,"request":request_artifact,
        "status": if failure.is_some() { "failed" } else { "completed" },
        "ready":ready,"not_ready_reasons":reasons,"failure":failure,
        "document":document,"run_directory":run_dir,"profile":profile_source,
        "start":plan.start,"candidate":if completed { json!(final_binding) } else { Value::Null },
        "last_good_revision":last_good,"head":head_statement,"slice_settings":plan.slice_settings,
        "plan":plan_value,"rewind":rewind,"steps":records,
        "export":ctx.export,"slice":ctx.slice,
        "feedback":{"report":ctx.feedback.as_ref().map(|f| &f["feedback"]),
            "summary_per_feature":feedback_summary,"counts":ctx.feedback.as_ref().map(|f| f["counts"].clone()),
            "placement":ctx.feedback.as_ref().map(|f| f["placement"].clone())},
        "thickness":ctx.thin,"protected_preservation":preservation,"residuals":residuals,
        "measurements":measurements,"views":views,"boundary_warnings":boundary_warnings,
        "resource":{"elapsed_s":r6(started.elapsed().as_secs_f64()),"peak_rss_bytes":peak_rss_bytes(),"total_budget_s":total_s},
        "printing":false,
        "not_claimed":"A prepared and sliced candidate is not physical printability or acceptance; nothing was uploaded or printed."
    });
    write_json(&run_dir.join("result.json"), &result)?;
    Ok(result)
}

/// Protected and fragile features (declared so, or named in protect/fragile) whose boundary is
/// a box, plane or distance cut rather than a natural boundary: the part beyond the cut is
/// neither protected nor screened. Warnings only; the recipe still runs.
fn naming_boundary_warnings(
    document: &Path,
    req: &PrepareRequest,
    declarations: &[feature::FeatureDeclaration],
) -> ModelResult<Vec<Value>> {
    let mut out = Vec::new();
    for d in declarations {
        let named = req.protect.contains(&d.name) || req.fragile.contains(&d.name);
        if !(named || d.protect || d.kind.as_deref() == Some("fragile")) {
            continue;
        }
        out.extend(super::select_store::feature_boundary_warnings(
            document,
            &d.name,
            &d.selections,
            &super::select_store::SelectionStoreLimits::default(),
        )?);
    }
    Ok(out)
}

/// A fresh request ID for the next run: `-nK` incremented, or `-n2` appended.
fn next_request_id(rid: &str) -> String {
    if let Some((stem, n)) = rid.rsplit_once("-n")
        && let Ok(k) = n.parse::<u32>()
    {
        return format!("{stem}-n{}", k + 1);
    }
    format!("{rid}-n2")
}

/// A new output directory beside the run: `RUN-rK` with the first K that does not exist.
fn next_output(run: &Path) -> PathBuf {
    let name = run.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "prepare".into());
    let stem = match name.rsplit_once("-r") {
        Some((stem, n)) if n.parse::<u32>().is_ok() => stem.to_string(),
        _ => name,
    };
    let parent = run.parent().unwrap_or(Path::new("."));
    (2..10_000).map(|k| parent.join(format!("{stem}-r{k}"))).find(|p| !p.exists()).unwrap_or_else(|| parent.join(format!("{stem}-next")))
}

/// What the head holds after a failed step, and the recovery: real argv (recovery[0] resumes
/// the run from the failed step) and request templates under RUN/next/.
/// The plan's step by name; positions shift when the optional `text` step is present.
fn step_record<'a>(records: &'a [StepRecord], name: &str) -> Option<&'a StepRecord> {
    records.iter().find(|r| r.name == name)
}

/// Floating islands are model deposited on nothing (L-82): blocking, never acceptable here.
fn floating_island_residuals(records: &[StepRecord]) -> Vec<Value> {
    let mut residuals = Vec::new();
    let Some(step) = step_record(records, "feedback") else { return residuals };
    if step.status != "completed" && step.status != "reused" {
        return residuals;
    }
    let summary = &step.summary;
    let unverified = || json!({"kind":"feedback_unverified","blocking":true,"report":summary["feedback"],
        "detail":"Cannot verify the feedback report or account for every floating island. Run feedback again."});
    let Some(bytes) = summary["feedback"].as_str().and_then(|path| fs::read(path).ok()) else {
        return vec![unverified()];
    };
    let Ok(full) = serde_json::from_slice::<Value>(&bytes) else { return vec![unverified()] };
    let Some(findings) = full["findings"].as_array() else { return vec![unverified()] };
    if summary["feedback_sha256"] != crate::evidence::digest_bytes(&bytes) {
        return vec![unverified()];
    }
    for f in findings {
        if f["kind"] == "floating_island" {
            let names: Vec<Value> = f["features"]
                .as_array()
                .map(|a| a.iter().map(|x| x["name"].clone()).collect())
                .unwrap_or_default();
            residuals.push(json!({"kind":"floating_island","feature":names.first().cloned().unwrap_or(json!("(no named feature)")),
                "features":names,"layer":f["layer"],"z_mm":f["z_mm"],"model_point_mm":f["model"]["point_mm"],
                "plate_bbox_xy_mm":f["plate"]["bbox_xy_mm"],"blocking":true,"accepted":false}));
        }
    }
    let accounted = Some(residuals.len() as u64);
    if full["counts"]["floating_island"]["found"].as_u64() != accounted
        || summary["counts"]["floating_island"]["found"].as_u64() != accounted
    {
        residuals.push(unverified());
    }
    residuals
}

fn failure_guidance(ctx: &Ctx, records: &[StepRecord], failure: &Value, original: &Value, profile: Option<&Path>) -> ModelResult<(Value, Vec<Value>, Value)> {
    let bin = ctx.root.join(if cfg!(windows) { "3dp.cmd" } else { "3dp" }).display().to_string();
    let doc = ctx.document.display().to_string();
    let run = ctx.run.display().to_string();
    let step = failure["step"].as_str().unwrap_or("validate").to_string();
    let code = failure["code"].as_str().unwrap_or_default().to_string();
    // What the head holds: the steps whose revisions it carries.
    let applied: Vec<&StepRecord> = records.iter().filter(|r| (r.status == "completed" || r.status == "reused") && !r.published.is_empty()).collect();
    let failed_published: Vec<ModelBinding> = records.iter().filter(|r| r.status == "failed").flat_map(|r| r.published.clone()).collect();
    let is_start = same_content(&ctx.document, &ctx.head, &ctx.plan.start)?;
    let holds = if is_start {
        format!("the start revision's content ({}): nothing of this run is applied", ctx.plan.start.revision)
    } else {
        let names: Vec<String> = applied.iter().map(|r| r.name.clone()).collect();
        let mut text = format!(
            "the output of step{} {} (not the start revision {}){}",
            if names.len() == 1 { "" } else { "s" },
            names.join(", "),
            ctx.plan.start.revision,
            if names.iter().any(|n| n == "scale_place") {
                format!(": the model is scaled x{} and placed on the bed, and later requests are in this frame", r6(ctx.plan.uniform_scale))
            } else {
                String::new()
            }
        );
        if !failed_published.is_empty() {
            text.push_str(&format!("; the failed step {step} also published {} revision(s)", failed_published.len()));
        }
        text
    };
    let statement = json!({"revision":ctx.head,"start":ctx.plan.start,"is_start":is_start,"holds":holds,
        "steps_applied":applied.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),"published_by_failed_step":failed_published,
        "left_here_because":"--resume RUN --from-step STEP continues from exactly this head (recovery[0]); feature-only revisions made on it are kept. Nothing after the failed step is applied and nothing is labelled ready."});
    let next_dir = ctx.run.join("next");
    fs::create_dir_all(&next_dir).map_err(|e| io(&next_dir, e))?;
    let mut next_request = original.clone();
    let next_id = next_request_id(&ctx.rid);
    next_request["request_id"] = json!(next_id);
    let output = next_output(&ctx.run).display().to_string();
    let request_path = next_dir.join("prepare.json");
    let from = if STEPS.contains(&step.as_str()) { step.clone() } else { "scale_place".into() };
    let mut steps_before: Vec<Value> = Vec::new();
    let mut templates = serde_json::Map::new();
    let mut resume_effect = format!(
        "Resume this run from step {from} with the request copy {} (fresh request_id {next_id}); steps before {from} are reused unchanged.",
        request_path.display()
    );
    let details = ctx.failure_details.clone().unwrap_or(Value::Null);
    if code == "repair_defect_on_protected" {
        // One difference query per protected feature: its membership minus a box around each
        // located defect, then a feature revision to that membership.
        let margin = ctx.profile.guidance_values().release_margin_mm;
        let mut by_feature: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for d in details["located"].as_array().into_iter().flatten().filter(|d| d["what"] == "protected") {
            by_feature.entry(d["feature"].as_str().unwrap_or_default().to_string()).or_default().push(d.clone());
        }
        let mut selects = Vec::new();
        let mut revises = Vec::new();
        for (i, (name, defects)) in by_feature.iter().enumerate() {
            let boxes: Vec<Value> = defects
                .iter()
                .filter_map(|d| {
                    let b: [[f64; 3]; 2] = serde_json::from_value(d["bbox_mm"].clone()).ok()?;
                    Some(json!({"kind":"bounds","frame":"world","lo_mm":b[0].map(|v| r6(v - margin)),"hi_mm":b[1].map(|v| r6(v + margin)),"rule":"any_corner"}))
                })
                .collect();
            let slug: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
            let select_path = next_dir.join(format!("select-{}-{slug}.json", i + 1));
            write_json(&select_path, &json!({"schema":"3dp/model-selection-request/1","model":ctx.head,
                "bindings":{"keep":{"kind":"feature","feature":name}},
                "query":{"kind":"difference","base":{"kind":"bound","name":"keep"},"minus":{"kind":"union","of":boxes}}}))?;
            let placeholder = format!("SELECTION_ID_FROM_select-{}-{slug}", i + 1);
            let revise_path = next_dir.join(format!("revise-{}-{slug}.json", i + 1));
            write_json(&revise_path, &json!({"schema":"3dp/model-feature-revise-request/1",
                "expected_parent": if i == 0 { json!(ctx.head) } else { json!("MODEL_FROM_THE_PREVIOUS_REVISE_REPLY") },
                "revise":{"feature":name,"selections":[placeholder],
                    "reason":format!("Release {} defect neighbourhood(s) for local repair with a {margin} mm margin. See failure.details.located for locations. The user agreed: QUOTE THE USER", defects.len())}}))?;
            selects.push(json!({"argv":[bin,"model","select","--document",doc,"--request",select_path],
                "effect":format!("Store {name} minus a box around each of its {} located defect(s) (difference query over a feature binding) on the head {}. The reply's selection.id replaces {placeholder} in {}.", defects.len(), ctx.head.revision, revise_path.display())}));
            revises.push(json!({"argv":[bin,"model","feature","--document",doc,"--request",revise_path],
                "effect":format!("Revise {name} to that membership (a metadata revision; lineage keeps the old membership). This gives up exact protection of those neighbourhoods: tell the user and quote their agreement in reason.{}",
                    if i == 0 { String::new() } else { " Set expected_parent to the model of the previous revise reply.".into() })}));
            templates.insert(format!("select_{name}"), json!(select_path));
            templates.insert(format!("revise_{name}"), json!(revise_path));
        }
        steps_before.extend(selects);
        steps_before.extend(revises);
        resume_effect = format!(
            "After recovery[1..{}] (select, then revise each protected feature with located defects), resume from step repair with {} (fresh request_id {next_id}). The head keeps the feature revisions; the run is verified against the revised membership and reports protected_membership_revised.",
            steps_before.len(),
            request_path.display()
        );
    } else if code == "model_island_foundations" {
        resume_effect = format!("Inspect the affected layers in failure.details.findings and the support coverage report. Review the orientation and support settings. Change slice.process in {} before retrying with different supports. A geometry change needs a new preparation run.", request_path.display());
    } else if code == "edit_thickness_unmeasured" {
        resume_effect = format!("Review feature {}. The selection has no measurable core at the current falloff. Select a wider region or review thicken.falloff_mm before retrying. {}", details["feature"], resume_effect);
    } else if code == "blender_adapter_patch_deviation" && details["suggested_max_deviation_mm"].is_number() {
        let suggested = details["suggested_max_deviation_mm"].clone();
        let close: Vec<String> = details["windows_over_tolerance"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["raise_reasonable"] != true)
            .map(|w| format!("window {}: {}", w["window"], w["reason"].as_str().unwrap_or_default()))
            .collect();
        // Do not turn a measurement into consent to edit a larger neighbourhood.
        resume_effect = format!(
            "The measured patch needs {} mm (suggested limit {suggested} mm). The recovery request keeps the original tolerance. Review the affected geometry before changing repair.parameters.max_deviation_mm in {}. {}",
            details["required_max_deviation_mm"], request_path.display(), close.join(", ")
        );
    } else {
        resume_effect.push_str(&format!(
            " First change the parameter named by error.field ({}) in that copy; failure.details and the step's reply say what was measured.",
            failure["field"].as_str().unwrap_or("?")
        ));
    }
    write_json(&request_path, &next_request)?;
    templates.insert("prepare".into(), json!(request_path));
    let mut recovery = vec![json!({"argv":[bin,"model","prepare","--document",doc,"--request",request_path,"--output",output,"--resume",run,"--from-step",from],
        "effect":resume_effect})];
    if let Some(path) = profile {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        recovery[0]["argv"].as_array_mut().unwrap().extend([json!("--profile"), json!(path)]);
    }
    recovery.extend(steps_before);
    Ok((statement, recovery, Value::Object(templates)))
}

fn peak_rss_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_islands_are_found_by_step_name_with_and_without_a_text_step() {
        let dir = std::env::temp_dir().join(format!("fmodeller-prepare-island-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let feedback = dir.join("feedback.json");
        let finding = json!({"counts":{"floating_island":{"found":1}},"findings":[{"kind":"floating_island","layer":5,"z_mm":1.0,
            "features":[{"name":"tail"}],"model":{"point_mm":[0.0,0.0,1.0]},"plate":{"bbox_xy_mm":[[0.0,0.0],[1.0,1.0]]}}]});
        let bytes = serde_json::to_vec(&finding).unwrap();
        fs::write(&feedback, &bytes).unwrap();
        let records = |names: &[&str]| -> Vec<StepRecord> {
            names.iter().enumerate().map(|(index, name)| StepRecord {
                index,
                name: name.to_string(),
                status: "completed".into(),
                summary: if *name == "feedback" { json!({"feedback":feedback,"feedback_sha256":crate::evidence::digest_bytes(&bytes),"counts":finding["counts"]}) } else { json!({}) },
                ..Default::default()
            }).collect()
        };
        let eight = records(&["scale_place", "check", "repair", "thicken", "base", "export", "slice", "feedback"]);
        let nine = records(&["scale_place", "check", "repair", "thicken", "base", "text", "export", "slice", "feedback"]);
        for plan in [&eight, &nine] {
            let found = floating_island_residuals(plan);
            assert_eq!(found.len(), 1, "{} steps", plan.len());
            assert_eq!(found[0]["blocking"], true);
            assert_eq!(found[0]["feature"], "tail");
        }
        // With a text step, position 7 is the slice step: a positional lookup misses the island.
        assert_eq!(nine[7].name, "slice");
        assert!(nine[7].summary["feedback"].is_null());
        assert!(floating_island_residuals(&records(&["scale_place", "check"])).is_empty());
        let mut mismatch = eight.clone();
        mismatch.last_mut().unwrap().summary["counts"]["floating_island"]["found"] = json!(2);
        assert!(floating_island_residuals(&mismatch).iter().any(|r| r["kind"] == "feedback_unverified" && r["blocking"] == true));
        fs::write(&feedback, b"{}").unwrap();
        assert_eq!(floating_island_residuals(&eight)[0]["kind"], "feedback_unverified");
        fs::remove_file(&feedback).unwrap();
        assert_eq!(floating_island_residuals(&eight)[0]["blocking"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_profile_parses_and_names_every_step_budget() {
        let p = PrepareProfile::default_profile();
        for s in STEPS {
            assert!(p.step_budget_s[s] > 0);
        }
        assert!(PrepareProfile::parse(&DEFAULT_PROFILE.replace("feedback = 900", "")).is_err());
    }

    #[test]
    fn ellipse_outline_attains_exact_extremes() {
        let uv = ellipse_uv(128);
        assert_eq!(uv.len(), 128);
        for target in [[1.0, 0.5], [0.5, 1.0], [0.0, 0.5], [0.5, 0.0]] {
            assert!(uv.contains(&target));
        }
        assert!(uv.iter().all(|p| (0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1])));
    }

    #[test]
    fn base_numbers_place_the_cut_and_base_where_declared() {
        let p = PrepareProfile::default_profile();
        let mut r: PrepareRequest = serde_json::from_value(json!({"schema":REQUEST_SCHEMA,"request_id":"x",
            "expected_parent":{"document_id":"d","revision":"r0001","revision_sha256":"0".repeat(64)},
            "target_height_mm":50.0,"min_wall":{"mm":0.9},"base":{"kind":"flatten","cut_depth_mm":0.3},
            "slice":{"process":"p.json","filaments":"f.json"}})).unwrap();
        assert_eq!(base_numbers(&r, &p).unwrap(), (-0.3, -0.3, 0.0));
        r.base = BaseIntent::Attached { height_mm: 2.0, cut_depth_mm: 0.5, shape: None, margin_mm: None, width_mm: None,
            depth_mm: None, overlap_mm: Some(0.4), blend_radius_mm: None, blend_band_mm: None, magnet_recess: None };
        let (plane, delta, cut) = base_numbers(&r, &p).unwrap();
        assert!((plane - 1.1).abs() < 1e-12 && (delta - 1.1).abs() < 1e-12 && (cut - 1.6).abs() < 1e-12);
        r.base = BaseIntent::Attached { height_mm: 0.3, cut_depth_mm: 0.0, shape: None, margin_mm: None, width_mm: None,
            depth_mm: None, overlap_mm: Some(0.4), blend_radius_mm: None, blend_band_mm: None, magnet_recess: None };
        assert!(base_numbers(&r, &p).is_err());
    }

    #[test]
    fn labels_are_slice_safe() {
        assert_eq!(label_from("Example M1:3:e0002"), "example-m1-3-e0002");
        assert_eq!(label_from("::"), "prepare");
    }

    #[test]
    fn next_request_ids_and_outputs_never_reuse_a_run() {
        assert_eq!(next_request_id("example-fm20-1"), "example-fm20-1-n2");
        assert_eq!(next_request_id("example-fm20-1-n2"), "example-fm20-1-n3");
        let dir = std::env::temp_dir().join(format!("x2-next-{}", std::process::id()));
        fs::create_dir_all(dir.join("prep-r2")).unwrap();
        // prep-r2 exists, so the next output after prep is prep-r3, and after prep-r2 too.
        assert_eq!(next_output(&dir.join("prep")), dir.join("prep-r3"));
        assert_eq!(next_output(&dir.join("prep-r2")), dir.join("prep-r3"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn omitted_slice_settings_take_the_figurine_default_with_its_reason() {
        let profile = PrepareProfile::default_profile();
        let mut req: PrepareRequest = serde_json::from_value(json!({"schema":REQUEST_SCHEMA,"request_id":"x",
            "expected_parent":{"document_id":"d","revision":"r0001","revision_sha256":"0".repeat(64)},
            "target_height_mm":50.0,"min_wall":{"mm":0.8},"base":{"kind":"none"}})).unwrap();
        let s = slice_settings(&req, &profile);
        assert_eq!(s["process"], "process-0.16-figurine.json");
        assert_eq!(s["is_figurine_default"], true);
        req.slice.process = Some("process-0.16-optimal.json".into());
        let s = slice_settings(&req, &profile);
        assert_eq!(s["is_figurine_default"], false);
        assert_eq!(s["process_origin"], "request");
        assert!(s["reason"].as_str().unwrap().contains("supports OFF"));
    }
}
