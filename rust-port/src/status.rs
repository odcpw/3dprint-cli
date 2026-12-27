//! Read-only artwork job status assembled from immutable attempts.

use crate::decision;
use crate::evidence::{Artifact, artifact, verify};
use crate::jobs::{self, JobFailure};
use crate::machine::MachineContext;
use crate::recipe;
use crate::repository;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub fn compact(candidate: &Value) -> Value {
    let mut compact = Map::new();
    for key in [
        "id",
        "mesh",
        "checks_passed",
        "inspection",
        "export_check",
        "thin_spots",
    ] {
        if let Some(value) = candidate.get(key) {
            compact.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(summary) = candidate.get("summary")
        && summary.as_object().is_some_and(|object| !object.is_empty())
    {
        let mut reduced = Map::new();
        if let Some(gates) = summary.get("gates") {
            reduced.insert("gates".to_owned(), gates.clone());
        }
        if let Some(checks) = summary.get("checks").and_then(Value::as_object) {
            let mut checks = checks.clone();
            checks.remove("thickness_diagnostics");
            reduced.insert("checks".to_owned(), Value::Object(checks));
        }
        compact.insert("summary".to_owned(), Value::Object(reduced));
    }
    Value::Object(compact)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl From<JobFailure> for StatusFailure {
    fn from(error: JobFailure) -> Self {
        Self {
            code: error.code,
            message: error.message,
            exit_code: error.exit_code,
        }
    }
}

impl StatusFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

fn repo_root() -> Result<PathBuf, StatusFailure> {
    repository::root()
        .map_err(|error| StatusFailure::new(error.code, error.message, error.exit_code))
}

fn artifact_value(path: &Path) -> Result<Value, StatusFailure> {
    serde_json::to_value(artifact(path).map_err(|error| {
        StatusFailure::new(
            "missing_artifact",
            format!("{}: {error}", path.display()),
            2,
        )
    })?)
    .map_err(|error| StatusFailure::new("invalid_artifact", error.to_string(), 2))
}
fn retired_python_artifact(root: &Path, name: &str) -> Option<Value> {
    let sha = match name {
        "threedp/review.py" => "0746425c7f6e231c8785d1782dcf10f1d3f87c1b0286c1c0047f210f9828603d",
        "threedp/comparison.py" => {
            "b2e8d5fdd7b86ee2cffc6133e128e5712a89fd28ecd1c9b7889fceff972b6233"
        }
        "threedp/toolpaths.py" => {
            "734bfcd3b7a9870b6e2d52608d75331de6a50730664db78e153284d322b31b24"
        }
        "threedp/support_coverage.py" => {
            "0a13209de533f2fdcb58df21d62032f25823b9d4755e0845947d0efd969e1603"
        }
        _ => return None,
    };
    Some(json!({"path":root.join(name),"sha256":sha}))
}

pub fn check_inputs(candidate: &Value, height: &Value) -> Result<Value, StatusFailure> {
    let root = repo_root()?;
    let machine = MachineContext::from_process(&root);
    let interpreter = machine
        .resolve("interpreters", "mesh", None, false)
        .map_err(|error| StatusFailure::new(error.code, error.message, error.exit_code))?;
    let mut metadata = Vec::new();
    if let Some(interpreter) = interpreter
        && let Some(venv) = interpreter.parent().and_then(Path::parent)
    {
        let library = venv.join("lib");
        if let Ok(versions) = fs::read_dir(library) {
            for version in versions.flatten() {
                if !version.file_name().to_string_lossy().starts_with("python") {
                    continue;
                }
                let packages = version.path().join("site-packages");
                if let Ok(distributions) = fs::read_dir(packages) {
                    for distribution in distributions.flatten() {
                        let name = distribution.file_name().to_string_lossy().into_owned();
                        if name.starts_with("open3d-") && name.ends_with(".dist-info") {
                            let path = distribution.path().join("METADATA");
                            if path.is_file() {
                                metadata.push(path);
                            }
                        }
                    }
                }
            }
        }
    }
    metadata.sort();
    let mut files = Vec::new();
    for path in &metadata {
        files.push(artifact_value(path)?);
        let record = path.parent().unwrap().join("RECORD");
        if record.is_file() {
            files.push(artifact_value(&record)?);
        }
    }
    let checker: Vec<Value> = [
        "kernel/blender/check_mesh.py",
        "kernel/blender/solidify.py",
        "kernel/mesh/check_export.py",
    ]
    .iter()
    .map(|name| artifact_value(&root.join(name)))
    .collect::<Result<_, _>>()?;
    Ok(json!({
        "geometry":candidate["mesh"],
        "height_mm":height,
        "export_backend":{"distributions":metadata.len(),"files":files},
        "checker":checker,
        "thresholds":artifact_value(&root.join("profiles/thresholds-default.toml"))?
    }))
}

pub fn checks_stale(candidate: &Value, height: &Value) -> Result<Option<String>, StatusFailure> {
    let binding = candidate.get("check_dependencies").unwrap_or(&Value::Null);
    if binding["schema"] != "3dp/dependencies/1" {
        return Ok(Some(
            "Legacy result has no complete dependency binding; rerun the operation.".to_owned(),
        ));
    }
    let expected = check_inputs(candidate, height)?;
    if let Some(reason) = jobs::stale_reason(binding, &expected) {
        return Ok(Some(reason));
    }
    for key in ["inspection", "export_check"] {
        let item: Artifact = match serde_json::from_value(candidate[key].clone()) {
            Ok(item) => item,
            Err(_) => return Ok(Some(format!("'{key}'"))),
        };
        let path = match verify(&item) {
            Ok(path) => path,
            Err(_) => {
                return Ok(Some(format!(
                    "Artifact changed or disappeared: {}",
                    item.path.display()
                )));
            }
        };
        let report: Value = match fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
        {
            Some(report) => report,
            None => return Ok(Some(format!("Cannot read JSON from {}", path.display()))),
        };
        if report["source_sha256"] != candidate["mesh"]["sha256"] {
            return Ok(Some("Check report names different geometry.".to_owned()));
        }
    }
    Ok(None)
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, StatusFailure> {
    value
        .get(key)
        .ok_or_else(|| StatusFailure::new("missing_field", format!("'{key}'"), 4))
}

pub(crate) fn colour_inputs(candidate: &Value, result: &Value) -> Result<Value, StatusFailure> {
    let root = repo_root()?;
    let rules = [
        "kernel/blender/regions.py",
        "kernel/blender/paint.py",
        "kernel/blender/region_registry.py",
        "kernel/blender/select_region.py",
    ]
    .iter()
    .map(|name| artifact_value(&root.join(name)))
    .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "candidate_id":field(candidate, "id")?,
        "geometry":field(candidate, "mesh")?,
        "source":field(result, "source")?,
        "selection":field(result, "source_selection")?,
        "source_map":field(result, "source_map")?,
        "palette":field(result, "palette_spec")?,
        "edits":field(result, "edits")?,
        "base_colour":result.get("base_colour"),
        "region_operations":result.get("region_operations"),
        "parent_colours":result.get("parent_colours"),
        "region_selections":result.get("region_selections"),
        "registry":result.get("region_registry"),
        "transfer_policy":artifact_value(&root.join("profiles/colour-transfer.toml"))?,
        "rules":rules
    }))
}

pub fn colours_stale(candidate: &Value, result: &Value) -> Result<Option<String>, StatusFailure> {
    if result.get("dependencies").is_none() {
        return Ok(Some(
            "Legacy colour result has no candidate/source/rule binding.".to_owned(),
        ));
    }
    let expected = colour_inputs(candidate, result)?;
    if let Some(reason) = jobs::stale_reason(&result["dependencies"], &expected) {
        return Ok(Some(reason));
    }
    for key in ["blend", "glb", "report"] {
        let item: Artifact = serde_json::from_value(field(result, key)?.clone())
            .map_err(|error| StatusFailure::new("invalid_artifact", error.to_string(), 2))?;
        if verify(&item).is_err() {
            return Ok(Some(format!(
                "Artifact changed or disappeared: {}",
                item.path.display()
            )));
        }
    }
    Ok(None)
}

pub fn latest_colours(
    history: &[Value],
    candidate: &Value,
) -> Result<Option<Value>, StatusFailure> {
    for record in history.iter().rev() {
        let Some(result) = record.get("colours").filter(|value| !value.is_null()) else {
            continue;
        };
        if result["candidate_id"] == candidate["id"] {
            return Ok(colours_stale(candidate, result)?
                .is_none()
                .then(|| result.clone()));
        }
    }
    Ok(None)
}

fn stale_colour_output(
    history: &[Value],
    candidate: &Value,
) -> Result<Option<String>, StatusFailure> {
    for record in history.iter().rev() {
        let Some(result) = record.get("colours").filter(|value| !value.is_null()) else {
            continue;
        };
        if result["candidate_id"] == candidate["id"]
            || (result.get("candidate_id").is_none()
                && result["mesh_sha256"] == candidate["mesh"]["sha256"])
        {
            return colours_stale(candidate, result);
        }
    }
    Ok(None)
}

fn review_inputs(
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
    record: &Value,
) -> Result<Value, StatusFailure> {
    let root = repo_root()?;
    let native = record["review_dependencies"]["inputs"]["implementation"][0]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("rust-port/src/review_build.rs"));
    let names: &[&str] = if native {
        &[
            "rust-port/src/review_build.rs",
            "rust-port/src/comparison.rs",
            "kernel/blender/render-views.py",
        ]
    } else {
        &[
            "threedp/review.py",
            "threedp/comparison.py",
            "kernel/blender/render-views.py",
        ]
    };
    let implementation = names
        .iter()
        .map(|name| {
            retired_python_artifact(&root, name)
                .map_or_else(|| artifact_value(&root.join(name)), Ok)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let renders = field(record, "renders")?.as_array().ok_or_else(|| {
        StatusFailure::new("invalid_review", "Review renders must be an array.", 2)
    })?;
    let renders = renders
        .iter()
        .map(|render| {
            Ok(json!({
                "key":field(render, "key")?,
                "cameras":field(render, "cameras")?,
                "sidecar":field(render, "sidecar")?,
                "images":field(render, "images")?
            }))
        })
        .collect::<Result<Vec<Value>, StatusFailure>>()?;
    Ok(json!({
        "candidate_id":field(candidate, "id")?,
        "geometry":field(candidate, "mesh")?,
        "before":field(record, "review_before")?,
        "checks":{
            "inspection":candidate.get("inspection"),
            "export_check":candidate.get("export_check"),
            "check_dependencies":candidate.get("check_dependencies")
        },
        "colours":regions.map(|regions| &regions["dependencies"]),
        "references":spec.get("references").unwrap_or(&json!({})),
        "renders":renders,
        "implementation":implementation
    }))
}

fn review_stale(
    record: &Value,
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
) -> Result<Option<String>, StatusFailure> {
    if record.get("review_dependencies").is_none() {
        return Ok(Some(
            "Legacy review has no complete dependency binding.".to_owned(),
        ));
    }
    let expected = review_inputs(spec, candidate, regions, record)?;
    if let Some(reason) = jobs::stale_reason(&record["review_dependencies"], &expected) {
        return Ok(Some(reason));
    }
    let item: Artifact = serde_json::from_value(field(record, "page")?.clone())
        .map_err(|error| StatusFailure::new("invalid_artifact", error.to_string(), 2))?;
    if verify(&item).is_err() {
        return Ok(Some(format!(
            "Artifact changed or disappeared: {}",
            item.path.display()
        )));
    }
    Ok(None)
}

fn latest_review(
    history: &[Value],
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
) -> Result<Option<Value>, StatusFailure> {
    for record in history.iter().rev() {
        if record.get("page").is_some() && record["review_candidate_id"] == candidate["id"] {
            return Ok(review_stale(record, spec, candidate, regions)?
                .is_none()
                .then(|| record["page"].clone()));
        }
    }
    Ok(None)
}

fn stale_review_output(
    history: &[Value],
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
) -> Result<Option<String>, StatusFailure> {
    for record in history.iter().rev() {
        if record.get("page").is_some()
            && (record["review_candidate_id"] == candidate["id"]
                || (record.get("review_candidate_id").is_none()
                    && record["review_geometry"]["sha256"] == candidate["mesh"]["sha256"]))
        {
            return review_stale(record, spec, candidate, regions);
        }
    }
    Ok(None)
}

pub fn filament_names(regions: &Value) -> Result<Vec<Value>, StatusFailure> {
    if let Some(registry) = regions
        .get("region_registry")
        .filter(|value| !value.is_null())
    {
        let mut names = Vec::new();
        let storage = field(registry, "storage_index")?
            .as_array()
            .ok_or_else(|| {
                StatusFailure::new(
                    "invalid_regions",
                    "Region storage_index must be an array.",
                    2,
                )
            })?;
        for region in storage {
            let id = region.as_str().ok_or_else(|| {
                StatusFailure::new("invalid_regions", "Region IDs must be strings.", 2)
            })?;
            let name = field(field(registry, "filament_mapping")?, id)?;
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        return Ok(names);
    }
    if let Some(names) = regions.get("filament_names").and_then(Value::as_array) {
        return Ok(names.clone());
    }
    let palette = field(regions, "palette")?.as_array().ok_or_else(|| {
        StatusFailure::new("invalid_regions", "Colour palette must be an array.", 2)
    })?;
    palette
        .iter()
        .map(|item| field(item, "name").cloned())
        .collect()
}

pub fn slice_inputs(
    candidate: &Value,
    regions: Option<&Value>,
    result: &Value,
) -> Result<Value, StatusFailure> {
    let root = repo_root()?;
    let mode = field(result, "mode")?;
    let names = if mode == "mapped" {
        if let Some(regions) = regions {
            filament_names(regions)?
        } else {
            field(result, "filaments")?
                .as_array()
                .ok_or_else(|| {
                    StatusFailure::new("invalid_slice", "Slice filaments must be an array.", 2)
                })?
                .clone()
        }
    } else {
        field(result, "filaments")?
            .as_array()
            .ok_or_else(|| {
                StatusFailure::new("invalid_slice", "Slice filaments must be an array.", 2)
            })?
            .clone()
    };
    let budget = result
        .get("toolpath_budget")
        .and_then(Value::as_str)
        .unwrap_or("standard");
    if !matches!(budget, "standard" | "large") {
        return Err(StatusFailure::new(
            "toolpath_budget",
            "Unknown toolpath budget.",
            2,
        ));
    }
    let setting =
        |key: &str, default: &str| std::env::var(key).unwrap_or_else(|_| default.to_owned());
    let slicer = if let Ok(value) = std::env::var("QIDI_STUDIO") {
        if !value.is_empty() {
            PathBuf::from(value)
        } else {
            MachineContext::from_process(&root)
                .resolve("engines", "qidi_studio", None, true)
                .map_err(|error| StatusFailure::new(error.code, error.message, error.exit_code))?
                .unwrap()
        }
    } else {
        MachineContext::from_process(&root)
            .resolve("engines", "qidi_studio", None, true)
            .map_err(|error| StatusFailure::new(error.code, error.message, error.exit_code))?
            .unwrap()
    };
    let mut settings = json!({
        "MACHINE":setting("MACHINE", "machine-q2-0.4.json"),
        "ARRANGE":setting("ARRANGE", "1"),
        "ENSURE_ON_BED":setting("ENSURE_ON_BED", "1"),
        "FILAMENT_IDS":setting("FILAMENT_IDS", ""),
        "QIDI_STUDIO":slicer.display().to_string()
    });
    let mut process = "process-0.16-figurine.json".to_owned();
    let mut recipe_binding = None;
    let mut recipe_nozzle = None;
    let mut profiles = Vec::new();
    if let Some(binding) = result.get("recipe").filter(|value| !value.is_null()) {
        let path = binding["path"].as_str().ok_or_else(|| {
            StatusFailure::new("invalid_artifact", "Recipe path must be a string.", 2)
        })?;
        let (intent, current) = recipe::load(Path::new(path))
            .map_err(|error| StatusFailure::new(error.code, error.message, error.exit_code))?;
        let expected_height = candidate["summary"]["checks"]["bbox_mm"][2]
            .as_f64()
            .ok_or_else(|| {
                StatusFailure::new("invalid_candidate", "Candidate height is missing.", 2)
            })?;
        if (intent["size"]["height_mm"].as_f64().unwrap() - expected_height).abs()
            > intent["size"]["tolerance_mm"].as_f64().unwrap()
        {
            return Err(StatusFailure::new(
                "recipe_size",
                "Slice recipe size differs from inspected candidate.",
                2,
            ));
        }
        if intent["output"]["mode"] == "white" && names != vec![json!("white")] {
            return Err(StatusFailure::new(
                "recipe_mapping",
                "White recipe requires every delivered region to use white.",
                2,
            ));
        }
        if intent["output"]["mode"] == "mapped" {
            let registry = regions
                .and_then(|item| item.get("region_registry"))
                .filter(|item| !item.is_null());
            let mapping_matches = registry.is_some_and(|registry| {
                registry["regions"].as_array().is_some_and(|items| {
                    items.iter().all(|item| {
                        let Some(id) = item["id"].as_str() else {
                            return false;
                        };
                        let Some(material) = item["material"].as_str() else {
                            return false;
                        };
                        registry["filament_mapping"].get(id).is_some_and(|mapped| {
                            intent["output"]["material_to_filament"].get(material) == Some(mapped)
                        })
                    })
                })
            });
            if mode != "mapped" || !mapping_matches {
                return Err(StatusFailure::new(
                    "recipe_mapping",
                    "Current region mapping differs from the recipe output mapping.",
                    2,
                ));
            }
        }
        for item in [
            &intent["process"]["printer_profile"],
            &intent["process"]["process_profile"],
        ] {
            profiles.push(item.clone());
        }
        for name in &names {
            let name = name.as_str().ok_or_else(|| {
                StatusFailure::new("invalid_slice", "Filament names must be strings.", 2)
            })?;
            profiles.push(intent["filaments"].get(name).cloned().ok_or_else(|| {
                StatusFailure::new(
                    "filament_profiles",
                    "Recipe lacks a requested filament profile.",
                    2,
                )
            })?);
        }
        if profiles
            .iter()
            .any(|item| item["path"].as_str().is_some_and(|path| path.contains(';')))
        {
            return Err(StatusFailure::new(
                "profile_path",
                "Profile paths cannot contain semicolons.",
                2,
            ));
        }
        settings["MACHINE"] = profiles[0]["path"].clone();
        process = profiles[1]["path"].as_str().unwrap().to_owned();
        recipe_nozzle = intent["process"]["nozzle_mm"].as_f64();
        recipe_binding = Some(serde_json::to_value(current).unwrap());
    } else {
        profiles.push(artifact_value(
            &root
                .join("profiles/qidi-q2")
                .join(settings["MACHINE"].as_str().unwrap()),
        )?);
        profiles.push(artifact_value(
            &root.join("profiles/qidi-q2").join(&process),
        )?);
        for name in &names {
            let name = name.as_str().ok_or_else(|| {
                StatusFailure::new("invalid_slice", "Filament names must be strings.", 2)
            })?;
            profiles.push(artifact_value(
                &root
                    .join("profiles/qidi-q2")
                    .join(format!("filament-pla-{name}.json")),
            )?);
        }
    }
    let machine_profile = PathBuf::from(profiles[0]["path"].as_str().unwrap());
    let machine_profile: Value = serde_json::from_slice(
        &fs::read(&machine_profile)
            .map_err(|error| StatusFailure::new("missing_file", error.to_string(), 2))?,
    )
    .map_err(|error| StatusFailure::new("invalid_json", error.to_string(), 2))?;
    let nozzles = machine_profile["nozzle_diameter"].as_array();
    let nozzle = nozzles
        .and_then(|values| values.first())
        .and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str()?.parse::<f64>().ok())
        })
        .ok_or_else(|| {
            StatusFailure::new(
                "invalid_profile",
                "Machine profile lacks nozzle_diameter.",
                2,
            )
        })?;
    if let Some(declared) = recipe_nozzle {
        let matches = nozzles.is_some_and(|values| {
            !values.is_empty()
                && values.iter().all(|value| {
                    value
                        .as_f64()
                        .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
                        == Some(declared)
                })
        });
        if !matches {
            return Err(StatusFailure::new(
                "nozzle_profile",
                "Recipe nozzle differs from machine profile.",
                2,
            ));
        }
    }
    let expectations =
        if let Some(value) = result.get("expectations").filter(|value| !value.is_null()) {
            let path = field(value, "path")?.as_str().ok_or_else(|| {
                StatusFailure::new("invalid_artifact", "Expectation path must be a string.", 2)
            })?;
            Some(artifact_value(Path::new(path))?)
        } else {
            None
        };
    let implementation = if result["runtime"] == "rust" {
        let mut items = [
            "kernel/blender/export_regions.py",
            "kernel/blender/region_registry.py",
            "kernel/blender/paint.py",
            "profiles/thresholds-default.toml",
        ]
        .iter()
        .map(|name| artifact_value(&root.join(name)))
        .collect::<Result<Vec<_>, _>>()?;
        let executable = std::env::current_exe()
            .map_err(|error| StatusFailure::new("missing_runtime", error.to_string(), 3))?;
        items.push(artifact_value(&executable)?);
        items
    } else {
        [
            "kernel/slice-q2.sh",
            "kernel/blender/export_regions.py",
            "kernel/blender/region_registry.py",
            "kernel/blender/paint.py",
            "threedp/toolpaths.py",
            "threedp/support_coverage.py",
            "profiles/thresholds-default.toml",
        ]
        .iter()
        .map(|name| {
            retired_python_artifact(&root, name)
                .map_or_else(|| artifact_value(&root.join(name)), Ok)
        })
        .collect::<Result<Vec<_>, _>>()?
    };
    let colours = if mode == "mapped" {
        if let Some(regions) = regions {
            Some(json!({
                "dependencies":field(regions, "dependencies")?,
                "blend":field(regions, "blend")?,
                "glb":field(regions, "glb")?,
                "report":field(regions, "report")?
            }))
        } else {
            None
        }
    } else {
        None
    };
    Ok(json!({
        "candidate_id":field(candidate, "id")?,
        "geometry":field(candidate, "mesh")?,
        "checks":candidate.get("check_dependencies"),
        "mode":mode,
        "filaments":names,
        "colours":colours,
        "profiles":profiles,
        "process_argument":process,
        "recipe":recipe_binding,
        "expectations":expectations,
        "toolpath_budget":budget,
        "nozzle_mm":recipe_nozzle.unwrap_or(nozzle),
        "environment":settings,
        "slicer":artifact_value(&slicer)?,
        "implementation":implementation
    }))
}

