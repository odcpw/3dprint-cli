//! Manual colour planning without editing G-code or contacting a printer.

use crate::evidence::artifact;
use crate::toolpaths::{Parser, is_model_role};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ColourFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

pub fn plan(
    gcode: &Path,
    first: &str,
    second: &str,
    change_z: f64,
) -> Result<Value, ColourFailure> {
    if !change_z.is_finite() || change_z <= 0.0 {
        return Err(ColourFailure {
            code: "invalid_input",
            message: "Change height must be positive and finite".to_owned(),
            exit_code: 2,
        });
    }
    let file = artifact(gcode).map_err(|_| ColourFailure {
        code: "missing_artifact",
        message: format!("Missing or empty artifact: {}", gcode.display()),
        exit_code: 4,
    })?;
    Ok(json!({
        "schema":"3dp/manual-colour-plan/1",
        "gcode":file,
        "manual_changes":1,
        "colours":[first,second],
        "change_z_mm":change_z,
        "instructions":"Configure one change before the first upper-colour model deposition in the slicer. Reslice, bind the new G-code, and run colour check. Every model feature at a height receives the same colour.",
        "zones":[]
    }))
}

fn failure(code: &'static str, message: impl Into<String>, exit_code: i32) -> ColourFailure {
    ColourFailure {
        code,
        message: message.into(),
        exit_code,
    }
}

fn section() -> Value {
    json!({"model_paths":0,"min_z_mm":null,"max_z_mm":null,"first_line":null,"last_line":null})
}

pub fn scan(gcode: &Path) -> Result<Value, ColourFailure> {
    let before = artifact(gcode).map_err(|_| {
        failure(
            "missing_artifact",
            format!("Missing or empty artifact: {}", gcode.display()),
            4,
        )
    })?;
    let file = File::open(gcode).map_err(|error| failure("os_error", error.to_string(), 2))?;
    let mut stream = BufReader::new(file);
    let mut parser = Parser::default();
    let mut pauses = Vec::<Value>::new();
    let mut sections = vec![section()];
    let mut last_model = Value::Null;
    let mut tools = BTreeSet::<u32>::new();
    let mut bytes = Vec::new();
    let mut number = 0;
    loop {
        bytes.clear();
        if stream
            .read_until(b'\n', &mut bytes)
            .map_err(|error| failure("os_error", error.to_string(), 2))?
            == 0
        {
            break;
        }
        number += 1;
        let decoded = String::from_utf8_lossy(&bytes);
        let line = decoded.as_ref();
        let raw_code = line.split_once(';').map_or(line, |(code, _)| code).trim();
        let command = raw_code.split_whitespace().next().unwrap_or("");
        let manual_pause = ["PAUSE", "M600", "M0", "M1", "M25"].contains(&command);
        if manual_pause {
            pauses.push(json!({"line":number,"command":command,"layer":parser.layer,"after_model":last_model}));
            sections.push(section());
        }
        let parsed = parser
            .consume(
                number,
                if manual_pause {
                    "; manual pause: state restoration must be verified separately\n"
                } else {
                    line
                },
            )
            .map_err(|message| failure("ValueError", message, 4))?;
        for segment in parsed {
            if !is_model_role(&segment.role) {
                continue;
            }
            tools.insert(segment.tool);
            let current = sections.last_mut().unwrap();
            current["model_paths"] = json!(current["model_paths"].as_u64().unwrap() + 1);
            let z = segment.end_z;
            current["min_z_mm"] = json!(current["min_z_mm"].as_f64().map_or(z, |old| old.min(z)));
            current["max_z_mm"] = json!(current["max_z_mm"].as_f64().map_or(z, |old| old.max(z)));
            if current["first_line"].is_null() {
                current["first_line"] = json!(segment.line);
            }
            current["last_line"] = json!(segment.line);
            if let Some(last_pause) = pauses.last_mut()
                && last_pause.get("before_model").is_none()
            {
                last_pause["before_model"] =
                    json!({"line":segment.line,"layer":segment.layer,"z_mm":z});
            }
            last_model = json!({"line":segment.line,"layer":segment.layer,"z_mm":z});
        }
    }
    let after = artifact(gcode).map_err(|_| {
        failure(
            "artifact_changed",
            "G-code changed during colour analysis",
            5,
        )
    })?;
    if after != before {
        return Err(failure(
            "artifact_changed",
            "G-code changed during colour analysis",
            5,
        ));
    }
    Ok(json!({
        "gcode":before,"pauses":pauses,"sections":sections,"tools":tools.into_iter().collect::<Vec<_>>(),
        "complete":parser.issue_count==0,"issues":parser.issues,
        "pause_state_restoration":"unverified",
        "scope":"Colour-height layout assumes a pause resumes at the saved position and extrusion state; foundation and printer-macro validation remain separate."
    }))
}

