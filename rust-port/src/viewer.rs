//! Portable offline comparison pages for explicitly registered physical meshes.

use crate::evidence::{Artifact, artifact, verify};
use crate::repository;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ViewerFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> ViewerFailure {
    ViewerFailure {
        code,
        message: message.into(),
        exit_code,
    }
}

fn escaped_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn ascii_json(value: &str) -> String {
    let encoded = serde_json::to_string(value).expect("string JSON serialization cannot fail");
    let mut ascii = String::with_capacity(encoded.len());
    for c in encoded.chars() {
        if c.is_ascii() {
            ascii.push(c);
        } else {
            let code = c as u32;
            if code <= 0xffff {
                ascii.push_str(&format!("\\u{code:04x}"));
            } else {
                let value = code - 0x10000;
                ascii.push_str(&format!(
                    "\\u{:04x}\\u{:04x}",
                    0xd800 + (value >> 10),
                    0xdc00 + (value & 0x3ff)
                ));
            }
        }
    }
    ascii
}

pub(crate) fn glb_embedded(path: &Path) -> Result<(), ViewerFailure> {
    let mut stream = File::open(path).map_err(|e| fail("os_error", e.to_string(), 2))?;
    let mut header = [0_u8; 20];
    stream
        .read_exact(&mut header)
        .map_err(|_| fail("viewer_glb", "Truncated GLB.", 2))?;
    let fields: Vec<u32> = header
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    if fields[0] != 0x46546c67
        || fields[1] != 2
        || fields[4] != 0x4e4f534a
        || fields[3] > 8 * 1024 * 1024
    {
        return Err(fail(
            "viewer_glb",
            "Expected bounded GLB 2.0 JSON chunk.",
            2,
        ));
    }
    let mut body = vec![0_u8; fields[3] as usize];
    stream
        .read_exact(&mut body)
        .map_err(|e| fail("os_error", e.to_string(), 2))?;
    let document: Value =
        serde_json::from_slice(&body).map_err(|e| fail("invalid_json", e.to_string(), 2))?;
    for resource in document
        .get("buffers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(
            document
                .get("images")
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        )
    {
        if let Some(uri) = resource.get("uri").and_then(Value::as_str)
            && !uri.is_empty()
            && !uri.starts_with("data:")
        {
            return Err(fail(
                "viewer_external",
                "GLB must embed its buffers and images; external requests are forbidden.",
                2,
            ));
        }
    }
    Ok(())
}

const HEAD: &str = "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>";
const AFTER_TITLE: &str = "</title><style>\n*{box-sizing:border-box}body{margin:0;background:#f5f3ef;color:#262a2b;font:15px system-ui}header{padding:20px 24px}h1{margin:0 0 8px;font-size:25px}button,select{font:inherit;padding:9px;border:1px solid #bcbab5;border-radius:6px;background:white}label{margin-right:18px}.grid{display:grid;grid-template-columns:1fr 1fr;gap:12px;padding:0 16px}.pane{min-width:0;position:relative}.pane select{width:100%}.note{min-height:48px;padding:10px 2px;color:#555}canvas{width:100%;height:68vh;display:block;border-radius:12px;touch-action:none;contain:layout paint}.hide .note,.hide h1,.hide .hint{display:none}@media(max-width:650px){.grid{grid-template-columns:1fr}canvas{height:48vh}header{padding:12px}h1{font-size:20px}}\n</style><header><h1>";
const AFTER_HEADING: &str = "</h1><p class=\"hint\">Drag to rotate · scroll/pinch to zoom · right-drag to pan · double-click to frame. Models share millimetre coordinates.</p><label><input id=\"sync\" type=\"checkbox\" checked>Linked cameras</label><label><input id=\"wire\" type=\"checkbox\">Wireframe</label><button id=\"reset\">Reset view</button> <button id=\"hide\">Toggle details</button></header><main class=\"grid\"><section class=\"pane\"><select aria-label=\"Before model\"></select><div class=\"note\"></div><canvas aria-label=\"Before rotatable model\"></canvas></section><section class=\"pane\"><select aria-label=\"After model\"></select><div class=\"note\"></div><canvas aria-label=\"After rotatable model\"></canvas></section></main><script id=\"models\" type=\"application/json\">";

