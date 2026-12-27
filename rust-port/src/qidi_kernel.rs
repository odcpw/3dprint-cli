//! Direct bounded QIDI Studio invocation for an offline artwork slice.

use crate::engine;
use quick_xml::{Reader, events::Event};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;

#[derive(Debug)]
pub struct QidiFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl QidiFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

fn path(value: &Value, name: &str) -> Result<String, QidiFailure> {
    let path = value
        .as_str()
        .ok_or_else(|| QidiFailure::new("invalid_input", format!("Missing {name} path"), 2))?;
    if !Path::new(path).is_file() {
        return Err(QidiFailure::new(
            "missing_input",
            format!("missing: {path}"),
            3,
        ));
    }
    Ok(path.to_owned())
}

/// QIDI imports component projects before applying CLI profile overrides. Reject a
/// project without its saved printer identity while keeping painted single meshes valid.
pub fn preflight_multipart(
    source: &Path,
    require_project: bool,
) -> Result<Option<Value>, QidiFailure> {
    let file = fs::File::open(source)
        .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?;
    let mut model = String::new();
    archive
        .by_name("3D/3dmodel.model")
        .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?
        .read_to_string(&mut model)
        .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?;
    let mut reader = Reader::from_str(&model);
    let mut multipart = false;
    loop {
        match reader
            .read_event()
            .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?
        {
            Event::Start(item) | Event::Empty(item)
                if item.local_name().as_ref() == b"component" =>
            {
                multipart = true
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !multipart && !require_project {
        return Ok(None);
    }
    let mut settings = String::new();
    archive.by_name("Metadata/project_settings.config")
        .map_err(|_| QidiFailure::new("qidi_project_metadata", "Multipart QIDI 3MF is missing Metadata/project_settings.config; export a QIDI project with printer_settings_id.", 2))?
        .read_to_string(&mut settings)
        .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?;
    let settings: Value = serde_json::from_str(&settings)
        .map_err(|error| QidiFailure::new("qidi_project_metadata", error.to_string(), 2))?;
    let preset = settings["printer_settings_id"].as_str().filter(|value| !value.trim().is_empty())
        .ok_or_else(|| QidiFailure::new("qidi_project_metadata", "Multipart QIDI 3MF project_settings.config needs a nonempty printer_settings_id; --load-settings cannot provide this early import field.", 2))?;
    Ok(Some(
        serde_json::json!({"printer_settings_id":preset,"multipart":multipart}),
    ))
}

pub fn run(source: &Path, out: &Path, inputs: &Value) -> Result<Value, QidiFailure> {
    if !source.is_file() {
        return Err(QidiFailure::new(
            "missing_input",
            format!("missing: {}", source.display()),
            3,
        ));
    }
    if source
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("3mf"))
    {
        preflight_multipart(source, false)?;
    }
    let executable = path(&inputs["environment"]["QIDI_STUDIO"], "QIDI Studio")?;
    let profiles = inputs["profiles"]
        .as_array()
        .filter(|items| items.len() >= 3)
        .ok_or_else(|| {
            QidiFailure::new(
                "invalid_input",
                "Expected machine, process and filament profiles",
                2,
            )
        })?;
    let machine = path(&profiles[0]["path"], "machine profile")?;
    let process = path(&profiles[1]["path"], "process profile")?;
    let filaments = profiles[2..]
        .iter()
        .map(|item| path(&item["path"], "filament profile"))
        .collect::<Result<Vec<_>, _>>()?;
    if filaments.iter().any(|item| item.contains(';'))
        || machine.contains(';')
        || process.contains(';')
    {
        return Err(QidiFailure::new(
            "profile_path",
            "Profile paths cannot contain semicolons.",
            2,
        ));
    }
    if out.exists() {
        return Err(QidiFailure::new(
            "output_exists",
            format!(
                "Choose a new output directory; refusing to reuse {}",
                out.display()
            ),
            5,
        ));
    }
    fs::create_dir(out).map_err(|error| QidiFailure::new("os_error", error.to_string(), 2))?;
    fs::create_dir(out.join("slicedata"))
        .map_err(|error| QidiFailure::new("os_error", error.to_string(), 2))?;
    let stem = source
        .file_stem()
        .ok_or_else(|| QidiFailure::new("invalid_input", "Slice source has no stem", 2))?
        .to_string_lossy();
    let export = format!("{stem}.3mf");
    let mut argv = vec![
        executable,
        "--load-settings".to_owned(),
        format!("{machine};{process}"),
        "--load-filaments".to_owned(),
        filaments.join(";"),
    ];
    if filaments.len() > 1 {
        argv.push("--has-filament-switcher".to_owned());
    }
    let ids = inputs["environment"]["FILAMENT_IDS"].as_str().unwrap_or("");
    if !ids.is_empty() {
        argv.extend(["--load-filament-ids".to_owned(), ids.to_owned()]);
    }
    if inputs["environment"]["ENSURE_ON_BED"].as_str() == Some("1") {
        argv.push("--ensure-on-bed".to_owned());
    }
    let arrange = inputs["environment"]["ARRANGE"].as_str().unwrap_or("1");
    argv.extend([
        "--arrange".to_owned(),
        arrange.to_owned(),
        "--slice".to_owned(),
        "0".to_owned(),
        "--skip-useless-pick".to_owned(),
        "--export-slicedata".to_owned(),
        "slicedata".to_owned(),
        "--export-3mf".to_owned(),
        export.clone(),
        "--outputdir".to_owned(),
        out.display().to_string(),
        source.display().to_string(),
    ]);
    let execution = engine::run_engine(&argv, out, "slicer", 300, 4.0)
        .map_err(|error| QidiFailure::new(error.code, error.message, error.exit_code))?;
    if execution["exit_code"] != 0 {
        return Err(QidiFailure::new(
            "slicer_failed",
            format!(
                "Slicer exited {}; see {}",
                execution["exit_code"],
                out.join("slicer.log").display()
            ),
            4,
        ));
    }
    let result_path = out.join("result.json");
    let bytes = fs::read(&result_path).map_err(|_| {
        QidiFailure::new(
            "missing_result",
            format!("No result.json; see {}", out.join("slicer.log").display()),
            4,
        )
    })?;
    let result: Value = serde_json::from_slice(&bytes).map_err(|_| {
        QidiFailure::new(
            "invalid_result",
            format!("Slicer report is invalid: {}", result_path.display()),
            4,
        )
    })?;
    let plates = result["sliced_plates"]
        .as_array()
        .filter(|items| !items.is_empty());
    if result["return_code"] != 0 || plates.is_none() {
        return Err(QidiFailure::new(
            "invalid_result",
            format!(
                "Slicer report is invalid or reports failure: {}",
                result_path.display()
            ),
            4,
        ));
    }
    for item in [out.join("plate_1.gcode"), out.join(&export)] {
        if !item
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            return Err(QidiFailure::new(
                "missing_artifact",
                format!("Missing or empty artifact: {}", item.display()),
                4,
            ));
        }
    }
    let used = plates
        .unwrap()
        .iter()
        .filter_map(|plate| plate["filaments"].as_array())
        .flatten()
        .filter(|filament| {
            filament["total_used_g"]
                .as_f64()
                .is_some_and(|used| used > 0.0)
        })
        .filter_map(|filament| filament["id"].as_i64())
        .collect::<HashSet<_>>()
        .len();
    if used != filaments.len() {
        return Err(QidiFailure::new(
            "filament_mismatch",
            format!(
                "Expected {} used filaments, found {used}; inspect {}",
                filaments.len(),
                result_path.display()
            ),
            1,
        ));
    }
    Ok(result)
}
