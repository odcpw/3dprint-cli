//! Build a relocatable, accepted artwork package from exact retained artifacts.

use crate::engine::{available_bytes, require_engine, run_engine};
use crate::evidence::{Artifact, artifact, verify, write_json};
use crate::{jobs, machine::MachineContext, package, recipe, repository};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct BuildFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> BuildFailure {
    BuildFailure {
        code,
        message: message.into(),
        exit_code,
    }
}
fn missing(message: impl Into<String>) -> BuildFailure {
    fail("package_input", message, 2)
}
fn io(error: impl std::fmt::Display) -> BuildFailure {
    fail("os_error", error.to_string(), 2)
}
fn read(path: &Path) -> Result<Value, BuildFailure> {
    serde_json::from_slice(&fs::read(path).map_err(io)?).map_err(io)
}
fn bound(value: &Value) -> Result<PathBuf, BuildFailure> {
    let item: Artifact = serde_json::from_value(value.clone()).map_err(io)?;
    verify(&item).map_err(|_| {
        fail(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", item.path.display()),
            5,
        )
    })
}
fn item(path: &Path) -> Result<Value, BuildFailure> {
    serde_json::to_value(artifact(path).map_err(io)?).map_err(io)
}
fn key(value: &Value) -> String {
    package::key(value)
}
fn json_artifact(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|m| m.contains_key("path") && m.contains_key("sha256"))
}

fn collect(value: &Value, found: &mut BTreeMap<String, Value>) -> Result<(), BuildFailure> {
    if json_artifact(value) {
        let compact = json!({"path":value["path"],"sha256":value["sha256"]});
        let identity = key(&compact);
        if found.contains_key(&identity) {
            return Ok(());
        }
        if found.len() >= 2048 {
            return Err(fail(
                "package_budget",
                "More than 2048 referenced artifacts.",
                2,
            ));
        }
        let path = bound(&compact)?;
        found.insert(identity, compact);
        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            if fs::metadata(&path).map_err(io)?.len() > 32 * 1024 * 1024 {
                return Err(fail("package_budget", "JSON artifact exceeds 32 MiB.", 2));
            }
            let nested = read(&path)?;
            if nested["schema"]
                .as_str()
                .is_some_and(|s| s.starts_with("3dp/"))
            {
                collect(&nested, found)?;
            }
        }
    } else if let Some(object) = value.as_object() {
        for child in object.values() {
            collect(child, found)?;
        }
    } else if let Some(array) = value.as_array() {
        for child in array {
            collect(child, found)?;
        }
    }
    Ok(())
}
fn font_permissions(intent: &Value, path: Option<&Path>) -> Result<Value, BuildFailure> {
    let fonts: Vec<Value> = intent["text"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.get("font").cloned())
        .collect();
    if fonts.is_empty() {
        return Ok(Value::Null);
    }
    let path = path.ok_or_else(|| {
        fail(
            "package_font_license",
            "Editable text requires --asset-permissions with font redistribution evidence.",
            2,
        )
    })?;
    let binding = item(path)?;
    let data = read(&bound(&binding)?)?;
    if data["schema"] != "3dp/asset-permissions/1" || !data["fonts"].is_array() {
        return Err(fail(
            "package_font_license",
            "Expected 3dp/asset-permissions/1 with fonts.",
            2,
        ));
    }
    for font in fonts {
        let permission = data["fonts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry.get("font").is_some_and(|v| key(v) == key(&font)));
        let Some(permission) = permission else {
            return Err(fail(
                "package_font_license",
                format!("Missing redistribution evidence for {}", font["path"]),
                2,
            ));
        };
        if permission["redistribute"] != true || permission["license"].is_null() {
            return Err(fail(
                "package_font_license",
                format!("Missing redistribution evidence for {}", font["path"]),
                2,
            ));
        }
        bound(&font)?;
        bound(&permission["license"])?;
    }
    Ok(binding)
}
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}
fn display(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::String(s) => s.clone(),
        _ => value.to_string(),
    }
}
fn indexed<'a>(index: &'a Map<String, Value>, artifact: &Value) -> Result<&'a str, BuildFailure> {
    index
        .get(&key(artifact))
        .and_then(|v| v["relative_path"].as_str())
        .ok_or_else(|| missing("Required artifact is absent from package index."))
}
fn write_text(path: &Path, text: &str) -> Result<(), BuildFailure> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    use std::io::Write;
    file.write_all(text.as_bytes()).map_err(io)
}

