//! Immutable artwork-job import, with Blender normalization delegated to a bounded engine.

use crate::engine;
use crate::evidence::{Artifact, Attempt, AttemptFailure, JobLock, artifact, verify, write_json};
use crate::geometry;
use crate::recipe;
use crate::status;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const WHITE: &str = "white:#F5F5F2";

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub job: PathBuf,
    pub mesh: Option<PathBuf>,
    pub from_generation: Option<PathBuf>,
    pub colour_source: Option<PathBuf>,
    pub recipe: Option<PathBuf>,
    pub height_mm: f64,
    pub palette: String,
    pub references: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ImportFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub attempt_directory: Option<PathBuf>,
}

impl ImportFailure {
    fn new(code: impl Into<String>, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            attempt_directory: None,
        }
    }

    fn os(error: io::Error) -> Self {
        let code = match error.kind() {
            io::ErrorKind::NotFound => "missing_file",
            io::ErrorKind::PermissionDenied => "permission_denied",
            io::ErrorKind::AlreadyExists => "already_exists",
            _ => "os_error",
        };
        Self::new(code, error.to_string(), 2)
    }
}

fn artifact_input(path: &Path) -> Result<Artifact, ImportFailure> {
    artifact(path).map_err(|_| {
        ImportFailure::new(
            "missing_artifact",
            format!("Missing or empty artifact: {}", path.display()),
            4,
        )
    })
}

fn verify_input(item: &Artifact) -> Result<PathBuf, ImportFailure> {
    verify(item).map_err(|_| {
        ImportFailure::new(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", item.path.display()),
            5,
        )
    })
}

fn read_json(path: &Path) -> Result<Value, ImportFailure> {
    let text = fs::read_to_string(path).map_err(ImportFailure::os)?;
    serde_json::from_str(&text).map_err(|error| {
        ImportFailure::new(
            "invalid_json",
            format!("Cannot read JSON from {}: {error}", path.display()),
            2,
        )
    })
}

fn validate_palette(value: &str) -> Result<(), ImportFailure> {
    let entry = Regex::new(r"^[a-z][a-z0-9_-]*:#[0-9A-Fa-f]{6}$").unwrap();
    let entries: Vec<&str> = value.split(',').collect();
    if !(1..=8).contains(&entries.len()) || entries.iter().any(|part| !entry.is_match(part)) {
        return Err(ImportFailure::new(
            "invalid_arguments",
            "Use 1–8 entries: name:#RRGGBB,name:#RRGGBB",
            2,
        ));
    }
    let names: HashSet<&str> = entries
        .iter()
        .map(|part| part.split(':').next().unwrap())
        .collect();
    if names.len() != entries.len() {
        return Err(ImportFailure::new(
            "invalid_arguments",
            "Palette names must be unique",
            2,
        ));
    }
    Ok(())
}

fn generation_sources(
    path: &Path,
) -> Result<
    (
        Artifact,
        Artifact,
        Artifact,
        BTreeMap<String, Artifact>,
        Vec<Artifact>,
    ),
    ImportFailure,
