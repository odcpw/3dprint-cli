//! Input resolution and model/threshold loading for offline print simulation.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub use f3dprintsim::sim_engine::input::{first_number, gcode_settings, print_start_facts};
use crate::evidence::artifact;
use crate::simulation::{SimFailure, profiles, study};

const CALIBRATABLE: &[(&str, &str, &str)] = &[
    ("compliance_scale", "calibration", "compliance_scale"),
    (
        "part_fan_air_speed_m_s",
        "machine",
        "part_fan_air_speed_m_s",
    ),
    ("aux_fan_air_speed_m_s", "machine", "aux_fan_air_speed_m_s"),
    (
        "contact_conductance_w_m2k",
        "machine",
        "contact_conductance_w_m2k",
    ),
    (
        "top_surface_h_fan_w_m2k",
        "machine",
        "top_surface_h_fan_w_m2k",
    ),
    ("passive_chamber_c", "machine", "passive_chamber_c"),
    ("nozzle_exit_drop_c", "machine", "nozzle_exit_drop_c"),
    (
        "plateau_modulus_pa",
        "material.healing",
        "plateau_modulus_pa",
    ),
    ("resonance_x_hz", "motion", "resonance_x_hz"),
    ("resonance_y_hz", "motion", "resonance_y_hz"),
    ("squeeze_fill_top", "appearance", "squeeze_fill_top"),
    ("squeeze_fill_free", "appearance", "squeeze_fill_free"),
    ("squeeze_fill_bottom", "appearance", "squeeze_fill_bottom"),
    (
        "pressure_advance_default_s",
        "extrusion",
        "pressure_advance_default_s",
    ),
    ("melt_capacity_mm3_s", "extrusion", "melt_capacity_mm3_s"),
    (
        "string_min_diameter_mm",
        "appearance",
        "string_min_diameter_mm",
    ),
    ("cte_per_k", "material.expansion", "cte_per_k"),
];

fn fail(code: &'static str, message: impl Into<String>, exit: i32) -> SimFailure {
    SimFailure::new(code, message, exit)
}

pub fn resolve_source(path: &Path) -> Result<PathBuf, SimFailure> {
    let source = if path.is_dir() {
        let mut found: Vec<_> = std::fs::read_dir(path)
            .map_err(|e| fail("missing_gcode", e.to_string(), 2))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|entry| entry.extension().is_some_and(|ext| ext == "gcode"))
            .collect();
        found.sort();
        if found.len() != 1 {
            return Err(fail(
                "missing_gcode",
                format!(
                    "{} holds {} .gcode files; pass the G-code file itself.",
                    path.display(),
                    found.len()
                ),
                2,
            ));
        }
        found.remove(0)
    } else {
        path.to_path_buf()
    };
    if !source.is_file() {
        return Err(fail(
            "missing_file",
            format!("No G-code at {}.", source.display()),
            2,
        ));
    }
    if source
        .metadata()
        .map_err(|e| fail("missing_file", e.to_string(), 2))?
        .len()
        > 256 * 1024 * 1024
    {
        return Err(fail(
            "input_too_large",
            format!("{} exceeds the 256 MiB analysis budget.", source.display()),
            2,
        ));
    }
    Ok(source)
}