fn slice_stale(
    result: &Value,
    candidate: &Value,
    regions: Option<&Value>,
) -> Result<Option<String>, StatusFailure> {
    if result.get("dependencies").is_none() {
        return Ok(Some(
            "Legacy slice lacks mapping/profile dependencies; reslice.".to_owned(),
        ));
    }
    let expected = slice_inputs(candidate, regions, result)?;
    Ok(jobs::stale_reason(&result["dependencies"], &expected))
}

pub fn latest_slice(
    history: &[Value],
    candidate: &Value,
    regions: Option<&Value>,
) -> Result<Option<Value>, StatusFailure> {
    for record in history.iter().rev() {
        let Some(result) = record.get("slice").filter(|value| !value.is_null()) else {
            continue;
        };
        if result["candidate_id"] != candidate["id"] {
            continue;
        }
        if slice_stale(result, candidate, regions)?.is_some() {
            return Ok(None);
        }
        for key in [
            "project",
            "gcode",
            "report",
            "toolpaths",
            "support_coverage",
            "slicer_diagnostics",
        ] {
            if let Some(value) = result.get(key).filter(|value| !value.is_null()) {
                let item: Artifact = serde_json::from_value(value.clone()).map_err(|error| {
                    StatusFailure::new("invalid_artifact", error.to_string(), 2)
                })?;
                if verify(&item).is_err() {
                    return Err(StatusFailure::new(
                        "artifact_changed",
                        format!("Artifact changed or disappeared: {}", item.path.display()),
                        5,
                    ));
                }
            } else if matches!(key, "project" | "gcode" | "report") {
                return Err(StatusFailure::new("missing_field", format!("'{key}'"), 4));
            }
        }
        return Ok(Some(result.clone()));
    }
    Ok(None)
}