> {
    let provenance = artifact_input(path)?;
    let generated = read_json(&verify_input(&provenance)?)?;
    if generated["schema"] == "3dp/fal-result/1" {
        if !generated["model"].as_str().is_some_and(|s| !s.is_empty())
            || !generated["request_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        {
            return Err(ImportFailure::new(
                "invalid_generation",
                "fal result lacks a model or request ID.",
                2,
            ));
        }
        let parse = |value: &Value| -> Result<Artifact, ImportFailure> {
            serde_json::from_value(value.clone()).map_err(|_| {
                ImportFailure::new(
                    "invalid_generation",
                    "fal result has an invalid artifact.",
                    2,
                )
            })
        };
        let mesh = parse(&generated["mesh"])?;
        verify_input(&mesh)?;
        let receipt = parse(&generated["receipt"])?;
        let receipt_json = read_json(&verify_input(&receipt)?)?;
        if receipt_json["schema"] != "3dp/fal-queue/1"
            || receipt_json["model"] != generated["model"]
            || receipt_json["request_id"] != generated["request_id"]
        {
            return Err(ImportFailure::new(
                "invalid_generation",
                "fal result and receipt do not match.",
                2,
            ));
        }
        let intent = parse(&receipt_json["intent"])?;
        let intent_json = read_json(&verify_input(&intent)?)?;
        if intent_json["schema"] != "3dp/fal-intent/1" || intent_json["model"] != generated["model"]
        {
            return Err(ImportFailure::new(
                "invalid_generation",
                "fal receipt and intent do not match.",
                2,
            ));
        }
        return Ok((
            provenance,
            mesh.clone(),
            mesh,
            BTreeMap::new(),
            vec![receipt, intent],
        ));
    }
    if generated["schema"] != "3dp/1"
        || generated["ok"] != true
        || generated["command"] != "generate"
    {
        return Err(ImportFailure::new(
            "invalid_generation",
            "Expected a completed fal result or legacy generation.json record.",
            2,
        ));
    }
    let outputs = generated["outputs"].as_array().ok_or_else(|| {
        ImportFailure::new(
            "invalid_generation",
            "Generation outputs must be an array.",
            2,
        )
    })?;
    let geometry: Vec<&Value> = outputs
        .iter()
        .filter(|item| {
            item["path"]
                .as_str()
                .and_then(|path| Path::new(path).file_name())
                .is_some_and(|name| name.to_string_lossy().starts_with("geometry_"))
        })
        .collect();
    if geometry.len() != 1 {
        return Err(ImportFailure::new(
            "ambiguous_geometry",
            "Generation must name exactly one geometry export.",
            2,
        ));
    }
    let mesh: Artifact = serde_json::from_value(geometry[0].clone()).map_err(|_| {
        ImportFailure::new(
            "invalid_generation",
            "Generation geometry lacks an artifact.",
            2,
        )
    })?;
    let colour = outputs
        .iter()
        .find(|item| {
            item["path"]
                .as_str()
                .and_then(|path| Path::new(path).file_name())
                .is_some_and(|name| name.to_string_lossy().starts_with("textured_"))
        })
        .map(|item| serde_json::from_value::<Artifact>(item.clone()))
        .transpose()
        .map_err(|_| {
            ImportFailure::new(
                "invalid_generation",
                "Generation colour source lacks an artifact.",
                2,
            )
        })?
        .unwrap_or_else(|| mesh.clone());
    let inputs = generated["inputs"].as_array().ok_or_else(|| {
        ImportFailure::new(
            "invalid_generation",
            "Generation inputs must be an array.",
            2,
        )
    })?;
    let mut references = BTreeMap::new();
    for reference in inputs {
        let original = reference["view"].as_str().ok_or_else(|| {
            ImportFailure::new("invalid_generation", "Reference view is missing.", 2)
        })?;
        if !matches!(original, "front" | "back" | "left" | "right") {
            return Err(ImportFailure::new(
                "invalid_reference",
                format!("Unsupported reference view: {original}"),
                2,
            ));
        }
        let name = if generated["reference_sides"] == "camera"
            || generated.get("reference_sides").is_none()
        {
            match original {
                "left" => "right",
                "right" => "left",
                other => other,
            }
        } else {
            original
        };
        let item: Artifact = serde_json::from_value(reference.clone()).map_err(|_| {
            ImportFailure::new("invalid_generation", "Reference lacks an artifact.", 2)
        })?;
        references.insert(name.to_owned(), item);
    }
    Ok((provenance, mesh, colour, references, Vec::new()))
}

fn copy_input(item: &Artifact, destination: &Path) -> Result<Artifact, ImportFailure> {
    let source = verify_input(item)?;
    let mut reader = File::open(&source).map_err(ImportFailure::os)?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(ImportFailure::os)?;
    io::copy(&mut reader, &mut writer).map_err(ImportFailure::os)?;
    writer.flush().map_err(ImportFailure::os)?;
    let copied = artifact_input(destination)?;
    if copied.sha256 != item.sha256 {
        return Err(ImportFailure::new(
            "input_changed",
            format!("Input changed while copying: {}", source.display()),
            5,
        ));
    }
    Ok(copied)
}

fn suffix(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn absolute_fresh_job(path: &Path) -> Result<PathBuf, ImportFailure> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(ImportFailure::new(
            "missing_parent",
            "Create the parent HDD directory before importing.",
            2,
        ));
    }
    let name = path.file_name().ok_or_else(|| {
        ImportFailure::new("invalid_job", "Job path must name a fresh directory.", 2)
    })?;
    let root = parent.canonicalize().map_err(ImportFailure::os)?.join(name);
    if engine::available_bytes(root.parent().unwrap()).map_err(ImportFailure::os)?
        < 2 * 1024_u64.pow(3)
    {
        return Err(ImportFailure::new(
            "low_disk",
            "At least 2 GiB free space is required on the job volume.",
            3,
        ));
    }
    fs::create_dir(&root).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            ImportFailure::new(
                "job_exists",
                format!("Refusing to replace existing job: {}", root.display()),
                5,
            )
        } else {
            ImportFailure::os(error)
        }
    })?;
    Ok(root)
}

