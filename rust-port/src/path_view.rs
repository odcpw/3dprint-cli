//! Bounded offline layer assets for nominal model and support deposition paths.

use crate::evidence::{artifact, digest};
use crate::foundation;
use crate::readiness;
use crate::toolpaths::{Parser, is_model_role};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct PathViewFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl PathViewFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

#[derive(Deserialize)]
struct Policy {
    max_segments: usize,
    max_layer_segments: usize,
    max_output_bytes: usize,
    max_lines: usize,
    timeout_s: u64,
}

#[derive(Default)]
pub struct Options {
    pub gcode: PathBuf,
    pub output: PathBuf,
    pub after: Option<PathBuf>,
    pub report: Option<PathBuf>,
    pub after_report: Option<PathBuf>,
}

fn read_json(path: &Path) -> Result<Value, PathViewFailure> {
    let bytes = fs::read(path).map_err(|error| {
        PathViewFailure::new(
            "missing_file",
            format!("Cannot read {}: {error}", path.display()),
            2,
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        PathViewFailure::new(
            "invalid_input",
            format!("{} is not JSON: {error}", path.display()),
            2,
        )
    })
}

fn support(role: &str) -> bool {
    matches!(role, "Support" | "Support interface" | "Support transition")
}

fn resolved_gcode(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join("plate_1.gcode")
    } else {
        path.to_path_buf()
    }
}

fn save_layer(
    assets: &Path,
    prefix: usize,
    current: Option<usize>,
    paths: &mut Vec<Value>,
    index: &mut Vec<Value>,
    size: &mut usize,
    policy: &Policy,
) -> Result<(), PathViewFailure> {
    if paths.is_empty() {
        return Ok(());
    }
    let name = format!("{prefix}-{:05}.json", current.unwrap_or(0));
    let data = serde_json::to_vec(paths)
        .map_err(|error| PathViewFailure::new("viewer_budget", error.to_string(), 1))?;
    *size += data.len();
    if *size > policy.max_output_bytes {
        return Err(PathViewFailure::new(
            "viewer_budget",
            "Layer assets exceed output budget; no complete viewer published",
            1,
        ));
    }
    let path = assets.join(&name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| {
            PathViewFailure::new(
                "output_exists",
                format!("Cannot create {}: {error}", path.display()),
                5,
            )
        })?;
    file.write_all(&data)
        .map_err(|error| PathViewFailure::new("invalid_input", error.to_string(), 2))?;
    let z = paths
        .iter()
        .filter_map(|path| path[5].as_f64())
        .fold(f64::NEG_INFINITY, f64::max);
    index.push(json!({"layer":current,"z_mm":z,"paths":paths.len(),"url":format!("{}/{}",assets.file_name().unwrap().to_string_lossy(),name)}));
    paths.clear();
    Ok(())
}