fn stale_slice_output(
    history: &[Value],
    candidate: &Value,
    regions: Option<&Value>,
) -> Result<Option<String>, StatusFailure> {
    for record in history.iter().rev() {
        let Some(result) = record.get("slice").filter(|value| !value.is_null()) else {
            continue;
        };
        if result["candidate_id"] == candidate["id"]
            || (result.get("candidate_id").is_none()
                && result["geometry"]["sha256"] == candidate["mesh"]["sha256"])
        {
            return slice_stale(result, candidate, regions);
        }
    }
    Ok(None)
}

pub fn report(job: &Path, include_history: bool, limit: i64) -> Result<Value, StatusFailure> {
    let (root, spec) = jobs::load(job)?;
    let history = jobs::records(&root)?;
    let spec = jobs::effective_spec(&spec, &history)?;
    if !(1..=100).contains(&limit) {
        return Err(StatusFailure {
            code: "invalid_limit",
            message: "--limit must be 1..100".to_owned(),
            exit_code: 2,
        });
    }
    let has_candidate = history
        .iter()
        .any(|record| record.get("candidate").is_some());
    let candidate = if has_candidate {
        Some(jobs::current(&root)?)
    } else {
        None
    };
    let pending: Vec<Value> = history
        .iter()
        .filter(|record| record["state"] == "pending")
        .map(|record| record["attempt"].clone())
        .collect();
    let problems: Vec<Value> = history
        .iter()
        .filter(|record| {
            record["state"] == "pending"
                || record["state"] == "corrupt"
                || record.get("unpublished_records").is_some()
        })
        .map(|record| {
            let mut problem = Map::new();
            for key in [
                "attempt",
                "state",
                "error",
                "record_path",
                "unpublished_records",
            ] {
                if let Some(value) = record.get(key) {
                    problem.insert(key.to_owned(), value.clone());
                }
            }
            Value::Object(problem)
        })
        .collect();
    let colours = if let Some(candidate) = &candidate {
        latest_colours(&history, candidate)?
    } else {
        None
    };
    let mut status = json!({
        "job":root,
        "candidate":candidate.as_ref().map(compact),
        "uncompleted_attempts":pending,
        "attempt_count":history.len(),
        "history_healthy":problems.is_empty(),
        "history_problems":problems,
        "colours":colours
    });
    if let Some(candidate) = candidate {
        let stale_reason = checks_stale(&candidate, &spec["height_mm"])?;
        status["checks_stale_reason"] = json!(stale_reason);
        let mut stale_outputs = Map::new();
        if let Some(reason) = stale_colour_output(&history, &candidate)? {
            stale_outputs.insert("colours".to_owned(), Value::String(reason));
        }
        if let Some(reason) = stale_review_output(&history, &spec, &candidate, colours.as_ref())? {
            stale_outputs.insert("review".to_owned(), Value::String(reason));
        }
        if let Some(reason) = stale_slice_output(&history, &candidate, colours.as_ref())? {
            stale_outputs.insert("slice".to_owned(), Value::String(reason));
        }
        status["stale_outputs"] = Value::Object(stale_outputs);
        status["next"] = if status["checks_stale_reason"].is_null() {
            json!([
                "review",
                "colours",
                if candidate["checks_passed"] == true {
                    "slice"
                } else {
                    "repair"
                }
            ])
        } else {
            json!(["inspect"])
        };
        status["latest_review"] = json!(latest_review(
            &history,
            &spec,
            &candidate,
            colours.as_ref()
        )?);
        let slice = if status["checks_stale_reason"].is_null() {
            latest_slice(&history, &candidate, colours.as_ref())?
        } else {
            None
        };
        status["latest_slice"] = slice
            .as_ref()
            .map(|value| value["project"].clone())
            .unwrap_or(Value::Null);
        status["latest_slice_mapping"] = slice
            .as_ref()
            .map(|value| json!({"mode":value["mode"],"filaments":value["filaments"]}))
            .unwrap_or(Value::Null);
        status["selected"] = candidate["id"].clone();
        status["decisions"] = decision::summaries(
            &spec,
            &candidate,
            colours.as_ref(),
            &history,
            slice.as_ref(),
        );
    }
    if include_history {
        let selected = history.len().saturating_sub(limit as usize);
        status["history"] = Value::Array(
            history[selected..]
                .iter()
                .map(|record| {
                    let mut compact = Map::new();
                    for key in ["attempt", "command", "state", "ok", "error"] {
                        if let Some(value) = record.get(key) {
                            compact.insert(key.to_owned(), value.clone());
                        }
                    }
                    Value::Object(compact)
                })
                .collect(),
        );
    }
    Ok(status)
}

