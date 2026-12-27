//! Offline CAD readiness from reopened documents, meshes, and measurement evidence.

use crate::docs_cad;
use crate::evidence::{artifact, digest};
use crate::repository;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn row(id: &str, state: &str, detail: impl Into<String>) -> Value {
    json!({"id":id,"state":state,"ok":state=="pass","detail":detail.into()})
}

fn reference(base: &Path, value: &Value) -> Result<std::path::PathBuf, String> {
    let path = value["path"].as_str().ok_or("Artifact path missing")?;
    let expected = value["sha256"].as_str().ok_or("Artifact SHA missing")?;
    let path = base.join(path);
    let actual = digest(&path).map_err(|error| error.to_string())?;
    if actual != expected {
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

fn criteria_report(path: Option<&Path>, source: &Value) -> Result<Vec<Value>, String> {
    let Some(path) = path else {
        return Ok(vec![row(
            "minimum_wall",
            "unmeasured",
            "Measure wall thickness on this exact model",
        )]);
    };
    let data: Value = serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    if data["schema"] != "3dp/manufacturing-criteria/1" {
        return Err("Expected 3dp/manufacturing-criteria/1".to_owned());
    }
    if data["source_sha256"] != source["sha256"] {
        return Ok(vec![row(
            "minimum_wall",
            "stale",
            "Thickness evidence measures a different mesh",
        )]);
    }
    let Some(value) = data["minimum_wall_mm"]
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
    else {
        return Ok(vec![row(
            "minimum_wall",
            "unmeasured",
            "No finite positive minimum wall measurement",
        )]);
    };
    let Some(method) = data["method"]
        .as_str()
        .filter(|method| !method.trim().is_empty())
    else {
        return Ok(vec![row(
            "minimum_wall",
            "unmeasured",
            "Measurement method is missing",
        )]);
    };
    let root = repository::root().map_err(|error| error.message)?;
    let policy = root.join("profiles/thresholds-default.toml");
    let policy_text = fs::read_to_string(&policy).map_err(|error| error.to_string())?;
    let policy_data: toml::Value =
        toml::from_str(&policy_text).map_err(|error| error.to_string())?;
    let threshold = policy_data["gates"]["thickness_min_mm"]
        .as_float()
        .or_else(|| {
            policy_data["gates"]["thickness_min_mm"]
                .as_integer()
                .map(|value| value as f64)
        })
        .ok_or("Thickness policy missing")?;
    let state = if value >= threshold { "pass" } else { "fail" };
    let detail = format!("{} mm measured; {} mm required", value, threshold);
    let mut result = row("minimum_wall", state, detail);
    result["value_mm"] = json!(value);
    result["threshold_mm"] = json!(threshold);
    result["method"] = json!(method);
    result["evidence"] = artifact_value(path)?;
    result["policy"] = artifact_value(&policy)?;
    Ok(vec![result])
}

fn cad_readiness_inner(path: &Path) -> Result<Value, String> {
    let validated = docs_cad::validate(path, true).map_err(|error| error.message)?;
    let document = &validated.data;
    let base = validated.source.parent().unwrap();
    let mut checks: Vec<Value> = validated
        .gates
        .iter()
        .map(|gate| {
            row(
                gate["id"].as_str().unwrap(),
                if gate["ok"] == true { "pass" } else { "fail" },
                gate["detail"].as_str().unwrap(),
            )
        })
        .collect();
    let meshes: Vec<_> = document["exports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| matches!(item["format"].as_str(), Some("stl" | "3mf")))
        .collect();
    if meshes.is_empty() {
        checks.push(row(
            "print_geometry",
            "unmeasured",
            "No independently checked printable mesh export",
        ));
    }
    for mesh in meshes {
        let source = &mesh["file"];
        reference(base, source)?;
        let Some(report_ref) = document["checks"]
            .get("export_check")
            .filter(|value| !value.is_null())
        else {
            checks.push(row(
                "exact_export",
                "unmeasured",
                "Export report is missing",
            ));
            continue;
        };
        let report_path = reference(base, report_ref)?;
        let report: Value =
            serde_json::from_slice(&fs::read(&report_path).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        let detail = match docs_cad::export_verdict(&report, &source["sha256"]) {
            Ok(()) => "Every supplied gate passed; intersections complete; source binding verified"
                .to_owned(),
            Err(message) => message,
        };
        checks.push(row(
            "exact_export",
            if detail.starts_with("Every supplied") {
                "pass"
            } else {
                "fail"
            },
            detail,
        ));
        let criteria_path = document["checks"]
            .get("manufacturing")
            .filter(|value| !value.is_null())
            .map(|value| reference(base, value))
            .transpose()?;
        checks.extend(criteria_report(criteria_path.as_deref(), source)?);
    }
    let state = if !checks.is_empty() && checks.iter().all(|check| check["ok"] == true) {
        "pass"
    } else {
        "blocked"
    };
    Ok(json!({"record":artifact_value(&validated.source)?,"checks":checks,"state":state}))
}

pub fn cad_readiness(path: &Path) -> Value {
    cad_readiness_inner(path).unwrap_or_else(
        |message| json!({"path":path,"state":"blocked","checks":[row("record","stale",message)]}),
    )
}