fn layers(
    gcode: &Path,
    assets: &Path,
    prefix: usize,
    policy: &Policy,
) -> Result<Value, PathViewFailure> {
    let mut parser = Parser::new(1.0, 0.01, policy.max_lines)
        .map_err(|error| PathViewFailure::new("viewer_budget", error, 1))?;
    let mut current = None;
    let mut paths = Vec::new();
    let mut index = Vec::new();
    let mut count = 0;
    let mut size = 0;
    let start = Instant::now();
    let source = artifact(gcode)
        .map_err(|error| PathViewFailure::new("missing_file", error.to_string(), 2))?;
    let mut file = BufReader::new(
        File::open(gcode)
            .map_err(|error| PathViewFailure::new("missing_file", error.to_string(), 2))?,
    );
    let mut raw = Vec::new();
    let mut line = 0;
    loop {
        raw.clear();
        let read = file
            .read_until(b'\n', &mut raw)
            .map_err(|error| PathViewFailure::new("invalid_input", error.to_string(), 2))?;
        if read == 0 {
            break;
        }
        line += 1;
        let text = String::from_utf8_lossy(&raw);
        for segment in parser
            .consume(line, &text)
            .map_err(|error| PathViewFailure::new("viewer_budget", error, 1))?
        {
            if !is_model_role(&segment.role) && !support(&segment.role) {
                continue;
            }
            if current != Some(segment.layer) {
                save_layer(
                    assets, prefix, current, &mut paths, &mut index, &mut size, policy,
                )?;
                current = Some(segment.layer);
            }
            paths.push(json!([
                segment.start[0],
                segment.start[1],
                segment.start[2],
                segment.end[0],
                segment.end[1],
                segment.end[2],
                segment.line,
                i32::from(support(&segment.role))
            ]));
            count += 1;
            if count > policy.max_segments || paths.len() > policy.max_layer_segments {
                return Err(PathViewFailure::new(
                    "viewer_budget",
                    "Path budget exceeded; no complete viewer published",
                    1,
                ));
            }
            if count % 2048 == 0 && start.elapsed() > Duration::from_secs(policy.timeout_s) {
                return Err(PathViewFailure::new(
                    "viewer_budget",
                    "Viewer time budget exceeded; no complete viewer published",
                    1,
                ));
            }
        }
    }
    save_layer(
        assets, prefix, current, &mut paths, &mut index, &mut size, policy,
    )?;
    let after = digest(gcode)
        .map_err(|error| PathViewFailure::new("artifact_changed", error.to_string(), 5))?;
    if after != source.sha256 {
        return Err(PathViewFailure::new(
            "artifact_changed",
            "G-code changed during viewer export",
            5,
        ));
    }
    if index.is_empty() {
        return Err(PathViewFailure::new(
            "viewer_empty",
            "No model or support paths",
            2,
        ));
    }
    Ok(
        json!({"name":format!("{}/{}",gcode.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy(),gcode.file_name().unwrap_or_default().to_string_lossy()),
        "gcode":source,"layers":index,"paths":count,"output_bytes":size,"complete":parser.issue_count==0,"issues":parser.issues}),
    )
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn python_json_spacing(compact: &str) -> String {
    let mut spaced = String::with_capacity(compact.len() + 128);
    let mut quoted = false;
    let mut escaped = false;
    for ch in compact.chars() {
        if quoted {
            spaced.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
        } else {
            spaced.push(ch);
            if ch == '"' {
                quoted = true;
            } else if ch == ',' || ch == ':' {
                spaced.push(' ');
            }
        }
    }
    spaced
}

pub fn build(options: &Options, root: &Path) -> Result<Value, PathViewFailure> {
    let output = if options.output.is_absolute() {
        options.output.clone()
    } else {
        std::env::current_dir()
            .map_err(|e| PathViewFailure::new("invalid_input", e.to_string(), 2))?
            .join(&options.output)
    };
    let bundle = root.join("viewer/paths-viewer.js");
    if output.exists() {
        return Err(PathViewFailure::new(
            "output_exists",
            format!("{} already exists", output.display()),
            5,
        ));
    }
    if !bundle.is_file() {
        return Err(PathViewFailure::new(
            "viewer_build",
            "Build the viewer bundle in viewer/",
            3,
        ));
    }
    let policy_path = root.join("profiles/thresholds-default.toml");
    let policy_text = fs::read_to_string(&policy_path)
        .map_err(|e| PathViewFailure::new("environment_unavailable", e.to_string(), 3))?;
    let table: toml::Value = toml::from_str(&policy_text)
        .map_err(|e| PathViewFailure::new("invalid_input", e.to_string(), 2))?;
    let policy: Policy = table
        .get("path_view")
        .ok_or_else(|| {
            PathViewFailure::new("environment_unavailable", "Missing path_view policy", 3)
        })?
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| PathViewFailure::new("invalid_input", e.to_string(), 2))?;
    let assets = output.with_file_name(format!(
        "{}-assets",
        output.file_stem().unwrap_or_default().to_string_lossy()
    ));
    fs::create_dir(&assets).map_err(|e| {
        PathViewFailure::new(
            "output_exists",
            format!("Cannot create {}: {e}", assets.display()),
            5,
        )
    })?;
    let mut models = Vec::new();
    let inputs = std::iter::once((&options.gcode, options.report.as_ref())).chain(
        options
            .after
            .as_ref()
            .map(|path| (path, options.after_report.as_ref())),
    );
    for (index, (code, report_path)) in inputs.enumerate() {
        let code = resolved_gcode(code);
        let mut report = if let Some(path) = report_path {
            read_json(path)?
        } else {
            let exe = std::env::current_exe()
                .map_err(|e| PathViewFailure::new("environment_unavailable", e.to_string(), 3))?;
            foundation::audit(&code, &exe, &policy_path)
                .map_err(|e| PathViewFailure::new("viewer_budget", e, 1))?
        };
        if report.get("foundation").is_some() {
            report = report["foundation"].clone();
        }
        if !readiness::coverage_current(&report, &code)
            .map_err(|e| PathViewFailure::new("artifact_changed", e, 5))?
        {
            return Err(PathViewFailure::new(
                "artifact_changed",
                "Viewer audit is stale; rerun assess support",
                5,
            ));
        }
        let mut model = layers(&code, &assets, index, &policy)?;
        if model["gcode"]["sha256"] != report["gcode"]["sha256"] {
            return Err(PathViewFailure::new(
                "artifact_changed",
                "G-code changed between audit verification and viewer export",
                5,
            ));
        }
        model["findings"] = report["findings"].clone();
        model["finding_count"] = report.get("finding_count").unwrap_or(&report["unsupported_component_count"]).clone();
        model["audit_complete"] = report["complete"].clone();
        model["audit_status"] = report["status"].clone();
        models.push(model);
    }
    let mut payload = python_json_spacing(
        &serde_json::to_string(&json!({"models":models}))
            .map_err(|e| PathViewFailure::new("invalid_input", e.to_string(), 2))?,
    );
    payload = payload.replace('<', "\\u003c");
    let mut page = String::from(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>Print path review</title><style>\n*{box-sizing:border-box}body{margin:0;background:#f4f1eb;color:#263634;font:15px system-ui}header{padding:18px 24px}h1{margin:0 0 8px;font-size:25px}button,select,input{font:inherit}select,button{padding:7px;border:1px solid #abaeaa;border-radius:5px;background:white}label{margin-right:15px}.grid{display:flex;gap:14px;padding:0 16px}.pane{flex:1;min-width:0}.controls{display:flex;flex-wrap:wrap;gap:10px;align-items:center}input[type=range]{width:100%}.note{min-height:48px;font-size:14px}canvas{display:block;width:100%;height:64vh;touch-action:none;border-radius:12px}.legend{color:#47666e;font-size:14px}.error{color:#9d342e}@media(max-width:700px){.grid{display:block}canvas{height:48vh}}\n</style><header><h1>Print path review</h1><p>Drag to rotate · scroll to zoom · double-click to frame. White: model · blue: support · red: finding · faint: preceding layers.</p>\n<label><input id=\"model\" type=\"checkbox\" checked>Model</label><label><input id=\"support\" type=\"checkbox\" checked>Supports</label><label><input id=\"previous\" type=\"checkbox\" checked>Previous 3 layers</label><label><input id=\"sync\" type=\"checkbox\" checked>Linked cameras</label></header>\n<main class=\"grid\">",
    );
    for model in &models {
        page.push_str(&format!("<section class=\"pane\"><h2>{}</h2><div class=\"controls\"><select aria-label=\"Finding\"></select><button data-frame=\"layer\">Frame layer</button><button data-frame=\"finding\">Frame finding</button></div><label>Layer <output></output><input type=\"range\" aria-label=\"Layer\" min=\"0\" step=\"1\"></label><p class=\"note\"></p><canvas aria-label=\"Rotatable print paths\"></canvas></section>",html_escape(model["name"].as_str().unwrap_or(""))));
    }
    page.push_str("</main><script id=\"path-data\" type=\"application/json\">");
    page.push_str(&payload);
    page.push_str("</script><script>");
    page.push_str(
        &fs::read_to_string(&bundle)
            .map_err(|e| PathViewFailure::new("viewer_build", e.to_string(), 3))?,
    );
    page.push_str("</script>");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output)
        .map_err(|e| PathViewFailure::new("output_exists", e.to_string(), 5))?;
    file.write_all(page.as_bytes())
        .map_err(|e| PathViewFailure::new("invalid_input", e.to_string(), 2))?;
    let sources: Vec<_> = models.iter().map(|model| model["gcode"].clone()).collect();
    Ok(
        json!({"page":artifact(&output).map_err(|e|PathViewFailure::new("invalid_input",e.to_string(),2))?,
        "sources":sources,"complete":models.iter().all(|model|model["complete"]==true),
        "viewer":artifact(&bundle).map_err(|e|PathViewFailure::new("viewer_build",e.to_string(),3))?,
        "policy":artifact(&policy_path).map_err(|e|PathViewFailure::new("environment_unavailable",e.to_string(),3))?,
        "scope":"All parsed paths retained in per-layer assets; only selected and preceding layers loaded into memory. Serve the folder on localhost to view offline. Line geometry is nominal deposition, not solid bead volume."}),
    )
}
