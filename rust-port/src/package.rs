//! Validate a relocated, indexed offline package without opening original source paths.

use crate::evidence::digest;
use crate::jobs::dependency_key;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct PackageFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> PackageFailure {
    PackageFailure {
        code,
        message: message.into(),
        exit_code,
    }
}

fn read_json(path: &Path) -> Result<Value, PackageFailure> {
    let bytes = fs::read(path).map_err(|e| fail("os_error", e.to_string(), 2))?;
    serde_json::from_slice(&bytes).map_err(|e| {
        fail(
            "invalid_json",
            format!("Cannot read JSON from {}: {e}", path.display()),
            2,
        )
    })
}

pub fn key(item: &Value) -> String {
    dependency_key(&json!({"path":item["path"],"sha256":item["sha256"]}))
}

fn artifact_ref(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.contains_key("path") && map.contains_key("sha256"))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(values) => !values.is_empty(),
        Value::Object(values) => !values.is_empty(),
        Value::Bool(true) => true,
    }
}

fn verified(path: &Path, sha: &str) -> Result<(), PackageFailure> {
    if !path.is_file() || digest(path).map_err(|e| fail("os_error", e.to_string(), 2))? != sha {
        return Err(fail(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", path.display()),
            5,
        ));
    }
    Ok(())
}

fn resolve(root: &Path, manifest: &Value, item: &Value) -> Result<PathBuf, PackageFailure> {
    let identifier = key(item);
    let entry = manifest["artifacts"].get(&identifier).ok_or_else(|| {
        fail(
            "package_missing",
            format!(
                "Artifact is not indexed: {}",
                item.get("path").and_then(Value::as_str).unwrap_or("None")
            ),
            2,
        )
    })?;
    let relative = entry
        .get("relative_path")
        .and_then(Value::as_str)
        .ok_or_else(|| fail("package_path", "Unsafe package-relative path.", 2))?;
    let rel_path = Path::new(relative);
    if relative.is_empty()
        || relative == "."
        || relative.contains('\\')
        || rel_path.is_absolute()
        || rel_path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(fail("package_path", "Unsafe package-relative path.", 2));
    }
    let path = root
        .join(rel_path)
        .canonicalize()
        .map_err(|e| fail("os_error", e.to_string(), 2))?;
    if !path.starts_with(root) {
        return Err(fail(
            "package_path",
            "Package artifact escapes its directory.",
            2,
        ));
    }
    if entry.get("sha256") != item.get("sha256") {
        return Err(fail(
            "package_binding",
            "Indexed source/content hashes disagree.",
            2,
        ));
    }
    let sha = entry["sha256"].as_str().ok_or_else(|| {
        fail(
            "package_binding",
            "Indexed source/content hashes disagree.",
            2,
        )
    })?;
    verified(&path, sha)?;
    if path
        .metadata()
        .map_err(|e| fail("os_error", e.to_string(), 2))?
        .len()
        != entry["bytes"].as_u64().unwrap_or(u64::MAX)
    {
        return Err(fail("package_binding", "Indexed file size differs.", 2));
    }
    Ok(path)
}

fn walk(
    value: &Value,
    root: &Path,
    manifest: &Value,
    visited: &mut HashSet<String>,
) -> Result<(), PackageFailure> {
    match value {
        Value::Object(_) if artifact_ref(value) => {
            let path = resolve(root, manifest, value)?;
            let identifier = key(value);
            if !visited.insert(identifier) {
                return Ok(());
            }
            if path.extension().and_then(|s| s.to_str()) == Some("json")
                && path
                    .metadata()
                    .map_err(|e| fail("os_error", e.to_string(), 2))?
                    .len()
                    <= 32 * 1024 * 1024
            {
                let data = read_json(&path)?;
                if data
                    .get("schema")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.starts_with("3dp/"))
                {
                    walk(&data, root, manifest, visited)?;
                }
            }
        }
        Value::Object(map) => {
            for child in map.values() {
                walk(child, root, manifest, visited)?;
            }
        }
        Value::Array(values) => {
            for child in values {
                walk(child, root, manifest, visited)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn validate_manifest(path: &Path, manifest: &Value) -> Result<Value, PackageFailure> {
    let root = path
        .canonicalize()
        .map_err(|e| fail("os_error", e.to_string(), 2))?;
    if manifest.get("schema") != Some(&json!("3dp/package/1"))
        || manifest.get("complete") != Some(&json!(true))
    {
        return Err(fail(
            "package_incomplete",
            "Missing or incomplete package manifest.",
            2,
        ));
    }
    let entries = manifest.get("artifacts").and_then(Value::as_object);
    if entries.is_none_or(|e| !(1..=2048).contains(&e.len())) {
        return Err(fail("package_index", "Invalid bounded artifact index.", 2));
    }
    let entries = entries.unwrap();
    for (identifier, entry) in entries {
        if identifier != &key(&entry["source"]) {
            return Err(fail(
                "package_binding",
                "Artifact index identity mismatch.",
                2,
            ));
        }
        resolve(&root, manifest, &entry["source"])?;
    }
    let contents = &manifest["contents"];
    let mut visited = HashSet::new();
    walk(contents, &root, manifest, &mut visited)?;
    let sliced = &contents["slice"];
    let geometry = &contents["candidate"]["mesh"];
    let binding = &contents["recipe"];
    let mut required = vec!["shape", "manufacturing"];
    if sliced["filaments"] != json!(["white"]) {
        required.push("materials");
    }
    let mut accepted = serde_json::Map::new();
    for scope in required {
        let state = &contents["decisions"][scope];
        let decision = read_json(&resolve(&root, manifest, &state["decision"])?)?;
        if state["state"] != "accepted"
            || decision["verdict"] != "accepted"
            || decision["scope"] != scope
            || decision["dependencies"]["inputs"]["recipe"] != *binding
            || decision["dependencies"]["inputs"]["geometry"] != *geometry
        {
            return Err(fail(
                "package_acceptance",
                "Packaged decisions disagree with geometry/recipe/scope.",
                2,
            ));
        }
        accepted.insert(scope.to_owned(), decision);
    }
    let paths = read_json(&resolve(&root, manifest, &sliced["toolpaths"])?)?;
    if paths["spatially_verified"] != true
        || paths["gcode"] != sliced["gcode"]
        || paths["project"]["artifact"] != sliced["project"]
        || sliced["geometry"] != *geometry
    {
        return Err(fail(
            "package_slice",
            "Packaged spatial evidence differs from delivered artifacts.",
            2,
        ));
    }
    let manufacturing = &accepted["manufacturing"];
    let evidence = &manufacturing["dependencies"]["inputs"]["physical_evidence"];
    let physically_verified = if manufacturing["physically_verified"] == true && truthy(evidence) {
        resolve(&root, manifest, evidence)?;
        true
    } else {
        false
    };
    if manifest["physically_verified"] != physically_verified {
        return Err(fail(
            "package_verification",
            "Manifest physical claim disagrees with the packaged decision.",
            2,
        ));
    }
    Ok(
        json!({"schema":"3dp/1","command":"package-validate","ok":true,"package":root,"artifacts":entries.len(),"physically_verified":physically_verified,"scope":manifest["scope"]}),
    )
}

pub fn validate(path: &Path) -> Result<Value, PackageFailure> {
    let manifest = read_json(&path.join("manifest.json"))?;
    validate_manifest(path, &manifest)
}
