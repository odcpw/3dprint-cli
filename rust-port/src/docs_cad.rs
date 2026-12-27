//! Exact CAD part document validation used by offline readiness checks.

use crate::evidence::digest;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct DocError {
    pub code: String,
    pub field: String,
    pub message: String,
    pub exit_code: i32,
}

impl DocError {
    pub(crate) fn document(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: "invalid_document".to_owned(),
            field: field.into(),
            message: message.into(),
            exit_code: 1,
        }
    }
    pub(crate) fn named(field: impl Into<String>, message: impl Into<String>, code: &str) -> Self {
        Self {
            code: code.to_owned(),
            field: field.into(),
            message: message.into(),
            exit_code: 1,
        }
    }
    pub(crate) fn input(field: impl Into<String>, message: impl Into<String>, code: &str) -> Self {
        Self {
            code: code.to_owned(),
            field: field.into(),
            message: message.into(),
            exit_code: 2,
        }
    }
}

pub struct ValidatedCad {
    pub source: PathBuf,
    pub data: Value,
    pub gates: Vec<Value>,
    pub unresolved: Vec<String>,
}

pub(crate) fn object<'a>(
    value: &'a Value,
    path: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, DocError> {
    let map = value
        .as_object()
        .ok_or_else(|| DocError::document(path, "Expected an object"))?;
    for key in required {
        if !map.contains_key(*key) {
            return Err(DocError::document(
                format!("{path}.{key}"),
                "Required field is missing",
            ));
        }
    }
    for key in map.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err(DocError::document(
                format!("{path}.{key}"),
                "Unknown field; this contract rejects fields it does not define",
            ));
        }
    }
    Ok(map)
}

pub(crate) fn sequence<'a>(
    value: &'a Value,
    path: &str,
    min: usize,
    max: usize,
) -> Result<&'a [Value], DocError> {
    let rows = value
        .as_array()
        .filter(|rows| (min..=max).contains(&rows.len()))
        .ok_or_else(|| DocError::document(path, format!("Expected {min}..{max} entries")))?;
    Ok(rows)
}

pub(crate) fn text<'a>(
    value: &'a Value,
    path: &str,
    min: usize,
    max: usize,
) -> Result<&'a str, DocError> {
    value
        .as_str()
        .filter(|value| (min..=max).contains(&value.trim().chars().count()))
        .ok_or_else(|| {
            DocError::document(path, format!("Expected {min}..{max} characters of text"))
        })
}

pub(crate) fn name(value: &Value, path: &str) -> Result<(), DocError> {
    let valid = value.as_str().is_some_and(|value| {
        Regex::new(r"^[a-z][a-z0-9_-]{0,63}$")
            .unwrap()
            .is_match(value)
    });
    if !valid {
        return Err(DocError::document(
            path,
            "Use a lowercase name of letters, digits, underscores or hyphens.",
        ));
    }
    Ok(())
}

pub(crate) fn utc(value: &Value, path: &str) -> Result<(), DocError> {
    let valid = value.as_str().is_some_and(|value| {
        Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$")
            .unwrap()
            .is_match(value)
    });
    if !valid {
        return Err(DocError::document(
            path,
            "Expected an ISO-8601 UTC timestamp, e.g. 2026-09-20T14:02:11Z",
        ));
    }
    Ok(())
}

pub(crate) fn choice<'a>(
    value: &'a Value,
    path: &str,
    values: &[&str],
) -> Result<&'a str, DocError> {
    value
        .as_str()
        .filter(|value| values.contains(value))
        .ok_or_else(|| DocError::document(path, format!("Expected one of: {}", values.join(", "))))
}

pub(crate) fn number(
    value: &Value,
    path: &str,
    min: f64,
    max: f64,
    strict: bool,
) -> Result<f64, DocError> {
    let value = value
        .as_f64()
        .filter(|value| value.is_finite())
        .ok_or_else(|| DocError::document(path, "Expected a finite number"))?;
    if value < min || (strict && value == min) || value > max {
        return Err(DocError::document(
            path,
            format!(
                "Value is outside the permitted range ({}{} .. {})",
                if strict { "above " } else { "" },
                min,
                max
            ),
        ));
    }
    Ok(value)
}

