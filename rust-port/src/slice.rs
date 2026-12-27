//! Offline QIDI slicing for artwork candidates, with Rust-owned path and foundation gates.

use crate::cost;
use crate::engine::{self, EngineFailure};
use crate::evidence::{Artifact, artifact, verify, write_json};
use crate::foundation;
use crate::jobs::{self, JobFailure};
use crate::machine::{MachineContext, MachineFailure};
use crate::qidi_kernel;
use crate::repository;
use crate::spatial;
use crate::status::{self, StatusFailure};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct SliceOptions {
    pub filament: String,
    pub use_colours: bool,
    pub recipe: Option<PathBuf>,
    pub expectations: Option<PathBuf>,
    pub toolpath_budget: String,
}

#[derive(Debug)]
pub struct SliceFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub hint: Option<String>,
}

impl SliceFailure {
    fn new(code: impl Into<String>, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            hint: None,
        }
    }
    fn hinted(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}
impl From<JobFailure> for SliceFailure {
    fn from(error: JobFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}
impl From<StatusFailure> for SliceFailure {
    fn from(error: StatusFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}
impl From<EngineFailure> for SliceFailure {
    fn from(error: EngineFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}
impl From<MachineFailure> for SliceFailure {
    fn from(error: MachineFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}

fn read_json(path: &Path) -> Result<Value, SliceFailure> {
    let bytes = fs::read(path).map_err(|error| {
        SliceFailure::new("missing_file", format!("{}: {error}", path.display()), 2)
    })?;
    serde_json::from_slice(&bytes)
        .map_err(|error| SliceFailure::new("invalid_json", error.to_string(), 2))
}
fn artifact_value(path: &Path) -> Result<Value, SliceFailure> {
    let item = artifact(path).map_err(|error| {
        SliceFailure::new(
            "missing_artifact",
            format!("{}: {error}", path.display()),
            2,
        )
    })?;
    serde_json::to_value(item)
        .map_err(|error| SliceFailure::new("invalid_artifact", error.to_string(), 2))
}
fn bound(value: &Value) -> Result<PathBuf, SliceFailure> {
    let item: Artifact = serde_json::from_value(value.clone())
        .map_err(|error| SliceFailure::new("invalid_artifact", error.to_string(), 2))?;
    verify(&item).map_err(|error| {
        SliceFailure::new(
            "artifact_changed",
            format!("{}: {error}", item.path.display()),
            5,
        )
    })
}
fn save(path: &Path, value: &Value) -> Result<(), SliceFailure> {
    write_json(path, value)
        .map_err(|error| SliceFailure::new("os_error", format!("{}: {error}", path.display()), 2))
}
fn string(value: &Value, name: &str) -> Result<String, SliceFailure> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| SliceFailure::new("invalid_slice", format!("Missing {name}"), 2))
}
fn require_result(record: &Value) -> Result<(), SliceFailure> {
    engine::require_engine(record, &[0]).map_err(Into::into)
}

pub fn run(
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
    directory: &Path,
    options: &SliceOptions,
) -> Result<Value, SliceFailure> {
    if candidate["checks_passed"] != true {
        return Err(SliceFailure::new("geometry_failed","This candidate failed geometry checks; slicing was not started.",1)
            .hinted("Use 3dp review JOB to see thin spots, repair it, or select an earlier checked candidate."));
    }
    if !matches!(
        options.filament.as_str(),
        "white" | "pink" | "purple" | "black" | "glow"
    ) {
        return Err(SliceFailure::new(
            "filament_profiles",
            "Unknown filament profile.",
            2,
        ));
    }
    if !matches!(options.toolpath_budget.as_str(), "standard" | "large") {
        return Err(SliceFailure::new(
            "toolpath_budget",
            "Unknown toolpath budget.",
            2,
        ));
    }
    if let Some(reason) = status::checks_stale(candidate, &spec["height_mm"])? {
        return Err(SliceFailure::new("stale_checks", reason, 5)
            .hinted("Run 3dp inspect JOB before slicing."));
    }
    let mesh = bound(&candidate["mesh"])?;
    for key in ["inspection", "export_check"] {
        let report = read_json(&bound(&candidate[key])?)?;
        if report["ok"] != true || report["source_sha256"] != candidate["mesh"]["sha256"] {
            return Err(SliceFailure::new(
                "stale_checks",
                "Checks do not belong to this candidate.",
                5,
            ));
        }
    }
    let mut names = vec![json!(options.filament)];
    if options.use_colours {
        let regions = regions.ok_or_else(|| {
            SliceFailure::new(
                "missing_colours",
                "Run 3dp colours JOB before using colour regions.",
                2,
            )
        })?;
        if let Some(reason) = status::colours_stale(candidate, regions)? {
            return Err(SliceFailure::new("stale_colours", reason, 5));
        }
        names = status::filament_names(regions)?;
        if names.len() > 4
            || names.iter().any(|name| {
                !matches!(
                    name.as_str(),
                    Some("white" | "pink" | "purple" | "black" | "glow")
                )
            })
        {
            return Err(SliceFailure::new(
                "filament_profiles",
                "Q2 export currently supports up to four slots named white/pink/purple/black/glow.",
                2,
            )
            .hinted(
                "Keep the design palette; use --filament white for the first single-colour print.",
            ));
        }
        let report = read_json(&bound(&regions["report"])?)?;
        if report["geometry_sha256"] != candidate["mesh"]["sha256"] {
            return Err(SliceFailure::new(
                "stale_colours",
                "Region report does not match this geometry.",
                5,
            ));
        }
    }
    let mode = if options.use_colours {
        "mapped"
    } else {
        "single"
    };
    let recipe = options.recipe.as_deref().map(artifact_value).transpose()?;
    let expectations = options
        .expectations
        .as_deref()
        .map(artifact_value)
        .transpose()?;
    let expectation_spec = if let Some(binding) = &expectations {
        let value = read_json(&bound(binding)?)?;
        spatial::validate_expectations(&value)
            .map_err(|error| SliceFailure::new("invalid_expectations", error, 2))?;
        Some(value)
    } else {
        None
    };
    let declaration = json!({"mode":mode,"filaments":names,"recipe":recipe,"expectations":expectations,
        "toolpath_budget":options.toolpath_budget,"runtime":"rust"});
    let inputs = status::slice_inputs(candidate, regions, &declaration)?;
    let dependencies = jobs::bind(&inputs)?;
    let root = repository::root()
        .map_err(|error| SliceFailure::new(error.code, error.message, error.exit_code))?;
    let mut source = mesh;
    if options.use_colours {
        let regions = regions.unwrap();
        source = directory.join("coloured.3mf");
        let blender = MachineContext::from_process(&root)
            .resolve("engines", "blender", None, true)?
            .ok_or_else(|| {
                SliceFailure::new("environment_unavailable", "Missing engines.blender", 3)
            })?;
        let mut argv = vec![
            blender.display().to_string(),
            "--factory-startup".to_owned(),
            "-b".to_owned(),
            "-t".to_owned(),
            "4".to_owned(),
            "--python-exit-code".to_owned(),
            "1".to_owned(),
            "--python".to_owned(),
            root.join("kernel/blender/export_regions.py")
                .display()
                .to_string(),
            "--".to_owned(),
            "--blend".to_owned(),
            bound(&regions["blend"])?.display().to_string(),
            "--palette".to_owned(),
        ];
        argv.push(
            names
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
        );
        argv.extend([
            "--out".to_owned(),
            source.display().to_string(),
            "--report".to_owned(),
            directory.join("colour-export.json").display().to_string(),
        ]);
        require_result(&engine::run_engine(
            &argv,
            directory,
            "export-colours",
            180,
            4.0,
        )?)?;
    }
    let slice_input = artifact_value(&source)?;
    let profiles = inputs["profiles"]
        .as_array()
        .ok_or_else(|| SliceFailure::new("invalid_slice", "Missing profiles", 2))?;
    let environment = inputs["environment"]
        .as_object()
        .ok_or_else(|| SliceFailure::new("invalid_slice", "Missing slice environment", 2))?;
    let out = directory.join("qidi");
    let result = qidi_kernel::run(&source, &out, &inputs)
        .map_err(|error| SliceFailure::new(error.code, error.message, error.exit_code))?;
    let plate = result["sliced_plates"]
        .as_array()
        .and_then(|plates| plates.first())
        .ok_or_else(|| {
            SliceFailure::new("invalid_slicer_result", "Slicer returned no plate.", 4)
        })?;
    for item in std::iter::once(&slice_input)
        .chain(std::iter::once(&candidate["mesh"]))
        .chain(profiles.iter())
    {
        bound(item)?;
    }
    let gcode = out.join("plate_1.gcode");
    let stem = source
        .file_stem()
        .ok_or_else(|| SliceFailure::new("invalid_input", "Slice source has no stem", 2))?
        .to_string_lossy();
    let project = out.join(format!("{stem}.3mf"));
    let exe = std::env::current_exe()
        .map_err(|error| SliceFailure::new("missing_runtime", error.to_string(), 3))?;
    let large = options.toolpath_budget == "large";
    let paths = spatial::analyze(
        &gcode,
        expectation_spec.as_ref(),
        Some(&project),
        if large { 5_000_000 } else { 2_000_000 },
        if large { 15_000_000 } else { 5_000_000 },
        &exe,
    )
    .map_err(|error| SliceFailure::new("toolpaths", error, 4))?;
    let spatial_path = directory.join("toolpaths.json");
    save(&spatial_path, &paths)?;
    let policy = root.join("profiles/thresholds-default.toml");
    let coverage = foundation::audit(&gcode, &exe, &policy)
        .map_err(|error| SliceFailure::new("support_coverage", error, 4))?;
    let coverage_path = directory.join("support-coverage.json");
    save(&coverage_path, &coverage)?;
    let diagnostics = foundation::slicer_warnings(
        &out.join("slicer.log"),
        plate["warning_message"].as_str().unwrap_or(""),
    )
    .map_err(|error| SliceFailure::new("slicer_diagnostics", error, 4))?;
    let diagnostics_path = directory.join("slicer-diagnostics.json");
    save(&diagnostics_path, &diagnostics)?;
    let gate = foundation::gate_row(&coverage);
    if gate["ok"] != true {
        return Err(SliceFailure::new(
            "model_island_foundations",
            string(&gate["detail"], "gate detail")?,
            1,
        )
        .hinted("Inspect support-coverage.json; correct the slice and retry in a new attempt."));
    }
    if diagnostics["log_available"] != true
        || diagnostics["summary_warning"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
        || diagnostics["support_warning_count"].as_u64().unwrap_or(0) > 0
    {
        return Err(SliceFailure::new(
            "slicer_support_warnings",
            "Slicer warnings need investigation; see slicer-diagnostics.json.",
            1,
        )
        .hinted(
            "Correct the cause and slice a new attempt; an empty summary warning is insufficient.",
        ));
    }
    let current = status::slice_inputs(candidate, regions, &declaration)?;
    if let Some(reason) = jobs::stale_reason(&dependencies, &current) {
        return Err(SliceFailure::new("slice_inputs_changed", reason, 5));
    }
    let filaments = plate["filaments"].as_array().ok_or_else(|| {
        SliceFailure::new("invalid_slicer_result", "Slicer returned no filaments.", 4)
    })?;
    let mut usage = Vec::new();
    let mut grams = 0.0;
    let mut grams_integer = Some(0_i64);
    for filament in filaments {
        let total = filament["total_used_g"].as_f64().ok_or_else(|| {
            SliceFailure::new("invalid_slicer_result", "Missing total_used_g.", 4)
        })?;
        grams += total;
        grams_integer = grams_integer.and_then(|sum| {
            filament["total_used_g"]
                .as_i64()
                .and_then(|value| sum.checked_add(value))
        });
        let other = match (
            filament["total_used_g"].as_i64(),
            filament["main_used_g"].as_i64(),
        ) {
            (Some(total), Some(main)) => json!(total - main),
            _ => filament["main_used_g"]
                .as_f64()
                .map_or(Value::Null, |main| json!(total - main)),
        };
        usage.push(
            json!({"slicer_filament_id":filament["id"],"total_g":filament["total_used_g"],
            "main_g":filament.get("main_used_g"),
            "other_g":other,"purge_only_g":null}),
        );
    }
    let mut switching = cost::analyse_qidi(&result)
        .map_err(|error| SliceFailure::new("invalid_slicer_result", error, 4))?;
    cost::round_public(&mut switching)
        .map_err(|error| SliceFailure::new("invalid_slicer_result", error, 4))?;
    let mut bounds = Map::new();
    if let Some(models) = paths["model_by_tool"].as_object() {
        for (tool, data) in models {
            bounds.insert(tool.clone(), data["bounds_mm"].clone());
        }
    }
    Ok(
        json!({"source":slice_input,"geometry":candidate["mesh"],"profiles":profiles,"filaments":names,
        "candidate_id":candidate["id"],"mode":mode,"runtime":"rust","dependencies":dependencies,
        "recipe":recipe,"expectations":expectations,"toolpaths":artifact_value(&spatial_path)?,
        "support_coverage":artifact_value(&coverage_path)?,"slicer_diagnostics":artifact_value(&diagnostics_path)?,
        "toolpath_budget":options.toolpath_budget,"spatially_verified":paths["spatially_verified"],
        "nozzle_mm":inputs["nozzle_mm"],
        "bed_pose":{"arrange":environment["ARRANGE"],"ensure_on_bed":environment["ENSURE_ON_BED"],
            "requested_dimensions_mm":candidate["summary"]["checks"]["bbox_mm"],
            "slicer_reported_objects":plate.get("objects"),"model_path_bounds_by_tool":bounds},
        "material_estimates":usage,
        "material_estimate_scope":"Slicer main/total fields retained; other is their difference, not a pure-purge claim. Purge-only grams unavailable.",
        "switching_analysis":switching,"project":artifact_value(&project)?,"gcode":artifact_value(&gcode)?,
        "report":artifact_value(&out.join("result.json"))?,"print_time_s":plate["total_predication"],
        "filament_g":grams_integer.map_or_else(||json!(grams),|value|json!(value)),"warnings":plate.get("warning_message"),"physically_verified":false,
        "appearance_review":"unreviewed","scope":"Offline slicing; no printer was contacted"}),
    )
}