/// Bind a simulation to the exact model named by an adjacent slice bundle.
/// Raw G-code is still valid input; absence of a bundle is explicitly unknown.
pub fn slice_source(path: &Path, gcode_sha256: &str) -> Value {
    let Some(parent) = path.parent() else {
        return json!({"status":"unavailable"});
    };
    let summary_path = parent.join("summary.json");
    if !summary_path.is_file() {
        return json!({"status":"unavailable"});
    }
    let Ok(summary_bytes) = std::fs::read(&summary_path) else {
        return json!({"status":"invalid","reason":"slice summary cannot be read"});
    };
    let Ok(summary): Result<Value, _> = serde_json::from_slice(&summary_bytes) else {
        return json!({"status":"invalid","reason":"slice summary is not JSON"});
    };
    if summary["schema"] != "3dp/slice-bundle/1"
        || summary["gcode"]["sha256"].as_str() != Some(gcode_sha256)
    {
        return json!({"status":"mismatch","reason":"slice summary does not bind this G-code"});
    }
    let Some(source_name) = summary["source_model"]["path"].as_str() else {
        return json!({"status":"invalid","reason":"slice summary has no source model"});
    };
    let Some(source_sha256) = summary["source_model"]["sha256"].as_str() else {
        return json!({"status":"invalid","reason":"slice summary has no source model hash"});
    };
    let source_path = parent.join(source_name);
    let Ok(source) = artifact(&source_path) else {
        return json!({"status":"missing","reason":"sliced model is unavailable"});
    };
    if source.sha256 != source_sha256 {
        return json!({"status":"changed","reason":"sliced model changed after slicing"});
    }
    let Ok(summary_artifact) = artifact(&summary_path) else {
        return json!({"status":"invalid","reason":"slice summary cannot be verified"});
    };
    json!({"status":"verified","model":source,"summary":summary_artifact})
}

pub fn parse_region(text: Option<&str>) -> Result<Option<[[f64; 3]; 2]>, SimFailure> {
    let Some(text) = text else {
        return Ok(None);
    };
    let parts: Vec<&str> = text.split(',').collect();
    let values: Vec<f64> = parts
        .iter()
        .filter_map(|piece| piece.parse::<f64>().ok())
        .collect();
    if parts.len() != 6
        || values.len() != 6
        || values.iter().any(|v| !v.is_finite())
        || (0..3).any(|index| values[index] >= values[index + 3])
    {
        return Err(fail(
            "invalid_region",
            format!("--region {text:?} is not x0,y0,z0,x1,y1,z1 with increasing bounds (mm)."),
            2,
        ));
    }
    Ok(Some([
        [values[0], values[1], values[2]],
        [values[3], values[4], values[5]],
    ]))
}

pub fn ambient_from_state(path: &Path) -> Result<Option<f64>, SimFailure> {
    let bytes = std::fs::read(path).map_err(|e| {
        fail(
            "invalid_printer_state",
            format!("Cannot read printer state {}: {e}", path.display()),
            2,
        )
    })?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|e| {
        fail(
            "invalid_printer_state",
            format!("Cannot read printer state {}: {e}", path.display()),
            2,
        )
    })?;
    let mut candidates = vec![&data];
    for key in ["status", "result", "temps_now"] {
        let current = candidates.last().unwrap();
        if let Some(node) = current.get(key).filter(|v| v.is_object()) {
            candidates.push(node.get("status").filter(|v| v.is_object()).unwrap_or(node));
        }
    }
    for node in candidates.into_iter().rev() {
        for key in [
            "heater_generic chamber",
            "temperature_sensor chamber",
            "chamber",
        ] {
            let value = node
                .get(key)
                .map(|v| if v.is_object() { &v["temperature"] } else { v });
            if let Some(value) = value.and_then(Value::as_f64).filter(|v| v.is_finite()) {
                return Ok(Some(value));
            }
        }
    }
    Ok(None)
}

pub fn load_thresholds(root: &Path) -> Result<Value, SimFailure> {
    let path = root.join("profiles/thresholds-default.toml");
    load_thresholds_path(&path)
}

pub fn load_thresholds_path(path: &Path) -> Result<Value, SimFailure> {
    let text =
        std::fs::read_to_string(path).map_err(|e| fail("missing_thresholds", e.to_string(), 3))?;
    let data: toml::Value =
        toml::from_str(&text).map_err(|e| fail("missing_thresholds", e.to_string(), 3))?;
    let table = data.get("simulate").ok_or_else(|| {
        fail(
            "missing_thresholds",
            format!("{} has no [simulate] table.", path.display()),
            3,
        )
    })?;
    serde_json::to_value(table).map_err(|e| fail("missing_thresholds", e.to_string(), 3))
}