fn boolean(value: &Value, path: &str) -> Result<bool, DocError> {
    value
        .as_bool()
        .ok_or_else(|| DocError::document(path, "Expected true or false"))
}

pub(crate) struct Context {
    pub(crate) base: PathBuf,
    pub(crate) require_artifacts: bool,
    pub(crate) gates: Vec<Value>,
    pub(crate) unresolved: Vec<String>,
}

impl Context {
    pub(crate) fn artifact(&mut self, value: &Value, path: &str) -> Result<(), DocError> {
        let map = object(value, path, &["path", "sha256"], &[])?;
        let name = map["path"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| DocError::document(format!("{path}.path"), "Expected a file path"))?;
        let sha = map["sha256"]
            .as_str()
            .filter(|value| Regex::new(r"^[0-9a-f]{64}$").unwrap().is_match(value))
            .ok_or_else(|| {
                DocError::document(
                    format!("{path}.sha256"),
                    "Expected 64 lowercase hexadecimal characters",
                )
            })?;
        let resolved = self.base.join(name);
        if !crate::native_slice::resolver::is_file(&resolved) {
            if self.require_artifacts {
                return Err(DocError::named(
                    format!("{path}.path"),
                    format!("Missing artifact: {}", resolved.display()),
                    "missing_artifact",
                ));
            }
            self.unresolved.push(name.to_owned());
            return Ok(());
        }
        let actual = digest(&resolved)
            .map_err(|error| DocError::named(path, error.to_string(), "artifact_changed"))?;
        if actual != sha {
            return Err(DocError::named(
                format!("{path}.sha256"),
                format!(
                    "Artifact changed or disappeared: {} is {actual}",
                    resolved.display()
                ),
                "artifact_changed",
            ));
        }
        Ok(())
    }

    pub(crate) fn gate(&mut self, id: &str, ok: bool, detail: String) {
        self.gates.push(json!({"id":id,"ok":ok,"detail":detail}));
    }
}

pub fn export_verdict(report: &Value, sha: &Value) -> Result<(), String> {
    let Some(report) = report.as_object() else {
        return Err("Export report must be an object".to_owned());
    };
    let Some(intersections) = report.get("intersections").and_then(Value::as_object) else {
        return Err("Intersection report must be an object".to_owned());
    };
    if intersections.get("status") == Some(&json!("unchecked")) {
        return Err("Intersection query incomplete; re-run with open3d==0.19.0".to_owned());
    }
    let Some(gates) = report.get("gates").and_then(Value::as_object) else {
        return Err("Export gates are missing, failed, or unchecked".to_owned());
    };
    if ![
        "watertight",
        "outward_winding",
        "finite",
        "nondegenerate",
        "duplicate_faces",
        "self_intersections",
    ]
    .iter()
    .all(|key| gates.get(*key) == Some(&json!(true)))
        || gates.values().any(|value| value != true)
    {
        return Err("Export gates are missing, failed, or unchecked".to_owned());
    }
    if report.get("ok") != Some(&json!(true))
        || intersections.get("status") != Some(&json!("clear"))
    {
        return Err("Export or intersection check failed".to_owned());
    }
    if intersections.get("complete") != Some(&json!(true)) {
        return Err("Intersection query did not complete".to_owned());
    }
    if report.get("source_sha256") != Some(sha) {
        return Err("Export-check source SHA does not match the exported mesh".to_owned());
    }
    Ok(())
}

