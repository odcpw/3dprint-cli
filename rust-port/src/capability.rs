//! Empirical print capability profiles. All limits require measured evidence.

use crate::evidence::{Artifact, artifact, verify};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const LIMITS: [(&str, &str); 7] = [
    ("minimum_wall_mm", "min"),
    ("minimum_stem_mm", "min"),
    ("maximum_bridge_mm", "max"),
    ("maximum_overhang_deg_from_vertical", "max"),
    ("minimum_moving_clearance_mm", "min"),
    ("minimum_removal_access_mm", "min"),
    ("maximum_release_force_n", "max"),
];
const IDENTITY: [&str; 5] = ["printer", "nozzle_mm", "material", "plate", "process"];

#[derive(Debug, Clone)]
pub struct CapabilityFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl CapabilityFailure {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_input",
            message: message.into(),
            exit_code: 2,
        }
    }

    fn from_io(error: std::io::Error) -> Self {
        Self {
            code: "os_error",
            message: error.to_string(),
            exit_code: 2,
        }
    }
}

fn positive(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| n.is_finite() && n > 0.0)
}

fn required_text(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn row(id: &str, state: &str, detail: impl Into<String>) -> Value {
    json!({"id":id,"state":state,"ok":state=="pass","detail":detail.into()})
}

fn read_json(path: &Path) -> Result<Value, CapabilityFailure> {
    let data = fs::read(path).map_err(CapabilityFailure::from_io)?;
    serde_json::from_slice(&data).map_err(|error| CapabilityFailure {
        code: "invalid_json",
        message: format!("Cannot read JSON from {}: {error}", path.display()),
        exit_code: 2,
    })
}

fn artifact_value(path: &Path) -> Result<Value, CapabilityFailure> {
    serde_json::to_value(artifact(path).map_err(|error| CapabilityFailure {
        code: "missing_artifact",
        message: format!("Missing or empty artifact: {} ({error})", path.display()),
        exit_code: 4,
    })?)
    .map_err(|error| CapabilityFailure::invalid(error.to_string()))
}

fn bound(value: &Value, base: &Path) -> Result<PathBuf, String> {
    let ref_path = value.get("path").and_then(Value::as_str).ok_or("'path'")?;
    let hash = value
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or("'sha256'")?;
    let path = base.join(ref_path);
    let item = Artifact {
        path: path.clone(),
        sha256: hash.to_owned(),
    };
    verify(&item).map_err(|_| format!("Artifact changed or disappeared: {}", path.display()))
}

pub fn template(
    printer: &str,
    nozzle: f64,
    material: &str,
    plate: &str,
    process: &Path,
) -> Result<Value, CapabilityFailure> {
    if !nozzle.is_finite() || nozzle <= 0.0 {
        return Err(CapabilityFailure::invalid(
            "Nozzle diameter must be positive and finite",
        ));
    }
    let mut limits = Map::new();
    for (key, _) in LIMITS {
        limits.insert(key.to_owned(), Value::Null);
    }
    Ok(json!({
        "schema":"3dp/capability-profile/1",
        "identity":{"printer":printer,"nozzle_mm":nozzle,"material":material,"plate":plate,"process":artifact_value(process)?},
        "limits":limits,
        "instructions":"Replace null limits with value, method, trials, observed and evidence. Evidence contains exact artifact references to coupon G-code, observations and measurements. Copying a nominal CAD dimension is not a measurement."
    }))
}

/// Named physical support review, separate from toolpath connectivity.
pub fn removal_review(path: Option<&Path>, gcode: &Path) -> Result<Value, CapabilityFailure> {
    let Some(path) = path else {
        return Ok(
            json!({"state":"unreviewed","checks":[row("removal","unmeasured",
            "Provide named-feature severability and access evidence")]}),
        );
    };
    let path = path.canonicalize().map_err(CapabilityFailure::from_io)?;
    let document = read_json(&path)?;
    if document["schema"] != "3dp/support-removal-review/1" {
        return Err(CapabilityFailure::invalid(
            "Expected 3dp/support-removal-review/1",
        ));
    }
    let gcode_hash = artifact(gcode).map_err(CapabilityFailure::from_io)?.sha256;
    if document["gcode"]["sha256"] != gcode_hash {
        return Err(CapabilityFailure {
            code: "artifact_changed",
            message: "Removal review describes different G-code".to_owned(),
            exit_code: 5,
        });
    }
    let base = path.parent().unwrap();
    bound(&document["gcode"], base).map_err(|message| CapabilityFailure {
        code: "artifact_changed",
        message,
        exit_code: 5,
    })?;
    let features = document["features"]
        .as_array()
        .filter(|features| !features.is_empty())
        .ok_or_else(|| {
            CapabilityFailure::invalid("Removal review needs named supported features")
        })?;
    let mut checks = Vec::new();
    for feature in features {
        let name = feature["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| CapabilityFailure::invalid("Removal review feature has no name"))?;
        for key in ["severability", "removal_access", "support_stability"] {
            let entry = feature.get(key).unwrap_or(&Value::Null);
            if feature.get(key).is_some_and(|entry| !entry.is_object()) {
                return Err(CapabilityFailure::invalid(
                    "Removal observations must be objects",
                ));
            }
            let state = entry["state"].as_str();
            if !matches!(state, Some("pass" | "fail" | "unmeasured")) {
                checks.push(row(&format!("{name}/{key}"), "unmeasured", "No review"));
                continue;
            }
            if state == Some("pass") {
                if !required_text(entry.get("method")) || entry["evidence"].is_null() {
                    return Err(CapabilityFailure::invalid(
                        "A physical pass needs method and evidence",
                    ));
                }
                let refs = entry["evidence"].as_array().ok_or_else(|| {
                    CapabilityFailure::invalid("A physical pass needs method and evidence")
                })?;
                for item in refs {
                    bound(item, base).map_err(|message| CapabilityFailure {
                        code: "artifact_changed",
                        message,
                        exit_code: 5,
                    })?;
                }
            }
            checks.push(row(
                &format!("{name}/{key}"),
                state.unwrap(),
                entry["method"].as_str().unwrap_or("Unmeasured"),
            ));
        }
    }
    let ready = checks.iter().all(|check| check["ok"] == true);
    Ok(
        json!({"review":artifact_value(&path)?,"state":if ready {"pass"}else{"blocked"},"checks":checks}),
    )
}

pub fn inspect(path: &Path) -> Result<Value, CapabilityFailure> {
    let path = path.canonicalize().map_err(CapabilityFailure::from_io)?;
    let document = read_json(&path)?;
    if document.get("schema").and_then(Value::as_str) != Some("3dp/capability-profile/1") {
        return Err(CapabilityFailure::invalid(
            "Expected 3dp/capability-profile/1",
        ));
    }
    let identity = document.get("identity").and_then(Value::as_object);
    if identity.is_none_or(|d| {
        d.keys().map(String::as_str).collect::<BTreeSet<_>>() != IDENTITY.into_iter().collect()
    }) {
        return Err(CapabilityFailure::invalid(
            "Capability identity needs printer, nozzle_mm, material, plate and process",
        ));
    }
    let identity = identity.unwrap();
    if !positive(&identity["nozzle_mm"])
        || ["printer", "material", "plate"]
            .iter()
            .any(|key| !required_text(identity.get(*key)))
    {
        return Err(CapabilityFailure::invalid("Invalid capability identity"));
    }
    let limits = document.get("limits").and_then(Value::as_object);
    if limits.is_none_or(|d| {
        d.keys()
            .any(|key| !LIMITS.iter().any(|(known, _)| key == known))
    }) {
        return Err(CapabilityFailure::invalid("Unknown capability limits"));
    }
    let limits = limits.unwrap();
    let base = path.parent().unwrap();
    let mut checks = Vec::new();
    let process_ok = match bound(&identity["process"], base) {
        Ok(_) => true,
        Err(error) => {
            checks.push(row("process", "stale", error));
            false
        }
    };
    for (name, direction) in LIMITS {
        let Some(limit) = limits.get(name).filter(|v| !v.is_null()) else {
            checks.push(row(
                name,
                "unmeasured",
                "Print and measure a representative coupon",
            ));
            continue;
        };
        let checked = (|| -> Result<Value, String> {
            let d = limit
                .as_object()
                .ok_or("Value, trials, observation and measurement method are required")?;
            let trials = d.get("trials").and_then(Value::as_i64).filter(|n| *n >= 1);
            if !d.get("value").is_some_and(positive)
                || trials.is_none()
                || d.get("observed") != Some(&Value::Bool(true))
                || !required_text(d.get("method"))
            {
                return Err(
                    "Value, trials, observation and measurement method are required".to_owned(),
                );
            }
            let refs = d.get("evidence").and_then(Value::as_object);
            if refs.is_none_or(|refs| {
                ["gcode", "measurement", "observation"]
                    .iter()
                    .any(|key| !refs.contains_key(*key))
            }) {
                return Err(
                    "Coupon G-code, measurement and observation evidence are required".to_owned(),
                );
            }
            for reference in refs.unwrap().values() {
                bound(reference, base)?;
            }
            let mut check = row(
                name,
                if process_ok { "pass" } else { "stale" },
                d["method"].as_str().unwrap(),
            );
            let object = check.as_object_mut().unwrap();
            object.insert("value".to_owned(), d["value"].clone());
            object.insert("trials".to_owned(), d["trials"].clone());
            object.insert("direction".to_owned(), json!(direction));
            Ok(check)
        })();
        checks.push(checked.unwrap_or_else(|error| row(name, "stale", error)));
    }
    let complete = checks.iter().all(|row| row["ok"] == true);
    Ok(json!({
        "profile":artifact_value(&path)?,
        "identity":identity,
        "checks":checks,
        "complete":complete,
        "scope":"Empirical observations under the named conditions; extrapolation to a different geometry is unverified."
    }))
}

pub fn assess(profile_path: &Path, requirements_path: &Path) -> Result<Value, CapabilityFailure> {
    let profile = inspect(profile_path)?;
    let path = requirements_path
        .canonicalize()
        .map_err(CapabilityFailure::from_io)?;
    let document = read_json(&path)?;
    if document.get("schema").and_then(Value::as_str) != Some("3dp/feature-requirements/1") {
        return Err(CapabilityFailure::invalid(
            "Expected 3dp/feature-requirements/1",
        ));
    }
    bound(
        document.get("source").unwrap_or(&Value::Null),
        path.parent().unwrap(),
    )
    .map_err(|message| CapabilityFailure {
        code: "artifact_changed",
        message,
        exit_code: 5,
    })?;
    if document.get("identity") != profile.get("identity") {
        return Err(CapabilityFailure {
            code: "capability_mismatch",
            message: "Printer, nozzle, material, plate or process differs".to_owned(),
            exit_code: 1,
        });
    }
    let features = document
        .get("features")
        .and_then(Value::as_array)
        .filter(|f| !f.is_empty())
        .ok_or_else(|| CapabilityFailure::invalid("At least one named feature is required"))?;
    let base_checks = profile["checks"].as_array().unwrap();
    let mut names = BTreeSet::new();
    let mut checks = Vec::new();
    let mut coupons = Vec::new();
    for feature in features {
        let name = feature
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| CapabilityFailure::invalid("Every feature needs a nonempty name"))?;
        let requirements = feature
            .get("requirements")
            .and_then(Value::as_object)
            .filter(|v| !v.is_empty());
        if !names.insert(name) || requirements.is_none() {
            return Err(CapabilityFailure::invalid(
                "Features need unique names and nonempty requirements",
            ));
        }
        for (key, value) in requirements.unwrap() {
            let Some((_, direction)) = LIMITS.iter().find(|(known, _)| key == known) else {
                return Err(CapabilityFailure::invalid(format!(
                    "Invalid requirement {key}"
                )));
            };
            if !positive(value) {
                return Err(CapabilityFailure::invalid(format!(
                    "Invalid requirement {key}"
                )));
            }
            let limit = base_checks
                .iter()
                .find(|check| check["id"] == *key)
                .unwrap();
            let state = if limit["state"] == "pass" {
                let requested = value.as_f64().unwrap();
                let measured = limit["value"].as_f64().unwrap();
                if if *direction == "min" {
                    requested >= measured
                } else {
                    requested <= measured
                } {
                    "pass"
                } else {
                    "fail"
                }
            } else {
                limit["state"].as_str().unwrap()
            };
            let mut check = row(
                &format!("{name}/{key}"),
                state,
                "Compared with exact-condition empirical limit",
            );
            check["requested"] = value.clone();
            check["measured_limit"] = limit.get("value").cloned().unwrap_or(Value::Null);
            checks.push(check);
            if state != "pass" {
                coupons.push(json!({
                    "feature":name,"quantity":key,"target":value,"direction":direction,
                    "source":document["source"],"identity":document["identity"],
                    "instructions":"Reproduce this feature, orientation and support contact in a small coupon; record the G-code, observation and repeated measurements before accepting a limit."
                }));
            }
        }
    }
    let ready = checks.iter().all(|row| row["ok"] == true);
    Ok(
        json!({"profile":profile["profile"],"requirements":artifact_value(&path)?,"checks":checks,"ready":ready,"coupon_requests":coupons}),
    )
}
