//! Compare retained slice evidence and slicer settings without a new slice.

use crate::evidence::{artifact, digest};
use crate::readiness;
use crate::repository;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}
fn bound(value: &Value, base: &Path) -> Result<PathBuf, String> {
    let path = value["path"].as_str().ok_or("Artifact path missing")?;
    let expected = value["sha256"].as_str().ok_or("Artifact SHA missing")?;
    let path = base.join(path);
    if digest(&path).map_err(|error| error.to_string())? != expected {
        return Err(format!(
            "Artifact changed or disappeared: {}",
            path.display()
        ));
    }
    Ok(path)
}
fn artifact_value(path: &Path) -> Result<Value, String> {
    serde_json::to_value(artifact(path).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

fn settings(gcode: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut result = BTreeMap::new();
    let pattern = Regex::new(r"^;\s*([a-z][a-z0-9_]*)\s*=\s*(.{0,4096})\s*$").unwrap();
    for line in BufReader::new(File::open(gcode).map_err(|error| error.to_string())?).lines() {
        let line = line.map_err(|error| error.to_string())?;
        if let Some(found) = pattern.captures(line.trim_end()) {
            result.insert(found[1].to_owned(), found[2].to_owned());
        }
    }
    Ok(result)
}

fn describe(path: &Path) -> Result<Value, String> {
    let path = path.canonicalize().map_err(|error| error.to_string())?;
    let path = if path.is_file() {
        path.parent().unwrap().to_path_buf()
    } else {
        path
    };
    let state = readiness::slice_readiness(&path);
    let summary = read_json(&path.join("summary.json"))?;
    let run = read_json(&path.join("slice-record.json"))?;
    if !summary.is_object() || !run.is_object() {
        return Err("Slice summary and run record must be objects".to_owned());
    }
    let gcode = bound(&summary["gcode"], &path)?;
    let coverage =
        if let Some(reference) = run.get("support_coverage").filter(|value| !value.is_null()) {
            read_json(&bound(reference, &path)?)?
        } else {
            json!({})
        };
    Ok(
        json!({"attempt":path,"gcode":artifact_value(&gcode)?,"readiness":state,
        "model_sha256":summary["source_model"]["sha256"],"grams":summary.get("grams"),
        "time_s":summary.get("time_s"),
        "time_basis":summary.get("time_basis").or(run.get("time_basis")).cloned().unwrap_or(json!("unknown")),
        "settings":settings(&gcode)?,"support_findings":coverage.get("finding_count").or_else(||coverage.get("unsupported_component_count")),
        "complete_audit":coverage.get("complete").cloned().unwrap_or(json!(false)),
        "contacts":coverage.get("contact_geometry"),"bridges":coverage.get("bridge_geometry"),
        "physical_risks":coverage.get("physical_risks").cloned().unwrap_or(json!({"state":"unmeasured"}))}),
    )
}

fn difference(a: &Value, b: &Value, key: &str, allowed: bool) -> Value {
    if !allowed {
        return Value::Null;
    }
    if let (Some(left), Some(right)) = (a[key].as_i64(), b[key].as_i64()) {
        return json!(right - left);
    }
    match (a[key].as_f64(), b[key].as_f64()) {
        (Some(left), Some(right)) => json!(right - left),
        _ => Value::Null,
    }
}

pub fn compare(before: &Path, after: &Path) -> Result<Value, String> {
    let a = describe(before)?;
    let b = describe(after)?;
    let a_settings = a["settings"].as_object().unwrap();
    let b_settings = b["settings"].as_object().unwrap();
    let keys: BTreeSet<_> = a_settings.keys().chain(b_settings.keys()).collect();
    let mut delta = Map::new();
    for key in keys {
        if a_settings.get(key) != b_settings.get(key) {
            delta.insert(
                key.clone(),
                json!({"before":a_settings.get(key),"after":b_settings.get(key)}),
            );
        }
    }
    let comparable = a["time_basis"] == b["time_basis"] && a["time_basis"] != "unknown";
    let mut proposals = Vec::new();
    if b["support_findings"]
        .as_u64()
        .is_some_and(|count| count > 0)
    {
        let root = repository::root().map_err(|error| error.message)?;
        let bin = root.join(if cfg!(windows) { "3dp.cmd" } else { "3dp" });
        proposals.push(json!({"action":"inspect_foundations","argv":[bin,"path-view",b["gcode"]["path"],
            "--output","FRESH_REVIEW.html"],
            "reason":"Inspect the earliest unrooted component; change orientation or local support in a new attempt.",
            "automatic":false}));
    }
    if b["readiness"]["state"] != "pass" {
        proposals.push(json!({"action":"resolve_checks",
            "reason":"Resolve failed, incomplete or stale checks before choosing this attempt.","automatic":false}));
    }
    if !delta.is_empty() {
        proposals.push(json!({"action":"isolate_variable",
            "reason":"Use a fresh attempt with one deliberate settings change when diagnosing a failure.","automatic":false}));
    }
    Ok(
        json!({"before":a,"after":b,"settings_delta":delta,"same_model":a["model_sha256"]==b["model_sha256"],
        "grams_delta":difference(&a,&b,"grams",true),"time_comparable":comparable,
        "time_delta_s":difference(&a,&b,"time_s",comparable),"proposals":proposals,
        "selection_required":true,"scope":"Recorded slice estimates; no physical strength or support-removal prediction."}),
    )
}
