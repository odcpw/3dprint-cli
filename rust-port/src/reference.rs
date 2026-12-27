//! Bounded adapter for the optional, printer-independent reference-photo backend.
use crate::{engine, machine::MachineContext, repository};
use serde_json::{Value, json};
use std::{fs, path::{Path, PathBuf}};

#[derive(Debug)]
pub struct ReferenceOptions {
    pub request: PathBuf,
    pub output: PathBuf,
    pub input: Option<PathBuf>,
    pub interpreter: Option<PathBuf>,
    pub blender: Option<PathBuf>,
    pub timeout: u64,
}
#[derive(Debug)]
pub struct ReferenceFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub output: Option<PathBuf>,
}
fn failure(code: &str, message: impl Into<String>, exit_code: i32) -> ReferenceFailure {
    ReferenceFailure { code: code.into(), message: message.into(), exit_code, output: None }
}
fn absolute(path: &Path) -> Result<PathBuf, ReferenceFailure> {
    if path.is_absolute() { Ok(path.to_path_buf()) }
    else { Ok(std::env::current_dir().map_err(|e| failure("environment_unavailable", e.to_string(), 3))?.join(path)) }
}

pub fn run(options: &ReferenceOptions) -> Result<Value, ReferenceFailure> {
    crate::private_output::check(&options.output).map_err(|e| failure("invalid_output", e.to_string(), 2))?;
    if options.timeout == 0 || options.timeout > 1800 {
        return Err(failure("invalid_input", "--timeout must be between 1 and 1800 seconds", 2));
    }
    let root = repository::root().map_err(|e| failure(e.code, e.message, e.exit_code))?;
    let worker = root.join("kernel/reference/worker.py");
    if !worker.is_file() {
        return Err(failure("environment_unavailable", format!("Reference worker missing: {}", worker.display()), 3));
    }
    let machine = MachineContext::from_process(&root);
    let interpreter = options.interpreter.clone()
        .or_else(|| std::env::var_os("THREEDP_REFERENCE_PYTHON").map(PathBuf::from))
        .or_else(|| machine.resolve("interpreters", "reference", None, false).ok().flatten())
        .or_else(|| machine.present(if cfg!(windows) { "python" } else { "python3" }))
        .ok_or_else(|| failure("environment_unavailable", "Configure a Python interpreter containing Pillow with --reference-python or pass --interpreter.", 3))?;
    if !interpreter.is_file() {
        return Err(failure("environment_unavailable", format!("Reference interpreter missing: {}", interpreter.display()), 3));
    }
    let blender = options.blender.clone()
        .or_else(|| machine.resolve("engines", "blender", None, false).ok().flatten())
        .or_else(|| machine.present("blender"));
    let scratch = std::env::temp_dir().join(format!("3dp-reference-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&scratch).map_err(|e| failure("environment_unavailable", e.to_string(), 3))?;
    let response = scratch.join("response.json");
    let mut argv = vec![
        absolute(&interpreter)?.to_string_lossy().into_owned(), worker.to_string_lossy().into_owned(),
        "--request".into(), absolute(&options.request)?.to_string_lossy().into_owned(),
        "--output".into(), absolute(&options.output)?.to_string_lossy().into_owned(),
        "--response".into(), response.to_string_lossy().into_owned(),
    ];
    if let Some(input) = &options.input { argv.extend(["--input".into(), absolute(input)?.to_string_lossy().into_owned()]); }
    if let Some(blender) = blender { argv.extend(["--blender".into(), absolute(&blender)?.to_string_lossy().into_owned()]); }
    let result = (|| {
        let execution = engine::run_engine(&argv, &scratch, "reference", options.timeout, 8.0)
            .map_err(|e| failure(e.code, e.message, e.exit_code))?;
        if execution["exit_code"] != 0 {
            let text = fs::read_to_string(scratch.join("reference.log")).unwrap_or_default();
            let tail: String = text.chars().rev().take(4000).collect::<String>().chars().rev().collect();
            return Err(failure("engine_failed", format!("Reference worker failed: {tail}"), 4));
        }
        let metadata = fs::metadata(&response).map_err(|e| failure("engine_failed", format!("Reference worker returned no response: {e}"), 4))?;
        if metadata.len() > 8 * 1024 * 1024 { return Err(failure("engine_failed", "Reference response exceeds 8 MiB", 4)); }
        let value: Value = serde_json::from_slice(&fs::read(&response).map_err(|e| failure("engine_failed", e.to_string(), 4))?)
            .map_err(|e| failure("engine_failed", format!("Invalid reference response: {e}"), 4))?;
        if value["ok"] != true {
            let mut error = failure(value["code"].as_str().unwrap_or("engine_failed"),
                value["message"].as_str().unwrap_or("Reference worker failed"),
                value["exit_code"].as_i64().unwrap_or(4) as i32);
            error.output = value["output"].as_str().map(PathBuf::from);
            return Err(error);
        }
        let payload = value.get("payload").cloned().ok_or_else(|| failure("engine_failed", "Reference worker omitted its payload", 4))?;
        Ok(payload)
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

pub fn contract() -> Value {
    json!({"request":"JSON request with action and arguments; see docs/REFERENCE.md",
        "record_schema":"3dp/reference/1", "output":"new immutable directory",
        "scope":"Image measurements and heuristics; no printer access or physical validation"})
}