pub fn check(gcode: &Path, plan_path: &Path) -> Result<Value, ColourFailure> {
    let data = fs::read(plan_path).map_err(|error| failure("os_error", error.to_string(), 2))?;
    let profile: Value = serde_json::from_slice(&data).map_err(|error| {
        failure(
            "invalid_json",
            format!("Cannot read JSON from {}: {error}", plan_path.display()),
            2,
        )
    })?;
    let actual = scan(gcode)?;
    if profile.get("schema").and_then(Value::as_str) != Some("3dp/manual-colour-plan/1") {
        return Err(failure(
            "invalid_input",
            "Expected 3dp/manual-colour-plan/1",
            2,
        ));
    }
    if profile.get("gcode") != actual.get("gcode") {
        return Err(failure(
            "artifact_changed",
            "Colour plan is not bound to this exact G-code path and hash",
            5,
        ));
    }
    let colours = profile.get("colours").and_then(Value::as_array);
    if colours.is_none_or(|c| {
        c.len() != 2
            || c.iter()
                .any(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
    }) {
        return Err(failure(
            "invalid_input",
            "Two named colours are required",
            2,
        ));
    }
    let colours = colours.unwrap();
    let change = profile.get("change_z_mm").and_then(Value::as_f64);
    if change.is_none_or(|z| !z.is_finite() || z <= 0.0)
        || profile.get("manual_changes") != Some(&json!(1))
    {
        return Err(failure(
            "invalid_input",
            "One finite positive change height is required",
            2,
        ));
    }
    let change = change.unwrap();
    let mut issues = Vec::<String>::new();
    if actual["complete"] != true {
        issues.push("Toolpaths could not be interpreted completely".to_owned());
    }
    if actual["tools"]
        .as_array()
        .is_none_or(|tools| tools.len() != 1)
    {
        issues.push("Manual colour requires a single extrusion tool".to_owned());
    }
    let pauses = actual["pauses"].as_array().unwrap();
    if pauses.len() != 1 {
        issues.push(format!("Expected one pause; found {}", pauses.len()));
    } else if let Some(sections) = actual["sections"].as_array().filter(|v| v.len() == 2) {
        let lower = &sections[0];
        let upper = &sections[1];
        if lower["model_paths"] == 0 || upper["model_paths"] == 0 {
            issues.push("Pause must separate model deposition on both sides".to_owned());
        } else if lower["max_z_mm"].as_f64().unwrap() >= change
            || upper["min_z_mm"].as_f64().unwrap() < change
        {
            issues.push("Actual colour sections cross the planned height boundary".to_owned());
        }
    }
    let empty = Vec::new();
    let zones = profile.get("zones").unwrap_or(&Value::Null);
    let zones = if zones.is_null() && profile.get("zones").is_none() {
        &empty
    } else {
        zones
            .as_array()
            .ok_or_else(|| failure("invalid_input", "zones must be a list", 2))?
    };
    for zone in zones {
        let range = zone.get("z_range_mm").and_then(Value::as_array);
        let valid = range.is_some_and(|r| {
            r.len() == 2 && r.iter().all(|v| v.as_f64().is_some_and(f64::is_finite))
        });
        if !valid
            || zone
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err(failure("invalid_input", "Invalid named colour zone", 2));
        }
        let range = range.unwrap();
        let low = range[0].as_f64().unwrap();
        let high = range[1].as_f64().unwrap();
        let colour = zone.get("colour").and_then(Value::as_str);
        if low < 0.0 || high < low || colour.is_none_or(|c| !colours.iter().any(|v| v == c)) {
            return Err(failure("invalid_input", "Invalid named colour zone", 2));
        }
        if colour == colours[0].as_str() && high >= change
            || colour == colours[1].as_str() && low < change
        {
            issues.push(format!(
                "{} requires a colour on both sides of the single-change boundary",
                zone["name"].as_str().unwrap()
            ));
        }
    }
    Ok(json!({
        "plan":artifact(plan_path).map_err(|_| failure("missing_artifact", format!("Missing or empty artifact: {}", plan_path.display()), 4))?,
        "actual":actual,"layout_passed":issues.is_empty(),"issues":issues,
        "print_ready":false,"remaining":"Verify pause/resume state on the printer and pass the independent print gate."
    }))
}