/// Keep older records readable while requiring evidence from the declared CAD tool.
pub(crate) fn validate_toolchain(value: &Value) -> Result<(), DocError> {
    let toolchain = match value.get("source").and_then(Value::as_str) {
        Some("solidcraft_cli") => object(value, "$.toolchain", &["solidcraft", "source"], &[])?,
        Some("importlib") => object(
            value,
            "$.toolchain",
            &["build123d", "source"],
            &["bd_warehouse", "augura", "build123d_mcp", "server"],
        )?,
        Some("mcp_version_tool") | None => object(
            value,
            "$.toolchain",
            &["build123d_mcp", "build123d"],
            &["bd_warehouse", "augura", "server", "source"],
        )?,
        Some(_) => {
            return Err(DocError::document(
                "$.toolchain.source",
                "Expected solidcraft_cli or importlib for new CAD evidence",
            ));
        }
    };
    for (key, value) in toolchain {
        text(value, &format!("$.toolchain.{key}"), 1, 64)?;
    }
    if let Some(version) = toolchain.get("solidcraft").and_then(Value::as_str)
        && !Regex::new(r"^[0-9][0-9A-Za-z.+_-]*$")
            .unwrap()
            .is_match(version)
    {
        return Err(DocError::document(
            "$.toolchain.solidcraft",
            "Supply the version from solidcraft-cli --version",
        ));
    }
    Ok(())
}