pub fn build(spec_path: &Path, output: &Path) -> Result<Value, ViewerFailure> {
    let data = fs::read(spec_path).map_err(|e| fail("os_error", e.to_string(), 2))?;
    let spec: Value =
        serde_json::from_slice(&data).map_err(|e| fail("invalid_json", e.to_string(), 2))?;
    let models = spec.get("models").and_then(Value::as_array);
    if spec.get("schema").and_then(Value::as_str) != Some("3dp/viewer/1")
        || models.is_none_or(|m| !(1..=24).contains(&m.len()))
    {
        return Err(fail(
            "viewer_spec",
            "Expected 3dp/viewer/1 with 1–24 models.",
            2,
        ));
    }
    let models = models.unwrap();
    let mut public = Vec::<Value>::new();
    let mut bindings = Vec::<Value>::new();
    let mut total = 0_u64;
    for model in models {
        let value = model.get("mesh").cloned().unwrap_or(Value::Null);
        let binding: Artifact = serde_json::from_value(value.clone())
            .map_err(|_| fail("invalid_input", "Each model needs a mesh artifact.", 2))?;
        let path = verify(&binding).map_err(|_| {
            fail(
                "artifact_changed",
                format!(
                    "Artifact changed or disappeared: {}",
                    binding.path.display()
                ),
                5,
            )
        })?;
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "stl" | "glb")
            || model.get("units").and_then(Value::as_str) != Some("mm")
        {
            return Err(fail(
                "viewer_frame",
                "Supply STL Z-up or GLB Y-up already in millimetres.",
                2,
            ));
        }
        if ["name", "note"].iter().any(|key| {
            model
                .get(*key)
                .and_then(Value::as_str)
                .is_none_or(|s| !(1..=2000).contains(&s.chars().count()))
        }) {
            return Err(fail(
                "viewer_label",
                "Each model requires a name and an honest status note.",
                2,
            ));
        }
        total += path
            .metadata()
            .map_err(|e| fail("os_error", e.to_string(), 2))?
            .len();
        if total > 150 * 1024 * 1024 {
            return Err(fail(
                "viewer_budget",
                "Combined meshes exceed 150 MiB; use explicit preview exports.",
                2,
            ));
        }
        if extension == "glb" {
            glb_embedded(&path)?;
        }
        public.push(json!({"name":model["name"],"note":model["note"],"format":extension}));
        bindings.push(value);
    }
    let root =
        repository::root().map_err(|error| fail(error.code, error.message, error.exit_code))?;
    let bundle = root.join("viewer/viewer.js");
    if !bundle.is_file() {
        return Err(fail(
            "viewer_build",
            "Run npm ci && npm run build in viewer/.",
            3,
        ));
    }
    if output.exists() {
        return Err(fail("os_error", output.display().to_string(), 2));
    }
    let assets = output.with_file_name(format!(
        "{}-assets",
        output.file_stem().unwrap_or_default().to_string_lossy()
    ));
    fs::create_dir(&assets).map_err(|e| fail("os_error", e.to_string(), 2))?;
    for (index, (model, binding)) in public.iter_mut().zip(&bindings).enumerate() {
        let binding: Artifact = serde_json::from_value(binding.clone()).unwrap();
        let path = verify(&binding).map_err(|_| {
            fail(
                "artifact_changed",
                format!(
                    "Artifact changed or disappeared: {}",
                    binding.path.display()
                ),
                5,
            )
        })?;
        let destination = assets.join(format!("{index}.{}", model["format"].as_str().unwrap()));
        fs::copy(path, &destination).map_err(|e| fail("os_error", e.to_string(), 2))?;
        model["url"] = json!(format!(
            "{}/{}",
            assets.file_name().unwrap().to_string_lossy(),
            destination.file_name().unwrap().to_string_lossy()
        ));
    }
    let mut payload = String::from("{\"models\": [");
    for (index, model) in public.iter().enumerate() {
        if index > 0 {
            payload.push_str(", ");
        }
        payload.push_str(&format!(
            "{{\"name\": {}, \"note\": {}, \"format\": {}, \"url\": {}}}",
            ascii_json(model["name"].as_str().unwrap()),
            ascii_json(model["note"].as_str().unwrap()),
            ascii_json(model["format"].as_str().unwrap()),
            ascii_json(model["url"].as_str().unwrap())
        ));
    }
    payload.push_str("]}");
    payload = payload.replace('<', "\\u003c");
    let title = escaped_html(
        spec.get("title")
            .and_then(Value::as_str)
            .unwrap_or("Model comparison"),
    );
    let mut page = String::new();
    page.push_str(HEAD);
    page.push_str(&title);
    page.push_str(AFTER_TITLE);
    page.push_str(&title);
    page.push_str(AFTER_HEADING);
    page.push_str(&payload);
    page.push_str("</script><script>");
    page.push_str(&fs::read_to_string(&bundle).map_err(|e| fail("os_error", e.to_string(), 2))?);
    page.push_str("</script>");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|e| fail("os_error", e.to_string(), 2))?;
    file.write_all(page.as_bytes())
        .map_err(|e| fail("os_error", e.to_string(), 2))?;
    Ok(json!({
        "page":artifact(output).map_err(|e| fail("os_error", e.to_string(), 2))?,
        "models":bindings,
        "viewer":artifact(&bundle).map_err(|e| fail("os_error", e.to_string(), 2))?,
        "scope":"Visual comparison only; no manufacturing approval inferred."
    }))
}
