//! Versioned editable Blender scenes; the engine stays in its bounded subprocess.

use crate::engine;
use crate::evidence::{Artifact, artifact, digest, verify, write_json};
use crate::machine::MachineContext;
use crate::repository;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct SceneFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
}
fn fail(code: &str, message: impl Into<String>, exit_code: i32) -> SceneFailure {
    SceneFailure {
        code: code.to_owned(),
        message: message.into(),
        exit_code,
    }
}
fn io(error: std::io::Error) -> SceneFailure {
    fail("os_error", error.to_string(), 4)
}
fn art(path: &Path) -> Result<Value, SceneFailure> {
    serde_json::to_value(artifact(path).map_err(io)?)
        .map_err(|e| fail("os_error", e.to_string(), 4))
}
fn verified(value: &Value) -> Result<PathBuf, SceneFailure> {
    let item: Artifact = serde_json::from_value(value.clone())
        .map_err(|_| fail("invalid_artifact", "Artifact needs path and sha256.", 2))?;
    verify(&item).map_err(|e| fail("artifact_changed", e.to_string(), 5))
}
fn read(path: &Path) -> Result<Value, SceneFailure> {
    serde_json::from_slice(&fs::read(path).map_err(|e| {
        fail(
            "missing_scene_job",
            format!("Cannot read scene job {}: {e}", path.display()),
            2,
        )
    })?)
    .map_err(|e| fail("invalid_scene_job", e.to_string(), 2))
}
fn load(job: &Path) -> Result<(PathBuf, Value), SceneFailure> {
    let root = job.canonicalize().map_err(|_| {
        fail(
            "missing_scene_job",
            format!("No scene job at {}", job.display()),
            2,
        )
    })?;
    let data = read(&root.join("scene.json"))?;
    if data["schema"] != "3dp/scene/1" {
        return Err(fail(
            "invalid_scene_job",
            format!(
                "Unexpected scene schema in {}",
                root.join("scene.json").display()
            ),
            2,
        ));
    }
    Ok((root, data))
}
fn publish(root: &Path, data: &Value) -> Result<(), SceneFailure> {
    let path = root.join("scene.json");
    let temporary = root.join(format!(".scene-{}.json", uuid::Uuid::new_v4().simple()));
    write_json(&temporary, data).map_err(io)?;
    #[cfg(windows)]
    if path.exists() {
        fs::remove_file(&path).map_err(io)?;
    }
    fs::rename(&temporary, &path).map_err(io)
}
fn attempt_directory(root: &Path, action: &str) -> Result<PathBuf, SceneFailure> {
    let base = root.join("attempts");
    fs::create_dir_all(&base).map_err(io)?;
    let mut sequence = 0u32;
    for entry in fs::read_dir(&base).map_err(io)? {
        let path = entry.map_err(io)?.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str())
            && let Some(prefix) = name.get(0..4)
            && let Ok(found) = prefix.parse::<u32>()
        {
            sequence = sequence.max(found);
        }
    }
    let directory = base.join(format!("{:04}-{action}", sequence + 1));
    fs::create_dir(&directory).map_err(io)?;
    Ok(directory)
}
fn attempt(root: &Path, data: &mut Value, action: &str) -> Result<PathBuf, SceneFailure> {
    let directory = attempt_directory(root, action)?;
    data["attempts"]
        .as_array_mut()
        .ok_or_else(|| fail("invalid_scene_job", "Scene attempts must be an array", 2))?
        .push(json!(directory.file_name().unwrap().to_string_lossy()));
    publish(root, data)?;
    Ok(directory)
}
fn summary(inventory: &Value, report: &Value) -> Value {
    let objects = inventory["objects"].as_array().cloned().unwrap_or_default();
    let mut by_type = Map::new();
    for object in &objects {
        if let Some(kind) = object["type"].as_str() {
            *by_type.entry(kind.to_owned()).or_insert(json!(0)) =
                json!(by_type.get(kind).and_then(Value::as_u64).unwrap_or(0) + 1);
        }
    }
    let mut collections = Map::new();
    if let Some(items) = inventory["collections"].as_object() {
        for (name, members) in items {
            collections.insert(
                name.clone(),
                json!(members.as_array().map(Vec::len).unwrap_or(0)),
            );
        }
    }
    let mut materials = Map::new();
    if let Some(items) = inventory["materials"].as_object() {
        for (name, members) in items {
            materials.insert(
                name.clone(),
                json!(members.as_array().map(Vec::len).unwrap_or(0)),
            );
        }
    }
    json!({"report":report,"object_count":objects.len(),"by_type":by_type,"collections":collections,"materials":materials,"external_assets":inventory.get("external_assets").cloned().unwrap_or(json!([])),"units":inventory["units"],"bounds_scene":inventory["bounds_scene"],"warnings":inventory["warnings"]})
}
fn worker_failed(directory: &Path, spec: &Value, error: &SceneFailure, execution: Option<&Value>) {
    let mut record = json!({"action":spec["action"],"state":"failed","input":art(Path::new(spec["blend"].as_str().unwrap_or(""))).unwrap_or(Value::Null),"error":{"code":error.code,"message":error.message}});
    if let Some(execution) = execution {
        record["execution"] = execution.clone();
    }
    for (key, file) in [
        ("contact_report", "contact-report.json"),
        ("material_source_audit", "material-source-audit.json"),
    ] {
        let path = directory.join(file);
        if path.is_file()
            && let Ok(value) = art(&path)
        {
            record[key] = value;
        }
    }
    let _ = write_json(&directory.join("record.json"), &record);
}
fn worker(directory: &Path, spec: &Value, timeout: u64) -> Result<(Value, Value), SceneFailure> {
    let request = directory.join("worker-request.json");
    write_json(&request, spec).map_err(io)?;
    let root = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let blender = MachineContext::from_process(&root)
        .resolve("engines", "blender", None, true)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?
        .ok_or_else(|| fail("environment_unavailable", "Missing Blender engine", 3))?;
    let command = vec![
        blender.display().to_string(),
        "--factory-startup".to_owned(),
        "-b".to_owned(),
        "-t".to_owned(),
        "4".to_owned(),
        "--python-exit-code".to_owned(),
        "1".to_owned(),
        "--python".to_owned(),
        root.join("kernel/blender/scene_worker.py")
            .display()
            .to_string(),
        "--".to_owned(),
        request.display().to_string(),
    ];
    let memory_gib = spec["request"]["budgets"]["memory_gib"]
        .as_f64()
        .unwrap_or(3.0);
    let execution = engine::run_engine(&command, directory, "blender", timeout, memory_gib)
        .map_err(|e| {
            let error = fail(e.code, e.message, e.exit_code);
            worker_failed(directory, spec, &error, None);
            error
        })?;
    engine::require_engine(&execution, &[0]).map_err(|e| {
        let error = fail(e.code, e.message, e.exit_code);
        worker_failed(directory, spec, &error, Some(&execution));
        error
    })?;
    let result_path = directory.join("worker-result.json");
    if !result_path.is_file() {
        let error = fail(
            "missing_worker_result",
            format!("Blender returned without {}", result_path.display()),
            4,
        );
        worker_failed(directory, spec, &error, Some(&execution));
        return Err(error);
    }
    let result: Value = serde_json::from_slice(&fs::read(&result_path).map_err(io)?)
        .map_err(|e| fail("engine_failed", e.to_string(), 4))?;
    if let Some(error) = result.get("error") {
        let kind = error["kind"].as_str().unwrap_or("engine_failed");
        let code = if kind == "protected_changed" {
            1
        } else if kind.starts_with("invalid")
            || matches!(kind, "missing_selection" | "ambiguous_selection")
        {
            2
        } else {
            4
        };
        let failure = fail(
            kind,
            error["message"].as_str().unwrap_or("Scene worker failed"),
            code,
        );
        worker_failed(directory, spec, &failure, Some(&execution));
        return Err(failure);
    }
    Ok((result, execution))
}
pub fn init(source: &Path, job: &Path, height_mm: Option<f64>) -> Result<Value, SceneFailure> {
    let source = source.canonicalize().map_err(|_| {
        fail(
            "invalid_source",
            format!(
                "Expected an existing .blend, .glb or .stl: {}",
                source.display()
            ),
            2,
        )
    })?;
    let format = source
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !source.is_file() || !matches!(format.as_str(), "blend" | "glb" | "stl") {
        return Err(fail(
            "invalid_source",
            format!(
                "Expected an existing .blend, .glb or .stl: {}",
                source.display()
            ),
            2,
        ));
    }
    if format == "blend" && height_mm.is_some() {
        return Err(fail(
            "invalid_height",
            "--height-mm applies to .glb and .stl sources only.",
            2,
        ));
    }
    if format != "blend" && !height_mm.is_some_and(|n| n.is_finite() && n > 0.0 && n <= 1000.0) {
        return Err(fail(
            "invalid_height",
            "A .glb or .stl source needs --height-mm between 0 and 1000.",
            2,
        ));
    }
    let root_repo = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    MachineContext::from_process(&root_repo)
        .resolve("engines", "blender", None, true)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let root = if job.exists() {
        job.canonicalize().map_err(io)?
    } else {
        fs::create_dir_all(job).map_err(io)?;
        job.canonicalize().map_err(io)?
    };
    let origin = art(&source)?;
    let imported = root.join(format!("source.{format}"));
    if root.join("scene.json").exists()
        || imported.exists() && digest(&imported).map_err(io)? != origin["sha256"].as_str().unwrap()
    {
        return Err(fail(
            "output_exists",
            format!("Scene job already exists: {}", root.display()),
            5,
        ));
    }
    if !imported.exists() {
        fs::copy(&source, &imported).map_err(io)?;
    }
    if digest(&imported).map_err(io)? != origin["sha256"].as_str().unwrap() {
        return Err(fail(
            "input_changed",
            format!("Source changed while copying: {}", source.display()),
            5,
        ));
    }
    let mut data = json!({"attempts":[]});
    let directory = attempt_directory(&root, "init")?;
    let working = directory.join("scene.blend");
    let (result, execution) = worker(
        &directory,
        &json!({"action":if format == "blend" {"init"} else {"init_mesh"},
            "blend":if format == "blend" {&source} else {&imported},
            "height_mm":height_mm,"output":working,"report":directory.join("inventory.json")}),
        180,
    )?;
    verified(&origin)?;
    let attempts: Vec<_> = fs::read_dir(root.join("attempts"))
        .map_err(io)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(str::to_owned))
        .collect();
    let mut attempts = attempts;
    attempts.sort();
    data = json!({"schema":"3dp/scene/1","source":art(&imported)?,"origin":origin,"current":art(&working)?,"revision":0,"features":{},"latest_inventory":art(&directory.join("inventory.json"))?,"attempts":attempts,"import":result.get("import").cloned()});
    publish(&root, &data)?;
    write_json(&directory.join("record.json"),&json!({"action":"init","source":data["source"],"current":data["current"],"inventory":data["latest_inventory"],"execution":execution})).map_err(io)?;
    Ok(
        json!({"job":root,"revision":0,"source":data["source"],"import":data["import"],"inventory":summary(&result["inventory"],&data["latest_inventory"]),"next":["scene feature","scene apply","scene render"]}),
    )
}
pub fn status(job: &Path) -> Result<Value, SceneFailure> {
    let (root, data) = load(job)?;
    verified(&data["source"])?;
    verified(&data["current"])?;
    verified(&data["latest_inventory"])?;
    let mut exports = Vec::new();
    let mut renders = Vec::new();
    for name in data["attempts"]
        .as_array()
        .ok_or_else(|| fail("invalid_scene_job", "Scene attempts must be an array", 2))?
    {
        let name = name.as_str().unwrap_or("");
        let record_path = root.join("attempts").join(name).join("record.json");
        if !record_path.is_file() {
            continue;
        }
        let record = read(&record_path)?;
        if record.get("mesh").is_some() {
            verified(&record["mesh"])?;
            let report = read(&verified(&record["report"])?)?;
            let source_objects = report["source_objects"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let components = report
                .get("components")
                .filter(|v| !v.is_null())
                .unwrap_or(&report["surface"]["components"]);
            exports.push(json!({"attempt":name,"mesh":record["mesh"],"painted":record.get("painted"),"volume_project":record.get("volume_project"),"report":record["report"],"current_revision":record["scene"]["sha256"]==data["current"]["sha256"],"source_object_count":source_objects.len(),"source_objects_preview":source_objects.iter().take(5).collect::<Vec<_>>(),"geometry_gate_passed":report["geometry_gate_passed"],"components":components}));
        }
        if record["renders"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            renders.push(json!(name));
        }
    }
    let features = data["features"].as_object().cloned().unwrap_or_default();
    let feature_counts: Map<String, Value> = features
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                json!({"object_count":v.as_array().map(Vec::len).unwrap_or(0)}),
            )
        })
        .collect();
    let mut actions = vec![
        if features.is_empty() {
            "scene feature"
        } else {
            "scene apply"
        }
        .to_owned(),
        if renders.is_empty() {
            "scene render"
        } else {
            "scene gallery"
        }
        .to_owned(),
    ];
    let current: Vec<_> = exports
        .iter()
        .filter(|e| e["current_revision"] == true)
        .collect();
    if let Some(last) = current.last() {
        if last["geometry_gate_passed"] == true {
            if let Some(path) = last["volume_project"]["path"].as_str() {
                actions.push(format!("Slice the verified multipart QIDI project: 3dp slice --project PROJECT --model {path} --label LABEL --route qidi"));
            } else if let Some(path) = last["painted"]["path"].as_str() {
                actions.push(format!("Slice the painted QIDI derivative: 3dp slice --project PROJECT --model {path} --label LABEL --route qidi"));
            } else {
                actions.push(format!("Slice this selected derivative only: 3dp slice --project PROJECT --model {} --label LABEL --route prusa",last["mesh"]["path"].as_str().unwrap_or("")));
            }
        } else {
            actions.push(
                "Build and inspect a true manufacturing union before slicing the artwork."
                    .to_owned(),
            );
        }
    } else {
        actions.push("scene export".to_owned());
    }
    let inventory = read(&PathBuf::from(
        data["latest_inventory"]["path"].as_str().unwrap(),
    ))?;
    Ok(
        json!({"job":root,"revision":data["revision"],"current":data["current"],"source":data["source"],"import":data.get("import"),"features":feature_counts,"feature_membership_file":root.join("scene.json"),"inventory":summary(&inventory,&data["latest_inventory"]),"attempts":data["attempts"],"exports":exports,"render_attempts":renders,"next":actions}),
    )
}
pub fn feature(job: &Path, name: &str, objects: &[String]) -> Result<Value, SceneFailure> {
    let (root, mut data) = load(job)?;
    verified(&data["current"])?;
    if !regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$")
        .unwrap()
        .is_match(name)
    {
        return Err(fail(
            "invalid_feature",
            "Feature names use letters, digits, underscore and hyphen.",
            2,
        ));
    }
    let inventory = read(&verified(&data["latest_inventory"])?)?;
    let known: std::collections::HashSet<_> = inventory["objects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["name"].as_str())
        .collect();
    let mut selected = Vec::new();
    for object in objects {
        if !selected.contains(object) {
            selected.push(object.clone());
        }
    }
    let missing: Vec<_> = selected
        .iter()
        .filter(|name| !known.contains(name.as_str()))
        .cloned()
        .collect();
    if selected.is_empty() || !missing.is_empty() {
        return Err(fail(
            "missing_selection",
            format!("Unknown or empty object selection: {missing:?}"),
            2,
        ));
    }
    if data["features"].get(name).is_some() {
        return Err(fail(
            "output_exists",
            format!("Feature {name:?} already exists."),
            5,
        ));
    }
    let directory = attempt(&root, &mut data, "feature")?;
    data["features"][name] = json!(selected);
    write_json(&directory.join("record.json"),&json!({"action":"feature","name":name,"objects":selected,"inventory":data["latest_inventory"]})).map_err(io)?;
    publish(&root, &data)?;
    Ok(
        json!({"job":root,"feature":name,"object_count":selected.len(),"record":art(&directory.join("record.json"))?}),
    )
}

fn selected(data: &Value, request: &Value) -> Result<Vec<String>, SceneFailure> {
    let feature = request.get("feature").filter(|v| !v.is_null());
    let direct = request.get("objects").filter(|v| !v.is_null());
    if feature.is_some() == direct.is_some() {
        return Err(fail(
            "invalid_selection",
            "Name exactly one feature or an explicit objects array.",
            2,
        ));
    }
    if let Some(feature) = feature {
        let name = feature.as_str().ok_or_else(|| {
            fail(
                "invalid_selection",
                "feature must be an exact feature name.",
                2,
            )
        })?;
        return data["features"][name]
            .as_array()
            .ok_or_else(|| fail("missing_selection", format!("Unknown feature {name:?}"), 2))?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| fail("invalid_scene_job", "Feature membership is not text.", 2))
            })
            .collect();
    }
    let values = direct
        .unwrap()
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            fail(
                "invalid_selection",
                "objects must be a nonempty array of exact names.",
                2,
            )
        })?;
    let mut names = Vec::new();
    for value in values {
        let name = value.as_str().ok_or_else(|| {
            fail(
                "invalid_selection",
                "objects must be a nonempty array of exact names.",
                2,
            )
        })?;
        if names.contains(&name.to_owned()) {
            return Err(fail(
                "invalid_selection",
                "objects must be a nonempty array of exact names.",
                2,
            ));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn render_artifacts(records: &Value) -> Result<Value, SceneFailure> {
    let mut out = Vec::new();
    let empty = Vec::new();
    for record in records.as_array().unwrap_or(&empty) {
        let mut record = record.clone();
        let path = record["path"]
            .as_str()
            .ok_or_else(|| fail("engine_failed", "Scene render has no image path.", 4))?;
        record["image"] = art(Path::new(path))?;
        out.push(record);
    }
    Ok(json!(out))
}

pub fn apply(job: &Path, request_path: &Path) -> Result<Value, SceneFailure> {
    let (root, mut data) = load(job)?;
    let source = verified(&data["current"])?;
    let request_path = request_path
        .canonicalize()
        .map_err(|e| fail("invalid_request", e.to_string(), 2))?;
    let mut request: Value = serde_json::from_slice(
        &fs::read(&request_path).map_err(|e| fail("invalid_request", e.to_string(), 2))?,
    )
    .map_err(|e| fail("invalid_request", e.to_string(), 2))?;
    if request["schema"] != "3dp/scene-edit/1" {
        return Err(fail(
            "invalid_request",
            "Expected schema 3dp/scene-edit/1",
            2,
        ));
    }
    let objects = selected(&data, &request)?;
    let operations = request["operations"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| fail("invalid_request", "operations must be a nonempty array.", 2))?;
    for operation in operations {
        if !matches!(
            operation["kind"].as_str(),
            Some("translate" | "rotate" | "scale" | "custom")
        ) {
            return Err(fail(
                "invalid_request",
                "Each operation needs kind in ['custom', 'rotate', 'scale', 'translate'].",
                2,
            ));
        }
    }
    let timeout = request
        .get("timeout_s")
        .map(Value::as_i64)
        .unwrap_or(Some(300))
        .filter(|v| (1..=600).contains(v))
        .ok_or_else(|| fail("invalid_timeout", "timeout_s must be 1..600.", 2))?
        as u64;
    let protect = request.get("protect").cloned().unwrap_or(json!([]));
    let protected = protect.as_array().ok_or_else(|| {
        fail(
            "invalid_selection",
            "protect must be an array of unique object names.",
            2,
        )
    })?;
    let mut seen = std::collections::HashSet::new();
    for value in protected {
        let name = value.as_str().ok_or_else(|| {
            fail(
                "invalid_selection",
                "protect must be an array of unique object names.",
                2,
            )
        })?;
        if !seen.insert(name) {
            return Err(fail(
                "invalid_selection",
                "protect must be an array of unique object names.",
                2,
            ));
        }
    }
    let mut scripts = Vec::new();
    for (index, operation) in operations.iter().enumerate() {
        if operation["kind"] == "custom" {
            let raw = operation["script"].as_str().ok_or_else(|| {
                fail("invalid_script", "Custom operations need a script path.", 2)
            })?;
            let path = PathBuf::from(raw).canonicalize().map_err(|_| {
                fail(
                    "invalid_script",
                    format!("Custom operation {index} needs an existing .py script."),
                    2,
                )
            })?;
            if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("py") {
                return Err(fail(
                    "invalid_script",
                    format!("Custom operation {index} needs an existing .py script."),
                    2,
                ));
            }
            scripts.push((index, path));
        }
    }
    let directory = attempt(&root, &mut data, "apply")?;
    let output = directory.join("scene.blend");
    let input_copy = directory.join("input.blend");
    fs::copy(&source, &input_copy).map_err(io)?;
    if digest(&input_copy).map_err(io)? != data["current"]["sha256"].as_str().unwrap() {
        return Err(fail(
            "input_changed",
            format!("Scene input changed during copy: {}", source.display()),
            5,
        ));
    }
    let copied = directory.join("edit-request.json");
    write_json(&copied, &request).map_err(io)?;
    let mut custom = Vec::new();
    for (index, script) in scripts {
        let target = directory.join(format!("custom-{index}.py"));
        fs::copy(&script, &target).map_err(io)?;
        custom.push(json!({"index":index,"script":art(&target)?}));
        request["operations"][index]["script"] = json!(target);
    }
    let spec = json!({"action":"apply","blend":input_copy,"output":output,"report":directory.join("inventory.json"),"objects":objects,"operations":request["operations"],"views":request.get("views").cloned().unwrap_or(json!([])),"render_dir":directory,"protect":protect});
    let (result, execution) = worker(&directory, &spec, timeout)?;
    if !output.is_file() {
        return Err(fail("missing_output", "Blender saved no revision.", 4));
    }
    let before = data["current"].clone();
    data["current"] = art(&output)?;
    data["revision"] = json!(data["revision"].as_i64().unwrap_or(0) + 1);
    data["latest_inventory"] = art(&directory.join("inventory.json"))?;
    let renders = render_artifacts(&result["renders"])?;
    verified(&before)?;
    let record = json!({"action":"apply","request":art(&copied)?,"custom":custom,"before":before,"input_copy":art(&input_copy)?,"after":data["current"],"inventory":data["latest_inventory"],"renders":renders,"execution":execution,"selected_objects":objects,"protected":protect});
    write_json(&directory.join("record.json"), &record).map_err(io)?;
    publish(&root, &data)?;
    Ok(
        json!({"job":root,"revision":data["revision"],"scene":data["current"],"inventory":summary(&result["inventory"],&data["latest_inventory"]),"renders":renders,"record":art(&directory.join("record.json"))?}),
    )
}

pub fn render(job: &Path, views: &Value) -> Result<Value, SceneFailure> {
    let (root, mut data) = load(job)?;
    let source = verified(&data["current"])?;
    let directory = attempt(&root, &mut data, "render")?;
    write_json(&directory.join("views.json"), views).map_err(io)?;
    let (result, execution) = worker(
        &directory,
        &json!({"action":"render","blend":source,"views":views,"render_dir":directory,"report":directory.join("inventory.json")}),
        360,
    )?;
    let renders = render_artifacts(&result["renders"])?;
    verified(&data["current"])?;
    write_json(&directory.join("record.json"),&json!({"action":"render","scene":data["current"],"views":art(&directory.join("views.json"))?,"renders":renders,"execution":execution})).map_err(io)?;
    publish(&root, &data)?;
    Ok(json!({"job":root,"renders":renders,"record":art(&directory.join("record.json"))?}))
}

pub fn export(
    job: &Path,
    objects: &[String],
    feature: Option<&str>,
    label: &str,
) -> Result<Value, SceneFailure> {
    let (root, mut data) = load(job)?;
    let source = verified(&data["current"])?;
    let selection = if let Some(name) = feature {
        selected(&data, &json!({"feature":name}))?
    } else if !objects.is_empty() {
        objects.to_vec()
    } else {
        return Err(fail(
            "missing_selection",
            "Export needs --feature or --object.",
            2,
        ));
    };
    if !regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$")
        .unwrap()
        .is_match(label)
    {
        return Err(fail("invalid_label", "Use a simple alphanumeric label.", 2));
    }
    let repository = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let policy = repository.join("profiles/thresholds-default.toml");
    let settings: toml::Value = toml::from_str(&fs::read_to_string(&policy).map_err(io)?)
        .map_err(|e| fail("invalid_policy", e.to_string(), 3))?;
    let tolerance = settings["scene"]["export_bounds_tolerance_mm"]
        .as_float()
        .ok_or_else(|| {
            fail(
                "invalid_policy",
                "Missing scene.export_bounds_tolerance_mm",
                3,
            )
        })?;
    let directory = attempt(&root, &mut data, "export")?;
    let output = directory.join(format!("{label}.stl"));
    let (result, execution) = worker(
        &directory,
        &json!({"action":"export","blend":source,"objects":selection,"bounds_tolerance_mm":tolerance,"output":output,"report":directory.join("export-report.json")}),
        300,
    )?;
    verified(&data["current"])?;
    let report = &result["export"];
    let record = json!({"action":"export","scene":data["current"],"mesh":art(&output)?,"report":art(&directory.join("export-report.json"))?,"policy":art(&policy)?,"execution":execution});
    write_json(&directory.join("record.json"), &record).map_err(io)?;
    publish(&root, &data)?;
    let next = if report["geometry_gate_passed"] == true {
        vec![
            format!(
                "3dp slice --project PROJECT --model {} --label {label} --route prusa",
                output.display()
            ),
            "3dp assess slice ATTEMPT_DIRECTORY".to_owned(),
        ]
    } else {
        vec!["Inspect the reopened STL report and make a real manufacturing union.".to_owned()]
    };
    let mut compact = Map::new();
    for key in [
        "bounds_before_mm",
        "bounds_reopened_mm",
        "size_delta_mm",
        "triangles",
        "components",
        "boundary_edges",
        "nonmanifold_edges",
        "geometry_gate_passed",
        "scope",
    ] {
        compact.insert(key.to_owned(), report[key].clone());
    }
    compact.insert(
        "source_object_count".to_owned(),
        json!(
            report["source_objects"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0)
        ),
    );
    let mut materials = std::collections::BTreeSet::new();
    if let Some(items) = report["source_materials"].as_object() {
        for names in items.values() {
            if let Some(names) = names.as_array() {
                for name in names {
                    if let Some(name) = name.as_str().filter(|s| !s.is_empty()) {
                        materials.insert(name.to_owned());
                    }
                }
            }
        }
    }
    compact.insert("materials".to_owned(), json!(materials));
    Ok(
        json!({"job":root,"mesh":record["mesh"],"report":compact,"report_file":record["report"],"record":art(&directory.join("record.json"))?,"next":next}),
    )
}

fn escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

pub fn gallery(job: &Path) -> Result<Value, SceneFailure> {
    let (root, mut data) = load(job)?;
    let mut render_groups = Vec::new();
    let mut exports = Vec::new();
    for value in data["attempts"]
        .as_array()
        .ok_or_else(|| fail("invalid_scene_job", "Scene attempts must be an array", 2))?
    {
        let name = value.as_str().unwrap_or("");
        let path = root.join("attempts").join(name).join("record.json");
        if !path.is_file() {
            continue;
        }
        let record = read(&path)?;
        if record["renders"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            render_groups.push((name.to_owned(), record["renders"].clone()));
        }
        if record.get("mesh").is_some() {
            exports.push((name.to_owned(), record));
        }
    }
    if render_groups.is_empty() {
        return Err(fail(
            "missing_renders",
            "Render at least one view before building a gallery.",
            2,
        ));
    }
    let mut cards = String::new();
    let mut image_count = 0usize;
    for (name, renders) in &render_groups {
        for shot in renders
            .as_array()
            .ok_or_else(|| fail("invalid_scene_job", "Render list is invalid", 2))?
        {
            let image = verified(&shot["image"])?;
            let relative = image
                .strip_prefix(&root)
                .map_err(|_| fail("artifact_changed", "Render image escaped the scene job", 5))?
                .to_string_lossy();
            let shot_name = shot["name"].as_str().unwrap_or("");
            let sha = shot["image"]["sha256"].as_str().unwrap_or("");
            cards.push_str(&format!("<figure><img src=\"../../{}\" alt=\"{}\" loading=\"lazy\"><figcaption><strong>{}</strong><span>{}</span><small>Editable scene render · {}</small></figcaption></figure>",escaped(&relative),escaped(shot_name),escaped(shot_name),escaped(name),escaped(&sha[..sha.len().min(12)])));
            image_count += 1;
        }
    }
    let mut links = String::new();
    for (name, record) in &exports {
        let mesh = verified(&record["mesh"])?;
        let relative = mesh
            .strip_prefix(&root)
            .map_err(|_| fail("artifact_changed", "Export escaped the scene job", 5))?
            .to_string_lossy();
        let report = read(&verified(&record["report"])?)?;
        let current = record["scene"]["sha256"] == data["current"]["sha256"];
        links.push_str(&format!(
            "<li><a href=\"../../{}\">{} STL</a> · {} · topology pass: {}</li>",
            escaped(&relative),
            escaped(name),
            if current {
                "current revision"
            } else {
                "older revision"
            },
            if report["geometry_gate_passed"] == true {
                "true"
            } else {
                "false"
            }
        ));
    }
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>3dp scene review</title><style>body{{margin:0;background:#eeeae4;color:#252522;font:16px system-ui,sans-serif}}header{{padding:2rem max(1rem,5vw);background:#202526;color:#f5f1e9}}h1{{font:clamp(2rem,5vw,4rem) Georgia,serif;margin:.2rem 0}}header p{{max-width:55rem;line-height:1.5}}main{{padding:2rem max(1rem,5vw)}}.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,32rem),1fr));gap:1.4rem}}figure{{margin:0;background:white;box-shadow:0 4px 18px #0002}}img{{width:100%;height:auto;display:block}}figcaption{{padding:1rem;display:flex;gap:.6rem;flex-wrap:wrap;align-items:baseline}}figcaption span,small{{color:#606765}}small{{display:block;width:100%}}a{{color:#174e68}}</style>\n<header><p>3dp / scene review</p><h1>Editable artwork</h1><p>These images are Blender renders of the named revisions. They do not show the sliced deposition surface or prove printability. Inspect the exact STL and slice evidence separately.</p></header><main><div class=\"grid\">{cards}</div><h2>Manufacturing derivatives</h2><ul>{links}</ul></main></html>"
    );
    let directory = attempt(&root, &mut data, "gallery")?;
    let output = directory.join("index.html");
    fs::write(&output, page).map_err(io)?;
    write_json(&directory.join("record.json"),&json!({"action":"gallery","page":art(&output)?,"render_attempts":render_groups.iter().map(|(n,_)|n).collect::<Vec<_>>(),"export_attempts":exports.iter().map(|(n,_)|n).collect::<Vec<_>>()})).map_err(io)?;
    publish(&root, &data)?;
    Ok(json!({"job":root,"page":art(&output)?,"images":image_count,"exports":exports.len()}))
}

fn construction_error(message: impl Into<String>) -> SceneFailure {
    fail("invalid_request", message, 2)
}

fn construction_numbers(value: &Value, count: usize, minimum: f64, maximum: f64) -> bool {
    value.as_array().is_some_and(|items| {
        items.len() == count
            && items.iter().all(|item| {
                item.as_f64()
                    .is_some_and(|n| n.is_finite() && n >= minimum && n <= maximum)
            })
    })
}

fn construction_budget(request: &Value) -> Result<(u64, f64), SceneFailure> {
    let budget = request["budgets"]
        .as_object()
        .ok_or_else(|| construction_error("Construction needs explicit budgets."))?;
    for (key, max) in [
        ("max_contact_pairs", 100_000),
        ("max_output_faces", 2_000_000),
        ("samples_per_object", 10_000),
        ("timeout_s", 900),
    ] {
        if !budget
            .get(key)
            .and_then(Value::as_u64)
            .is_some_and(|n| n >= 1 && n <= max)
        {
            return Err(construction_error(format!(
                "Invalid construction budget {key}"
            )));
        }
    }
    for key in [
        "contact_tolerance_mm",
        "max_surface_deviation_mm",
        "max_protected_deviation_mm",
        "max_bounds_error_mm",
    ] {
        if !budget
            .get(key)
            .and_then(Value::as_f64)
            .is_some_and(|n| n.is_finite() && (0.0..=1000.0).contains(&n))
        {
            return Err(construction_error(format!(
                "Invalid construction budget {key}"
            )));
        }
    }
    let memory = budget
        .get("memory_gib")
        .and_then(|v| v.as_u64().filter(|n| (1..=12).contains(n)))
        .unwrap_or(3);
    if budget.get("memory_gib").is_some() && budget["memory_gib"].as_u64() != Some(memory) {
        return Err(construction_error(
            "memory_gib must be an integer in [1,12].",
        ));
    }
    Ok((budget["timeout_s"].as_u64().unwrap(), memory as f64))
}

/// Build a bounded, independently checked derivative without advancing the editable scene.
pub fn construct(job: &Path, recipe: &Path) -> Result<Value, SceneFailure> {
    let (root, mut data) = load(job)?;
    let source = verified(&data["current"])?;
    let recipe_path = recipe
        .canonicalize()
        .map_err(|error| construction_error(format!("Cannot read construction recipe: {error}")))?;
    let mut request = read(&recipe_path)?;
    if request["schema"] != "3dp/scene-construction/1" {
        return Err(construction_error("Expected 3dp/scene-construction/1"));
    }
    let allowed: HashSet<&str> = [
        "schema",
        "feature",
        "objects",
        "substrate",
        "materials",
        "material_order",
        "source_material_map",
        "required_materials",
        "protected_objects",
        "translations_mm",
        "protected_regions",
        "component_cleanup",
        "precision_cleanup",
        "opposed_pair_cleanup",
        "material_volume_policy",
        "union_batch_size",
        "union_batch_faces",
        "contact_report_mode",
        "triangulation",
        "delivery_format",
        "budgets",
        "label",
        "monochrome_filament",
    ]
    .into_iter()
    .collect();
    if let Some(key) = request
        .as_object()
        .unwrap()
        .keys()
        .find(|key| !allowed.contains(key.as_str()))
    {
        return Err(construction_error(format!(
            "Unknown construction field {key}"
        )));
    }
    let mut names = selected(&data, &request)?;
    if let Some(substrate) = request.get("substrate").filter(|v| !v.is_null()) {
        let name = substrate
            .as_str()
            .ok_or_else(|| construction_error("Substrate must be an exact object name."))?;
        if names.contains(&name.to_owned()) {
            return Err(construction_error(
                "Substrate duplicates a selected object.",
            ));
        }
        names.push(name.to_owned());
    }
    if names.len() > 1024 {
        return Err(construction_error(
            "Construction is bounded to 1024 objects.",
        ));
    }
    let inventory = read(&verified(&data["latest_inventory"])?)?;
    let objects = inventory["objects"]
        .as_array()
        .ok_or_else(|| construction_error("Scene inventory has no objects."))?;
    let mut used = HashSet::new();
    for name in &names {
        let object = objects
            .iter()
            .find(|item| item["name"] == *name)
            .ok_or_else(|| {
                fail(
                    "missing_selection",
                    format!("Unknown construction object {name}"),
                    2,
                )
            })?;
        if !matches!(object["type"].as_str(), Some("MESH" | "CURVE")) {
            return Err(fail(
                "missing_selection",
                format!("{name} has no surface"),
                2,
            ));
        }
        if let Some(materials) = object["materials"].as_array() {
            if materials.is_empty() {
                used.insert("__unassigned__".to_owned());
            }
            for material in materials {
                used.insert(material.as_str().unwrap_or("__unassigned__").to_owned());
            }
        }
    }
    let mapping = request["source_material_map"]
        .as_object()
        .ok_or_else(|| construction_error("source_material_map is required."))?;
    if mapping.keys().cloned().collect::<HashSet<_>>() != used {
        return Err(construction_error(
            "source_material_map must map exactly the selected source materials.",
        ));
    }
    let order = request["material_order"]
        .as_array()
        .ok_or_else(|| construction_error("material_order is required."))?;
    let materials = request["materials"]
        .as_object()
        .ok_or_else(|| construction_error("materials is required."))?
        .clone();
    let material_ids: Vec<String> = order
        .iter()
        .map(|v| v.as_str().unwrap_or("").to_owned())
        .collect();
    if !(1..=4).contains(&order.len())
        || material_ids.iter().any(|id| id.is_empty())
        || material_ids.iter().collect::<HashSet<_>>().len() != order.len()
        || material_ids.iter().collect::<HashSet<_>>() != materials.keys().collect()
    {
        return Err(construction_error(
            "Declare 1–4 unique material IDs in materials and material_order.",
        ));
    }
    let id_pattern = regex::Regex::new(r"^[a-z][a-z0-9_.:-]{0,79}$").unwrap();
    let hex_pattern = regex::Regex::new(r"^#[0-9a-fA-F]{6}$").unwrap();
    for (id, item) in &materials {
        if !id_pattern.is_match(id)
            || !item.as_object().is_some_and(|v| v.len() == 2)
            || !item["hex"]
                .as_str()
                .is_some_and(|v| hex_pattern.is_match(v))
            || !item["filament"]
                .as_str()
                .is_some_and(|v| id_pattern.is_match(v))
        {
            return Err(construction_error(format!(
                "Invalid semantic material {id}"
            )));
        }
    }
    if mapping
        .values()
        .any(|v| !v.as_str().is_some_and(|id| materials.contains_key(id)))
    {
        return Err(construction_error(
            "Source mapping names an undeclared material.",
        ));
    }
    let required = request["required_materials"]
        .as_array()
        .ok_or_else(|| construction_error("required_materials is required."))?
        .clone();
    if required.is_empty()
        || required
            .iter()
            .any(|v| !v.as_str().is_some_and(|id| materials.contains_key(id)))
        || required.iter().collect::<HashSet<_>>().len() != required.len()
    {
        return Err(construction_error(
            "required_materials must list distinct declared materials.",
        ));
    }
    let protected = request
        .get("protected_objects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if protected.iter().any(|v| {
        !v.as_str()
            .is_some_and(|name| names.contains(&name.to_owned()))
    }) {
        return Err(construction_error(
            "protected_objects must name selected objects.",
        ));
    }
    if let Some(translations) = request.get("translations_mm") {
        let Some(translations) = translations.as_object() else {
            return Err(construction_error("translations_mm must be an object."));
        };
        for (name, vector) in translations {
            if !names.contains(name) || !construction_numbers(vector, 3, -1000.0, 1000.0) {
                return Err(construction_error(format!(
                    "Invalid millimetre translation for {name}"
                )));
            }
        }
    }
    if let Some(batch) = request.get("union_batch_size")
        && !batch.as_u64().is_some_and(|n| (2..=128).contains(&n))
    {
        return Err(construction_error("union_batch_size must be 2–128."));
    }
    if let Some(batch) = request.get("union_batch_faces")
        && !batch
            .as_u64()
            .is_some_and(|n| (1000..=2_000_000).contains(&n))
    {
        return Err(construction_error(
            "union_batch_faces must be 1000–2000000.",
        ));
    }
    if !matches!(
        request.get("contact_report_mode").and_then(Value::as_str),
        None | Some("all" | "near-only")
    ) {
        return Err(construction_error(
            "contact_report_mode must be all or near-only.",
        ));
    }
    if !matches!(
        request.get("triangulation").and_then(Value::as_str),
        None | Some("BEAUTY" | "SHORT_EDGE")
    ) || !matches!(
        request.get("delivery_format").and_then(Value::as_str),
        None | Some("stl-and-3mf" | "3mf")
    ) {
        return Err(construction_error(
            "Invalid triangulation or delivery_format.",
        ));
    }
    let (timeout, memory) = construction_budget(&request)?;
    let volume_policy = request
        .get("material_volume_policy")
        .filter(|v| !v.is_null())
        .cloned();
    let mut template_source = None;
    if let Some(policy) = &volume_policy {
        let priority = policy["priority"]
            .as_array()
            .ok_or_else(|| construction_error("Volume priority is required."))?;
        if priority.len() != material_ids.len()
            || priority
                .iter()
                .filter_map(Value::as_str)
                .collect::<HashSet<_>>()
                != material_ids.iter().map(String::as_str).collect()
        {
            return Err(construction_error(
                "Volume priority must name every material exactly once.",
            ));
        }
        for (name, limit) in [
            ("max_volume_error_mm3", 100.0),
            ("max_overlap_volume_mm3", 10.0),
            ("min_material_volume_mm3", 1000.0),
        ] {
            if !policy[name]
                .as_f64()
                .is_some_and(|v| v.is_finite() && v > 0.0 && v <= limit)
            {
                return Err(construction_error(format!(
                    "Volume policy {name} needs a positive finite limit <= {limit}."
                )));
            }
        }
        if !construction_numbers(&policy["bed_translation_mm"], 3, -1000.0, 1000.0)
            || !construction_numbers(&policy["build_volume_mm"], 3, 0.000_001, 1000.0)
        {
            return Err(construction_error(
                "Volume policy needs bounded millimetre transforms.",
            ));
        }
        if let Some(path) = policy.get("project_template_3mf").and_then(Value::as_str) {
            let path = PathBuf::from(path)
                .canonicalize()
                .map_err(|e| construction_error(e.to_string()))?;
            let expected = policy["project_template_sha256"]
                .as_str()
                .ok_or_else(|| construction_error("QIDI template SHA-256 is required."))?;
            if digest(&path).map_err(io)? != expected {
                return Err(fail(
                    "artifact_changed",
                    "QIDI project template changed.",
                    5,
                ));
            }
            crate::qidi_kernel::preflight_multipart(&path, true)
                .map_err(|e| fail(e.code, e.message, e.exit_code))?;
            let order = policy["filament_order"]
                .as_array()
                .ok_or_else(|| construction_error("filament_order is required."))?;
            if order.len() != material_ids.len()
                || order
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<HashSet<_>>()
                    != material_ids
                        .iter()
                        .map(|id| materials[id]["filament"].as_str().unwrap())
                        .collect()
            {
                return Err(construction_error(
                    "filament_order must name every spool exactly once.",
                ));
            }
            template_source = Some(path);
        } else if policy.get("project_template_sha256").is_some()
            || policy.get("filament_order").is_some()
        {
            return Err(construction_error(
                "QIDI project template, hash and filament order must be declared together.",
            ));
        }
    }
    let label = request
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("derivative");
    if !regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_-]{0,79}$")
        .unwrap()
        .is_match(label)
    {
        return Err(fail(
            "invalid_label",
            "Construction label must be simple alphanumeric.",
            2,
        ));
    }
    let mono = request
        .get("monochrome_filament")
        .and_then(Value::as_str)
        .unwrap_or_else(|| materials[&material_ids[0]]["filament"].as_str().unwrap())
        .to_owned();
    if !id_pattern.is_match(&mono) {
        return Err(construction_error("Invalid monochrome_filament."));
    }
    let label = label.to_owned();
    request["monochrome_filament"] = json!(mono);
    request["objects"] = json!(names);
    request.as_object_mut().unwrap().remove("feature");
    request.as_object_mut().unwrap().remove("substrate");
    let directory = attempt(&root, &mut data, "construct")?;
    let recipe_copy = directory.join("recipe.json");
    write_json(&recipe_copy, &request).map_err(io)?;
    let template_copy = if let Some(source) = template_source.as_ref() {
        let target = directory.join("project-template.3mf");
        fs::copy(source, &target).map_err(io)?;
        if digest(&target).map_err(io)?
            != volume_policy.as_ref().unwrap()["project_template_sha256"]
        {
            return Err(fail(
                "input_changed",
                "QIDI project template changed while copying.",
                5,
            ));
        }
        Some(target)
    } else {
        None
    };
    let input = directory.join("input.blend");
    fs::copy(&source, &input).map_err(io)?;
    if digest(&input).map_err(io)? != data["current"]["sha256"] {
        return Err(fail(
            "input_changed",
            "Editable scene changed while copying for construction.",
            5,
        ));
    }
    let output = directory.join(format!("{label}.blend"));
    let stl = directory.join(format!("{label}.stl"));
    let painted = directory.join(format!("{label}.3mf"));
    let mono_painted = directory.join(format!("{label}-one-colour.3mf"));
    let registry = directory.join("regions.json");
    let mono_registry = directory.join("mono-regions.json");
    let report_file = directory.join("construction-report.json");
    let contact = directory.join("contact-report.json");
    let material_source_audit = directory.join("material-source-audit.json");
    let spec = json!({"action":"construct","blend":input,"request":request,
        "output_blend":output,"output_stl":stl,"output_3mf":painted,
        "output_mono_3mf":mono_painted,"registry":registry,"mono_registry":mono_registry,
        "report":report_file,"contact_report":contact,"material_source_audit":material_source_audit,
        "source_sha256":data["current"]["sha256"],"volume_directory":directory.join("volumes")});
    let (result, execution) = worker(&directory, &spec, timeout)?;
    verified(&data["current"])?;
    for path in [
        &output,
        &stl,
        &painted,
        &mono_painted,
        &registry,
        &mono_registry,
        &report_file,
    ] {
        if !path.is_file() {
            return Err(fail(
                "missing_output",
                format!("Construction did not write {}", path.display()),
                4,
            ));
        }
    }
    let report = result.get("construction").ok_or_else(|| {
        fail(
            "missing_output",
            "Worker returned no construction report.",
            4,
        )
    })?;
    let region_ids: Vec<String> = material_ids
        .iter()
        .map(|id| format!("palette:{id}"))
        .collect();
    let expected_spools: Map<String, Value> = material_ids
        .iter()
        .map(|id| (format!("palette:{id}"), materials[id]["filament"].clone()))
        .collect();
    let manifest = json!({"schema":"3dp/construction-material/1","source_blend":data["current"],
        "derivative_blend":art(&output)?,"export_3mf":art(&painted)?,"registry":art(&registry)?,
        "required_materials":required,"required_regions":required.iter().map(|id|format!("palette:{}",id.as_str().unwrap())).collect::<Vec<_>>(),
        "expected_spool_mapping":expected_spools,"semantics":"surface-shell"});
    let check = crate::construction_material::verify(&manifest)
        .map_err(|error| fail(error.code, error.message, error.exit_code))?;
    let mono_mapping: Map<String, Value> = region_ids
        .iter()
        .map(|id| (id.clone(), json!(mono)))
        .collect();
    let mut mono_manifest = manifest.clone();
    mono_manifest["export_3mf"] = art(&mono_painted)?;
    mono_manifest["registry"] = art(&mono_registry)?;
    mono_manifest["expected_spool_mapping"] = json!(mono_mapping);
    let mono_check = crate::construction_material::verify(&mono_manifest)
        .map_err(|error| fail(error.code, error.message, error.exit_code))?;
    write_json(&directory.join("material-manifest.json"), &manifest).map_err(io)?;
    write_json(&directory.join("material-check.json"), &check).map_err(io)?;
    write_json(
        &directory.join("mono-material-manifest.json"),
        &mono_manifest,
    )
    .map_err(io)?;
    write_json(&directory.join("mono-material-check.json"), &mono_check).map_err(io)?;
    let mut record = json!({"action":"construct","scene":data["current"],"recipe":art(&recipe_copy)?,
        "input_copy":art(&input)?,"derivative":art(&output)?,"mesh":art(&stl)?,
        "painted":art(&painted)?,"registry":art(&registry)?,"monochrome":art(&mono_painted)?,
        "mono_registry":art(&mono_registry)?,"report":art(&report_file)?,
        "material_manifest":art(&directory.join("material-manifest.json"))?,
        "material_check":art(&directory.join("material-check.json"))?,
        "mono_material_manifest":art(&directory.join("mono-material-manifest.json"))?,
        "mono_material_check":art(&directory.join("mono-material-check.json"))?,"execution":execution});
    if contact.is_file() {
        record["contact_report"] = art(&contact)?;
    }
    if material_source_audit.is_file() {
        record["material_source_audit"] = art(&material_source_audit)?;
    }
    if let Some(policy) = volume_policy.as_ref() {
        let volume_report = &report["material_volumes"];
        let parts = volume_report["parts"]
            .as_array()
            .filter(|v| v.len() == material_ids.len())
            .ok_or_else(|| {
                fail(
                    "missing_output",
                    "Construction did not report every material volume.",
                    4,
                )
            })?;
        let volume_directory = directory.join("volumes").canonicalize().map_err(io)?;
        let mut checked = Vec::new();
        for part in parts {
            let path = PathBuf::from(
                part["path"]
                    .as_str()
                    .ok_or_else(|| fail("missing_output", "Volume archive path missing.", 4))?,
            )
            .canonicalize()
            .map_err(io)?;
            let stl_path = PathBuf::from(
                part["stl_path"]
                    .as_str()
                    .ok_or_else(|| fail("missing_output", "Volume STL path missing.", 4))?,
            )
            .canonicalize()
            .map_err(io)?;
            if path.parent() != Some(volume_directory.as_path())
                || stl_path.parent() != Some(volume_directory.as_path())
                || digest(&path).map_err(io)? != part["sha256"]
                || digest(&stl_path).map_err(io)? != part["stl_sha256"]
            {
                return Err(fail(
                    "artifact_changed",
                    "Material volume path or hash changed.",
                    5,
                ));
            }
            checked.push(
                json!({"material":part["material"],"filament":part["filament"],
                "model":art(&stl_path)?,"archive_3mf":art(&path)?,"volume_mm3":part["volume_mm3"]}),
            );
        }
        let manifest = json!({"schema":"3dp/material-volume-handoff/1","source":data["current"],
            "derivative":art(&output)?,"construction_report":art(&report_file)?,
            "semantics":"closed priority-owned volumes","priority":policy["priority"],
            "bed_translation_mm":policy["bed_translation_mm"],"build_volume_mm":policy["build_volume_mm"],
            "parts":checked,"volume_error_mm3":volume_report["volume_error_mm3"],"overlap":volume_report["overlap"]});
        write_json(&directory.join("volume-manifest.json"), &manifest).map_err(io)?;
        record["volume_manifest"] = art(&directory.join("volume-manifest.json"))?;
        if let Some(template) = template_copy.as_ref() {
            let filament_order: Vec<String> = policy["filament_order"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            let project = crate::construction_material::package_volumes(
                &manifest,
                template,
                &directory.join(format!("{label}-volume-project.3mf")),
                &filament_order,
            )
            .map_err(|e| fail(e.code, e.message, e.exit_code))?;
            write_json(&directory.join("volume-project-report.json"), &project).map_err(io)?;
            record["volume_project"] = project["project"].clone();
            record["volume_project_report"] = art(&directory.join("volume-project-report.json"))?;
        }
    }
    write_json(&directory.join("record.json"), &record).map_err(io)?;
    let _ = memory; // The worker receives the checked budget from the request.
    Ok(
        json!({"job":root,"derivative":record["derivative"],"mesh":record["mesh"],
        "painted":record["painted"],"monochrome":record["monochrome"],"report":report,
        "report_file":record["report"],"material_check":check,"monochrome_material_check":mono_check,
        "volume_manifest":record.get("volume_manifest"),"volume_project":record.get("volume_project"),
        "volume_project_report":record.get("volume_project_report"),
        "record":art(&directory.join("record.json"))?}),
    )
}