pub fn validate(path: &Path, require_artifacts: bool) -> Result<ValidatedCad, DocError> {
    let (source, data) = crate::docs_input::read_one(path)?;
    if data["schema"] != "3dp/cad-part/1" {
        return Err(DocError::input(
            "$.schema",
            "Rust document validation currently accepts 3dp/cad-part/1.",
            "unknown_schema",
        ));
    }
    let mut ctx = Context {
        base: source.parent().unwrap().to_path_buf(),
        require_artifacts,
        gates: Vec::new(),
        unresolved: Vec::new(),
    };
    object(
        &data,
        "$",
        &[
            "schema",
            "name",
            "created_utc",
            "source",
            "exports",
            "toolchain",
            "checks",
        ],
        &["brief", "parameters", "objects", "notes"],
    )?;
    name(&data["name"], "$.name")?;
    utc(&data["created_utc"], "$.created_utc")?;
    ctx.artifact(&data["source"], "$.source")?;
    if let Some(brief) = data.get("brief") {
        ctx.artifact(brief, "$.brief")?;
    }
    let mut formats = Vec::new();
    for (index, export) in sequence(&data["exports"], "$.exports", 1, 16)?
        .iter()
        .enumerate()
    {
        let label = format!("$.exports[{index}]");
        object(export, &label, &["format", "file"], &["object_name"])?;
        let format = choice(
            &export["format"],
            &format!("{label}.format"),
            &["step", "stl", "3mf", "dxf", "svg"],
        )?;
        formats.push(format.to_owned());
        ctx.artifact(&export["file"], &format!("{label}.file"))?;
        if let Some(value) = export.get("object_name") {
            text(value, &format!("{label}.object_name"), 1, 64)?;
        }
    }
    validate_toolchain(&data["toolchain"])?;
    if data["toolchain"]["source"] == "solidcraft_cli"
        && !data["source"]["path"].as_str().unwrap().ends_with(".sc")
    {
        return Err(DocError::document(
            "$.source.path",
            "Supply the editable Solidcraft .sc design that produced these exports",
        ));
    }
    let checks = object(
        &data["checks"],
        "$.checks",
        &["validate_passed"],
        &[
            "export_check",
            "printability",
            "measure",
            "manufacturing",
            "threshold_exceptions",
        ],
    )?;
    let validate_passed = boolean(&checks["validate_passed"], "$.checks.validate_passed")?;
    for key in ["export_check", "printability", "measure", "manufacturing"] {
        if let Some(value) = checks.get(key).filter(|value| !value.is_null()) {
            ctx.artifact(value, &format!("$.checks.{key}"))?;
        }
    }
    if let Some(reference) = checks.get("export_check").filter(|value| !value.is_null()) {
        let report_path = ctx.base.join(reference["path"].as_str().unwrap());
        if crate::native_slice::resolver::is_file(&report_path) {
            let report: Value = serde_json::from_slice(
                &crate::manufacturing::validation_reads::read(&report_path, 16 * 1024 * 1024)
                    .map_err(|error| {
                        DocError::named(
                            "$.checks.export_check",
                            error.to_string(),
                            "export_unclean",
                        )
                    })?,
            )
            .map_err(|error| {
                DocError::named("$.checks.export_check", error.to_string(), "export_unclean")
            })?;
            for export in data["exports"].as_array().unwrap() {
                if matches!(export["format"].as_str(), Some("stl" | "3mf")) {
                    export_verdict(&report, &export["file"]["sha256"]).map_err(|message| {
                        DocError::named("$.checks.export_check", message, "export_unclean")
                    })?;
                }
            }
        }
    }
    let empty = json!([]);
    let exceptions = sequence(
        checks.get("threshold_exceptions").unwrap_or(&empty),
        "$.checks.threshold_exceptions",
        0,
        32,
    )?;
    for (index, row) in exceptions.iter().enumerate() {
        let label = format!("$.checks.threshold_exceptions[{index}]");
        object(
            row,
            &label,
            &["feature", "value_mm", "threshold_mm", "why"],
            &["measurement"],
        )?;
        text(&row["feature"], &format!("{label}.feature"), 1, 100)?;
        let value = number(
            &row["value_mm"],
            &format!("{label}.value_mm"),
            0.0,
            1e4,
            true,
        )?;
        let threshold = number(
            &row["threshold_mm"],
            &format!("{label}.threshold_mm"),
            0.0,
            1e4,
            true,
        )?;
        text(&row["why"], &format!("{label}.why"), 20, 500)?;
        if value >= threshold {
            return Err(DocError::named(
                format!("{label}.value_mm"),
                format!(
                    "{value} is not below the threshold {threshold}; a feature that meets its threshold needs no exception"
                ),
                "not_an_exception",
            ));
        }
        if let Some(value) = row.get("measurement") {
            text(value, &format!("{label}.measurement"), 1, 300)?;
        }
    }
    let empty_map = json!({});
    let parameters = data
        .get("parameters")
        .unwrap_or(&empty_map)
        .as_object()
        .filter(|map| map.len() <= 64)
        .ok_or_else(|| DocError::document("$.parameters", "Expected 0..64 named entries"))?;
    for (key, value) in parameters {
        name(&json!(key), &format!("$.parameters.{key}"))?;
        number(value, &format!("$.parameters.{key}"), -1e6, 1e6, false)?;
    }
    for (index, value) in sequence(data.get("objects").unwrap_or(&empty), "$.objects", 0, 32)?
        .iter()
        .enumerate()
    {
        text(value, &format!("$.objects[{index}]"), 1, 64)?;
    }
    ctx.gate(
        "validity_gate_passed",
        validate_passed,
        "The recorded CAD validation must pass for the exported design.".to_owned(),
    );
    let meshes: Vec<_> = formats
        .iter()
        .filter(|format| matches!(format.as_str(), "stl" | "3mf"))
        .collect();
    ctx.gate(
        "mesh_export_independently_checked",
        meshes.is_empty()
            || checks
                .get("export_check")
                .is_some_and(|value| !value.is_null()),
        format!(
            "A mesh export ({}) needs kernel/mesh/check_export.py evidence",
            if meshes.is_empty() {
                "none".to_owned()
            } else {
                meshes
                    .iter()
                    .map(|value| value.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ),
    );
    ctx.gate(
        "printability_recorded",
        checks
            .get("printability")
            .is_some_and(|value| !value.is_null()),
        "Retain the printability report used to assess overhangs and bed fit.".to_owned(),
    );
    ctx.gate(
        "brief_linked",
        data.get("brief").is_some(),
        "A part with no brief has no acceptance criteria to be measured against".to_owned(),
    );
    ctx.gate(
        "step_exported",
        formats.iter().any(|format| format == "step"),
        "STEP is the interop format for the KiCad/enclosure handoff".to_owned(),
    );
    let exception_text = if exceptions.is_empty() {
        "none".to_owned()
    } else {
        exceptions
            .iter()
            .map(|row| {
                format!(
                    "{} {} < {} mm",
                    row["feature"].as_str().unwrap(),
                    row["value_mm"],
                    row["threshold_mm"]
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    ctx.gate("no_declared_threshold_violations",exceptions.is_empty(),
        format!("Declared exceptions only; measurement readiness is separate. Features below threshold: {exception_text}"));
    Ok(ValidatedCad {
        source,
        data,
        gates: ctx.gates,
        unresolved: ctx.unresolved,
    })
}