pub fn guide(job: &Path, binary: &str) -> Result<Value, StatusFailure> {
    let mut status = report(job, false, 20)?;
    let (root, _) = jobs::load(job)?;
    let root_name = root.display().to_string();
    let mut actions = vec![json!({
        "argv":[binary,"status",root_name,"--history"],
        "reason":"Inspect retained attempts and evidence."
    })];
    if status["candidate"].is_null() {
        actions.push(json!({
            "argv":[binary,"import","--help"],
            "reason":"Create a fresh job for a chosen Meshy GLB or STL with --mesh and the intended physical --height-mm. One or several reference views may be retained."
        }));
        let history = jobs::records(&root)?;
        if let Some(last) = history
            .iter()
            .rev()
            .find(|item| item["command"] == "generate")
        {
            let params = &last["parameters"];
            let directory = root
                .join("attempts")
                .join(last["attempt"].as_str().unwrap_or_default())
                .join("generation");
            let mut events: Vec<_> = fs::read_dir(&directory)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect();
            events.sort();
            let mut last_state = None;
            let mut prompt_id = None;
            for path in events {
                let event: Value = serde_json::from_slice(&fs::read(&path).map_err(|error| {
                    StatusFailure::new("unreadable_file", error.to_string(), 2)
                })?)
                .map_err(|error| StatusFailure::new("invalid_json", error.to_string(), 2))?;
                if let Some(id) = event.get("prompt_id").filter(|item| !item.is_null()) {
                    prompt_id = Some(id.clone());
                }
                last_state = event.get("state").cloned();
            }
            status["generation_recovery"] = json!({
                "attempt":last["attempt"],"prompt_id":prompt_id,
                "server":params.get("server"),"output_root":params.get("output_root"),
                "last_state":last_state.unwrap_or_else(||json!("no durable submission plan")),
                "resubmission_automatic":false,
                "note":"Legacy generation records are retained for inspection; the former worker is no longer available."
            });
        }
    } else {
        if !status["checks_stale_reason"].is_null() {
            actions.push(json!({"argv":[binary,"inspect",root.display().to_string()],
                "reason":"Refresh changed geometry/checker evidence."}));
        }
        actions.push(json!({"argv":[binary,"review",root.display().to_string()],
            "reason":"Compare likeness and visible detail against the reference. An artistic mismatch can lead to another local edit or candidate even when technical checks pass."}));
        if let Some(project) = status["latest_slice"]["path"].as_str()
            && let Some(directory) = Path::new(project).parent()
        {
            actions.push(json!({"argv":[binary,"print-intel",directory],
                "reason":"Read actual colour overlap and switches, support paths and surface feed rates from the retained slice."}));
            let design = status["colours"]["glb"]["path"]
                .as_str()
                .or_else(|| status["candidate"]["mesh"]["path"].as_str());
            let gcode = directory.join("plate_1.gcode");
            let preview = directory.join("preview");
            if let Some(design) = design
                && gcode.is_file()
                && !preview.exists()
            {
                actions.push(json!({"argv":[binary,"simulate","preview",gcode,
                    "--design",design,"--output",preview],
                    "reason":"Render the predicted printed surface beside the current design with matched cameras. The preview is an estimate, not physical acceptance."}));
            }
        }
        let design = status["colours"]["glb"]["path"]
            .as_str()
            .or_else(|| status["candidate"]["mesh"]["path"].as_str());
        if let Some(design) = design
            && (root.join("inputs").is_dir() || root.join("refs").is_dir())
        {
            let mut argv = vec![
                binary.to_owned(),
                "project-view".to_owned(),
                root.display().to_string(),
                "--design".to_owned(),
                design.to_owned(),
            ];
            if let Some(slice) = status["latest_slice"]["path"].as_str()
                && let Some(directory) = Path::new(slice).parent()
            {
                let simulation = directory.join("preview");
                if simulation.join("simulation.json").is_file() {
                    argv.push("--simulation".to_owned());
                    argv.push(simulation.display().to_string());
                }
            }
            if root.join("review/index.html").exists() {
                argv.push("--force".to_owned());
            }
            actions.push(json!({"argv":argv,
                "reason":"Build or refresh linked concept, design and physical-simulation views. Previous simulation is labelled when a design edit makes it stale."}));
        }
        if status["candidate"]["checks_passed"] != true {
            actions.push(json!({"argv":[binary,"repair","--help"],
                "reason":"Choose a preservation-aware recipe/policy from diagnostics. No repair values are inferred."}));
        }
        if let Some(decisions) = status["decisions"].as_object() {
            for (scope, value) in decisions {
                if value["state"] != "accepted" {
                    actions.push(json!({"argv":[binary,"accept","--help"],
                        "reason":format!("{scope} is {}; inspect actual evidence and supply an explicit scoped decision.",value["state"].as_str().unwrap_or("unchecked"))}));
                }
            }
        }
        if status["decisions"]["shape"]["state"] == "accepted"
            && status["decisions"]["manufacturing"]["state"] == "accepted"
        {
            actions.push(json!({"argv":[binary,"package","--help"],
                "reason":"Choose a fresh HDD output directory; coloured delivery also requires material acceptance."}));
        }
    }
    actions.truncate(10);
    Ok(json!({
        "job":root,"status":status,"actions":actions,
        "guide":repo_root()?.join("plugin/skills/3dprint/SKILL.md"),
        "native_modelling":{
            "guide":repo_root()?.join("docs/fmodeller/EXPORTING.md"),
            "discover":[binary,"model","--help"],
            "scope":"Immutable STL/GLB import; exact selections/protected features; bounded transforms/smoothing; undo; native checks; checked monochrome export and explicit Model manufacturing source.",
            "intent":"Preserve original brief/recipe bytes with model import --intent-brief/--intent-recipe. Bind source items to native feature IDs and carry constraints; existing job acceptance is not copied automatically.",
            "handoff":"Use the published exports/eNNNN/record.json as source.kind=model in slice-plan; retain exact faces, frames, requirements and loss reports.",
            "fallback":"Use explicit existing Blender/build123d/repair backends for operations absent from the native capability inventory. Native checks do not silently overwrite this artwork job's gate."
        },
        "policy":"Drafts remain unaccepted until scoped evidence passes; never contact the printer."
    }))
}