pub fn run(options: &ImportOptions) -> Result<Value, ImportFailure> {
    if !options.height_mm.is_finite() || options.height_mm <= 0.0 {
        return Err(ImportFailure::new(
            "invalid_arguments",
            "Expected a finite positive number for --height-mm.",
            2,
        ));
    }
    validate_palette(&options.palette)?;
    let (intent, recipe_binding, palette) = if let Some(path) = &options.recipe {
        let (intent, binding) = recipe::load(path)
            .map_err(|error| ImportFailure::new(error.code, error.message, error.exit_code))?;
        let declared_height = intent["size"]["height_mm"].as_f64().unwrap();
        let tolerance = intent["size"]["tolerance_mm"].as_f64().unwrap();
        if (declared_height - options.height_mm).abs() > tolerance {
            return Err(ImportFailure::new(
                "recipe_size",
                "Import height differs from recipe.",
                2,
            ));
        }
        let palette = intent["materials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                format!(
                    "{}:{}",
                    item["name"].as_str().unwrap(),
                    item["display_rgb"].as_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        if options.palette != WHITE && options.palette != palette {
            return Err(ImportFailure::new(
                "recipe_palette",
                "Import palette differs from recipe.",
                2,
            ));
        }
        (Some(intent), Some(binding), palette)
    } else {
        (None, None, options.palette.clone())
    };
    let (provenance, mesh, mut colour, mut references, generation_chain) =
        match (&options.mesh, &options.from_generation) {
            (Some(path), None) => {
                let mesh = artifact_input(path)?;
                (None, mesh.clone(), mesh, BTreeMap::new(), Vec::new())
            }
            (None, Some(path)) => {
                let (provenance, mesh, colour, references, chain) = generation_sources(path)?;
                (Some(provenance), mesh, colour, references, chain)
            }
            _ => {
                return Err(ImportFailure::new(
                    "invalid_arguments",
                    "Supply exactly one of --mesh and --from-generation.",
                    2,
                ));
            }
        };
    if let Some(path) = &options.colour_source {
        colour = artifact_input(path)?;
    }
    for (view, path) in &options.references {
        references.insert(view.clone(), artifact_input(path)?);
    }
    if let Some(intent) = &intent {
        let recipe_references = recipe::reference_images(intent)
            .map_err(|error| ImportFailure::new(error.code, error.message, error.exit_code))?;
        for (view, item) in recipe_references {
            let item: Artifact = serde_json::from_value(item)
                .map_err(|error| ImportFailure::new("invalid_recipe", error.to_string(), 2))?;
            if references
                .get(&view)
                .is_some_and(|existing| existing.sha256 != item.sha256)
            {
                return Err(ImportFailure::new(
                    "recipe_reference",
                    format!("Generation/import reference differs from recipe: {view}"),
                    2,
                ));
            }
            references.insert(view, item);
        }
    }
    verify_input(&mesh)?;
    verify_input(&colour)?;
    for item in references.values() {
        verify_input(item)?;
    }
    let mesh_suffix = suffix(&mesh.path);
    if !matches!(
        mesh_suffix.as_str(),
        ".glb" | ".gltf" | ".stl" | ".obj" | ".ply"
    ) {
        return Err(ImportFailure::new(
            "unsupported_mesh",
            "Use a GLB, STL, OBJ or PLY mesh.",
            2,
        ));
    }
    if [mesh_suffix.as_str(), suffix(&colour.path).as_str()]
        .iter()
        .any(|extension| matches!(*extension, ".gltf" | ".obj"))
    {
        return Err(ImportFailure::new(
            "external_mesh_resources",
            "Export a self-contained GLB or STL before importing.",
            2,
        ));
    }
    crate::private_output::check(&options.job)
        .map_err(|e| ImportFailure::new("invalid_output", e.to_string(), 2))?;
    let root = absolute_fresh_job(&options.job)?;
    let inputs = root.join("inputs");
    fs::create_dir(&inputs).map_err(ImportFailure::os)?;
    let original = copy_input(&mesh, &inputs.join(format!("source{mesh_suffix}")))?;
    let colour_copy = if colour.path == mesh.path {
        original.clone()
    } else {
        copy_input(
            &colour,
            &inputs.join(format!("colour{}", suffix(&colour.path))),
        )?
    };
    let mut copied_refs = BTreeMap::new();
    for (view, item) in &references {
        copied_refs.insert(
            view.clone(),
            copy_input(item, &inputs.join(format!("{view}{}", suffix(&item.path))))?,
        );
    }
    let mut spec = json!({
        "schema":"3dp/job/1",
        "height_mm":options.height_mm,
        "palette":palette,
        "source":original,
        "colour_source":colour_copy,
        "references":copied_refs,
        "source_provenance":mesh,
        "reference_sides":"anatomical",
        "units":"mm",
        "up":"Z"
    });
    if let Some(provenance) = provenance {
        spec["generation"] = json!(copy_input(&provenance, &inputs.join("generation.json"))?);
    }
    if !generation_chain.is_empty() {
        spec["generation_chain"] = json!({
            "receipt": copy_input(&generation_chain[0], &inputs.join("fal-receipt.json"))?,
            "intent": copy_input(&generation_chain[1], &inputs.join("fal-intent.json"))?
        });
    }
    if let Some(binding) = recipe_binding {
        spec["recipe"] = json!(binding);
    }
    write_json(&root.join("job.json"), &spec).map_err(ImportFailure::os)?;
    let _lock = JobLock::acquire(&root).map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            ImportFailure::new("job_busy", error.to_string(), 5)
        } else {
            ImportFailure::os(error)
        }
    })?;
    let attempt =
        Attempt::begin(&root, "import", json!({"source":mesh})).map_err(ImportFailure::os)?;
    let attempt_directory = attempt.path.clone();
    let mut geometry_failure = None;
    let candidate = attempt.run(|directory, record| {
        let identifier = directory.file_name().unwrap().to_string_lossy();
        let candidate =
            geometry::normalize(&original.path, options.height_mm, directory, &identifier)
                .map_err(|error| {
                    let failure = AttemptFailure::new(error.code, &error.message);
                    geometry_failure = Some(error);
                    failure
                })?;
        record["candidate"] = candidate.clone();
        record["ok"] = Value::Bool(true);
        Ok(candidate)
    });
    let candidate = candidate.map_err(|error| {
        let mut failure = if let Some(geometry) = geometry_failure {
            ImportFailure::new(geometry.code, geometry.message, geometry.exit_code)
        } else {
            ImportFailure::new(error.code, error.message, 2)
        };
        failure.attempt_directory = Some(attempt_directory);
        failure
    })?;
    let next = if candidate["checks_passed"] == true {
        "slice"
    } else {
        "repair"
    };
    let mut payload = Map::new();
    payload.insert("job".to_owned(), json!(root));
    payload.insert("attempt".to_owned(), candidate["id"].clone());
    payload.insert("candidate".to_owned(), status::compact(&candidate));
    payload.insert("next".to_owned(), json!(["inspect", "review", next]));
    Ok(Value::Object(payload))
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            job: PathBuf::new(),
            mesh: None,
            from_generation: None,
            colour_source: None,
            recipe: None,
            height_mm: 100.0,
            palette: WHITE.to_owned(),
            references: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod fal_generation_tests {
    use super::*;
    #[test]
    fn imports_fal_chain_and_rejects_changed_mesh_or_receipt() {
        let dir = std::env::temp_dir().join(format!("3dp-fal-import-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let mesh = dir.join("model.glb");
        fs::write(&mesh, b"model bytes").unwrap();
        let intent = dir.join("intent.json");
        write_json(
            &intent,
            &json!({"schema":"3dp/fal-intent/1","model":"test/model","images":[]}),
        )
        .unwrap();
        let receipt = dir.join("receipt.json");
        write_json(&receipt, &json!({"schema":"3dp/fal-queue/1","model":"test/model","request_id":"123","intent":artifact_input(&intent).unwrap()})).unwrap();
        let result = dir.join("result.json");
        write_json(&result, &json!({"schema":"3dp/fal-result/1","model":"test/model","request_id":"123","mesh":artifact_input(&mesh).unwrap(),"receipt":artifact_input(&receipt).unwrap()})).unwrap();
        let (_, selected, _, _, chain) = generation_sources(&result).unwrap();
        assert_eq!(selected.sha256, artifact_input(&mesh).unwrap().sha256);
        assert_eq!(chain.len(), 2);
        fs::write(&mesh, b"changed model").unwrap();
        assert_eq!(
            generation_sources(&result).unwrap_err().code,
            "artifact_changed"
        );
        fs::write(&mesh, b"model bytes").unwrap();
        fs::write(&receipt, b"modified receipt").unwrap();
        assert_eq!(
            generation_sources(&result).unwrap_err().code,
            "artifact_changed"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