pub struct BuildOptions<'a> {
    pub root: &'a Path,
    pub spec: &'a Value,
    pub candidate: &'a Value,
    pub colours: Option<&'a Value>,
    pub sliced: Option<&'a Value>,
    pub states: &'a Value,
    pub output: &'a Path,
    pub directory: &'a Path,
    pub permissions: Option<&'a Path>,
}
pub fn build(options: &BuildOptions<'_>) -> Result<Value, BuildFailure> {
    let BuildOptions {
        root,
        spec,
        candidate,
        colours,
        sliced,
        states,
        output,
        directory,
        permissions,
    } = options;
    for scope in ["shape", "manufacturing"] {
        if states[scope]["state"] != "accepted" {
            return Err(fail(
                "package_unaccepted",
                format!("{scope} needs current acceptance."),
                2,
            ));
        }
    }
    let sliced = sliced.filter(|s| !s["recipe"].is_null()).ok_or_else(|| {
        fail(
            "package_slice",
            "A recipe-bound current slice is required.",
            2,
        )
    })?;
    let (intent, recipe_binding) = recipe::load(&bound(&sliced["recipe"])?)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let binding = serde_json::to_value(recipe_binding).map_err(io)?;
    let white = sliced["filaments"] == json!(["white"]);
    if !white && states["materials"]["state"] != "accepted" {
        return Err(fail(
            "package_unaccepted",
            "A coloured package needs current material acceptance.",
            2,
        ));
    }
    let mut accepted = BTreeMap::new();
    for scope in if white {
        vec!["shape", "manufacturing"]
    } else {
        vec!["shape", "manufacturing", "materials"]
    } {
        let decision = read(&bound(&states[scope]["decision"])?)?;
        if decision["dependencies"]["inputs"]["recipe"] != binding {
            return Err(fail(
                "package_recipe",
                format!("Acceptance does not bind this exact package recipe: {scope}"),
                2,
            ));
        }
        accepted.insert(scope, decision);
    }
    let physical = &accepted["manufacturing"]["dependencies"]["inputs"]["physical_evidence"];
    let verified =
        accepted["manufacturing"]["physically_verified"] == true && !physical.is_null() && {
            bound(physical)?;
            true
        };
    let colours = colours.ok_or_else(|| {
        fail(
            "package_design",
            "Retain an editable named-colour design even for white delivery.",
            2,
        )
    })?;
    if spec["generation"].is_null() {
        return Err(fail(
            "package_generation",
            "Image-to-print package needs original generation provenance.",
            2,
        ));
    }
    let permission = font_permissions(&intent, *permissions)?;
    let output = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir().map_err(io)?.join(output)
    };
    if output.exists() {
        return Err(fail(
            "package_exists",
            "Use a fresh package directory; prior work is never replaced.",
            5,
        ));
    }
    if !output.parent().is_some_and(Path::is_dir) {
        return Err(fail(
            "package_parent",
            "Create the parent HDD directory first.",
            2,
        ));
    }
    let repo = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let blender = MachineContext::from_process(&repo)
        .resolve("engines", "blender", None, false)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?
        .ok_or_else(|| fail("environment_unavailable", "Blender is unavailable.", 3))?;
    let source = bound(&colours["blend"])?;
    fs::create_dir(&output).map_err(io)?;
    fs::create_dir(output.join("assets")).map_err(io)?;
    fs::create_dir(output.join("editable")).map_err(io)?;
    let packed = output.join("editable/design.blend");
    let report = directory.join("editable.json");
    let argv = vec![
        blender.display().to_string(),
        "--factory-startup".to_owned(),
        "-b".to_owned(),
        "-t".to_owned(),
        "4".to_owned(),
        "--python-exit-code".to_owned(),
        "1".to_owned(),
        "--python".to_owned(),
        repo.join("kernel/blender/pack_editable.py")
            .display()
            .to_string(),
        "--".to_owned(),
        "--source".to_owned(),
        source.display().to_string(),
        "--output".to_owned(),
        packed.display().to_string(),
        "--report".to_owned(),
        report.display().to_string(),
    ];
    let execution = run_engine(&argv, directory, "pack-editable", 120, 3.0)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    require_engine(&execution, &[0]).map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let editable = read(&report)?;
    let declared: Vec<&str> = intent["text"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["font"]["sha256"].as_str())
        .collect();
    if editable["fonts"].as_array().is_some_and(|fonts| {
        fonts.iter().any(|f| {
            f["sha256"]
                .as_str()
                .is_none_or(|sha| !declared.contains(&sha))
        })
    }) {
        return Err(fail(
            "package_font_license",
            "Blend includes an undeclared font; add it and its licence before packaging.",
            2,
        ));
    }
    if intent["construction"]["kind"] == "multipart" {
        return Err(fail(
            "package_parts",
            "Separate part meshes/transforms must be declared before multipart packaging.",
            2,
        ));
    }
    let contents = json!({"recipe":binding,"generation":spec["generation"],"references":spec["references"],"candidate":candidate,"colours":colours,"slice":sliced,"decisions":states,"editable":item(&report)?,"asset_permissions":permission,"parts":[{"mesh":candidate["mesh"],"units":"mm","transform":"identity"}]});
    let mut found = BTreeMap::new();
    collect(&contents, &mut found)?;
    let total: u64 = found
        .values()
        .map(|v| bound(v).and_then(|p| fs::metadata(p).map_err(io).map(|m| m.len())))
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .sum();
    let budget = intent["budgets"]["disk_gib"]
        .as_f64()
        .ok_or_else(|| missing("Recipe disk budget missing."))?;
    if (total as f64) > budget * 1024_f64.powi(3) || available_bytes(&output).map_err(io)? < total {
        return Err(fail(
            "package_budget",
            "Package exceeds recipe disk budget or available space.",
            3,
        ));
    }
    let mut index = Map::new();
    for (identity, reference) in found {
        let source = bound(&reference)?;
        let destination = if source == packed {
            source.clone()
        } else {
            output.join("assets").join(format!(
                "{}-{}",
                &identity[..16],
                source.file_name().unwrap().to_string_lossy()
            ))
        };
        if source != destination {
            fs::copy(&source, &destination).map_err(io)?;
        }
        let relative = destination
            .strip_prefix(&output)
            .map_err(io)?
            .to_string_lossy()
            .replace('\\', "/");
        index.insert(identity,json!({"source":reference,"relative_path":relative,"sha256":reference["sha256"],"bytes":fs::metadata(&destination).map_err(io)?.len()}));
    }
    let scope = format!(
        "Offline reviewed {} package; {}",
        if white { "white" } else { "coloured" },
        if verified {
            "physical print verified by a measured part."
        } else {
            "physical print unverified."
        }
    );
    let mut manifest = json!({"schema":"3dp/package/1","complete":true,"scope":scope,"physically_verified":verified,"contents":contents,"artifacts":index,"source_job":root.display().to_string(),"appearance_scope":states.as_object().into_iter().flat_map(|m|m.iter()).map(|(k,v)|(k.clone(),v["state"].clone())).collect::<Map<String,Value>>()});
    let lines=vec!["QIDI Q2 offline print package".to_owned(),scope.clone(),"Open the indexed QIDI 3MF in QIDI Studio to inspect placement/supports before printing.".to_owned(),if verified{"This tool contacted no printer. The manufacturing acceptance cites a measured printed part; printer calibration and material strength remain unverified.".to_owned()}else{"No printer was contacted. Physical strength, finish and printer calibration remain unverified.".to_owned()},format!("Filaments in tool order: {}",sliced["filaments"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),format!("Nozzle mm: {}",display(&sliced["nozzle_mm"])),format!("Requested height mm: {}",display(&intent["size"]["height_mm"])),format!("Estimated seconds: {}",display(&sliced["print_time_s"])),format!("Estimated total grams: {}",display(&sliced["filament_g"])),format!("Slicer warnings: {}",display(&sliced["warnings"])),format!("Design material review: {}",states["materials"]["state"].as_str().unwrap_or("unchecked")),"Original provenance retains historical absolute paths. Use manifest.json artifact index to resolve them here.".to_owned()];
    write_text(&output.join("PRINT.txt"), &(lines.join("\n") + "\n"))?;
    let index = manifest["artifacts"].as_object().unwrap();
    let mut linked = vec![
        ("QIDI project", sliced["project"].clone()),
        ("G-code", sliced["gcode"].clone()),
        ("Editable design", editable["output"].clone()),
    ];
    if let Some(lettering) = candidate["text_source"]["editable"].as_object() {
        linked.push(("Editable lettering", Value::Object(lettering.clone())));
    }
    let mut links = String::new();
    for (label, reference) in linked {
        links.push_str(&format!(
            "<li><a href=\"{}\">{label}</a></li>",
            escape(indexed(index, &reference)?)
        ));
    }
    let mut panels = String::new();
    for (name, state) in states.as_object().into_iter().flat_map(|m| m.iter()) {
        if state["decision"].is_null() {
            continue;
        }
        let decision = read(&bound(&state["decision"])?)?;
        panels.push_str(&format!(
            "<h2>{}</h2>",
            escape(&format!(
                "{name} — {}",
                state["state"].as_str().unwrap_or("unchecked")
            ))
        ));
        if let Some(images) = decision["dependencies"]["inputs"]["render"]["images"].as_object() {
            for (view, reference) in images {
                panels.push_str(&format!(
                    "<figure><figcaption>{}</figcaption><img width=\"320\" src=\"{}\"></figure>",
                    escape(view),
                    escape(indexed(index, reference)?)
                ));
            }
        }
    }
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Print package</title><h1>Print package</h1><p>{}</p><ul>{links}</ul><p><a href=\"PRINT.txt\">Print notes</a></p>{panels}",
        escape(&scope)
    );
    write_text(&output.join("index.html"), &page)?;
    for name in ["PRINT.txt", "index.html"] {
        let path = output.join(name);
        let reference = item(&path)?;
        manifest["artifacts"].as_object_mut().unwrap().insert(key(&reference),json!({"source":reference,"relative_path":name,"sha256":reference["sha256"],"bytes":fs::metadata(&path).map_err(io)?.len()}));
    }
    jobs::verify_dependencies(&manifest["contents"])
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let validation = package::validate_manifest(&output, &manifest)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    write_json(&output.join("manifest.json"), &manifest).map_err(io)?;
    Ok(json!({"manifest":item(&output.join("manifest.json"))?,"validation":validation}))
}