pub fn load_model(
    root: &Path,
    spec: Option<&str>,
    calibration: Option<&Path>,
    context: &Value,
    implementation: &Value,
    policy: &Value,
) -> Result<Value, SimFailure> {
    let name = spec.unwrap_or("q2-pla-generic");
    let mut path = PathBuf::from(name);
    if path.extension().is_none() && !path.exists() {
        path = root.join("profiles/sim").join(format!("{name}.toml"));
    }
    if !path.is_file() {
        return Err(fail(
            "unknown_model",
            format!("No simulation model at {}.", path.display()),
            2,
        ));
    }
    let raw =
        std::fs::read_to_string(&path).map_err(|e| fail("invalid_model", e.to_string(), 2))?;
    let parsed: toml::Value =
        toml::from_str(&raw).map_err(|e| fail("invalid_model", e.to_string(), 2))?;
    let mut data: Value =
        serde_json::to_value(parsed).map_err(|e| fail("invalid_model", e.to_string(), 2))?;
    if data["schema"] != "3dp/sim-model/1" {
        return Err(fail(
            "invalid_model",
            format!("{} is not a 3dp/sim-model/1 model.", path.display()),
            2,
        ));
    }
    data["calibrated"] = json!(false);
    data["_sources"] = json!({"model":artifact(&path).map_err(|e|fail("missing_file",e.to_string(),2))?,"calibration":null});
    data["_validation"] = json!({"validated":false,"reasons":["physical_validation_missing"]});
    data["_overridden"] = json!({});
    if context
        .get("physics_profiles")
        .is_some_and(|value| !value.is_null())
    {
        profiles::apply(&mut data, context)?;
    }
    let Some(calibration) = calibration else {
        return Ok(data);
    };
    if !calibration.is_file() {
        return Err(fail(
            "missing_file",
            format!("No calibration record at {}.", calibration.display()),
            2,
        ));
    }
    if calibration.extension().is_some_and(|ext| ext == "json") {
        let (status, overrides) =
            study::checked_calibration(calibration, &mut data, context, implementation, policy)?;
        data["_validation"] = status.clone();
        data["calibrated"] = json!(status["validated"] == true);
        data["_sources"]["calibration"] =
            json!(artifact(calibration).map_err(|e| fail("missing_file", e.to_string(), 2))?);
        data["_overridden"] = overrides;
        return Ok(data);
    }
    let text = std::fs::read_to_string(calibration)
        .map_err(|e| fail("invalid_calibration", e.to_string(), 2))?;
    let record: toml::Value =
        toml::from_str(&text).map_err(|e| fail("invalid_calibration", e.to_string(), 2))?;
    let table = record
        .get("simulation")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| {
            fail(
                "invalid_calibration",
                format!(
                    "{} has no [simulation] table to apply.",
                    calibration.display()
                ),
                2,
            )
        })?;
    let mut overridden = serde_json::Map::new();
    for (key, value) in table {
        if key == "evidence" {
            continue;
        }
        let Some((_, section, leaf)) = CALIBRATABLE.iter().find(|(name, _, _)| name == key) else {
            return Err(fail(
                "invalid_calibration",
                format!("[simulation] has unknown key {key}."),
                2,
            ));
        };
        let number = value
            .as_float()
            .or_else(|| value.as_integer().map(|v| v as f64));
        let Some(number) = number.filter(|v| v.is_finite() && *v > 0.0) else {
            return Err(fail(
                "invalid_calibration",
                format!("[simulation].{key} must be a positive number."),
                2,
            ));
        };
        study::put(&mut data, &format!("{section}.{leaf}"), json!(number))?;
        overridden.insert(key.clone(), json!(number));
    }
    data["calibrated"] = json!(false);
    data["_validation"] = json!({"validated":false,"reasons":["legacy_evidence_not_validated"]});
    data["_sources"]["calibration"] =
        json!(artifact(calibration).map_err(|e| fail("missing_file", e.to_string(), 2))?);
    data["_overridden"] = Value::Object(overridden);
    data["calibration"]["evidence"] =
        serde_json::to_value(table.get("evidence")).unwrap_or(Value::Null);
    Ok(data)
}
