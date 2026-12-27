//! Publish one exact, offline print authorisation after a rendered gate is answered.

use crate::docs_authorisation;
use crate::evidence::{digest, write_json};
use crate::foundation;
use crate::readiness;
use crate::repository;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct GateFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl GateFailure {
    pub(crate) fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

pub struct AuthoriseOptions {
    pub gcode: PathBuf,
    pub gate: PathBuf,
    pub confirmation: String,
    pub by: String,
    pub draft: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
}

fn read_json(path: &Path, what: &str) -> Result<Value, GateFailure> {
    let raw = fs::read(path).map_err(|error| {
        GateFailure::new(
            "missing_input",
            format!("cannot read {what} at {}: {error}", path.display()),
            2,
        )
    })?;
    serde_json::from_slice(&raw).map_err(|error| {
        GateFailure::new(
            "invalid_input",
            format!("{what} at {} is not JSON: {error}", path.display()),
            2,
        )
    })
}

fn hash(path: &Path) -> Result<String, GateFailure> {
    digest(path).map_err(|error| {
        GateFailure::new(
            "artifact_changed",
            format!("Cannot hash {}: {error}", path.display()),
            5,
        )
    })
}

pub(crate) fn now() -> String {
    if let Ok(raw) = std::env::var("SOURCE_DATE_EPOCH")
        && let Ok(seconds) = raw.parse::<i64>()
        && let Some(time) = DateTime::<Utc>::from_timestamp(seconds, 0)
    {
        return time.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    }
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn nonempty_path(path: &Path, what: &str) -> Result<(), GateFailure> {
    if path.is_file() {
        Ok(())
    } else {
        Err(GateFailure::new(
            "invalid_arguments",
            format!("no such {what}: {}", path.display()),
            2,
        ))
    }
}

pub(crate) fn confirmed(response: &str) -> bool {
    response.trim() == "--yes"
}

/// An omitted flag is interactive only. Never consume a pipe or other tool's output as approval.
pub fn answer(answer: Option<String>, gate: &Path) -> Result<String, GateFailure> {
    use std::io::IsTerminal;
    if let Some(answer) = answer {
        return Ok(answer);
    }
    let input = std::io::stdin();
    if !input.is_terminal() || !std::io::stderr().is_terminal() {
        return Err(GateFailure::new(
            "unconfirmed",
            "No interactive operator. Supply only the operator's exact response to this rendered gate with --confirmation=RESPONSE.",
            2,
        ));
    }
    let text = fs::read_to_string(gate)
        .map_err(|e| GateFailure::new("missing_input", e.to_string(), 2))?;
    eprintln!("{text}\nEnter the exact confirmation for this gate, or press Return to decline.");
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| GateFailure::new("unconfirmed", e.to_string(), 2))?;
    if fs::read(gate).ok().as_deref() != Some(text.as_bytes()) {
        return Err(GateFailure::new(
            "artifact_changed",
            "Gate changed while awaiting confirmation",
            5,
        ));
    }
    Ok(answer)
}

pub fn authorise(options: &AuthoriseOptions) -> Result<Value, GateFailure> {
    let response = options.confirmation.trim();
    if !confirmed(response) {
        return Err(GateFailure::new(
            "unconfirmed",
            format!(
                "the operator must respond with exactly --yes for this gate; {response:?} is not consent. Nothing was written, and nothing was started"
            ),
            2,
        ));
    }
    nonempty_path(&options.gcode, "G-code file")?;
    nonempty_path(&options.gate, "rendered gate")?;
    let out_dir = options
        .out_dir
        .as_deref()
        .unwrap_or_else(|| options.gate.parent().unwrap_or(Path::new(".")));
    if !out_dir.is_dir() {
        return Err(GateFailure::new(
            "invalid_arguments",
            format!("--out-dir is not a directory: {}", out_dir.display()),
            2,
        ));
    }
    let draft_path = options.draft.clone().unwrap_or_else(|| {
        options
            .gate
            .parent()
            .unwrap_or(Path::new("."))
            .join("authorisation.draft.json")
    });
    if !draft_path.is_file() {
        return Err(GateFailure::new(
            "invalid_arguments",
            format!(
                "no drafted authorisation at {}; 3dp gate render writes one only when every precondition holds",
                draft_path.display()
            ),
            2,
        ));
    }
    let draft = read_json(&draft_path, "the drafted authorisation")?;
    if !draft.is_object() {
        return Err(GateFailure::new(
            "invalid_input",
            format!(
                "{} is not a drafted authorisation object",
                draft_path.display()
            ),
            1,
        ));
    }
    if draft
        .get("blocked")
        .is_some_and(|value| value != false && !value.is_null())
        || draft.get("gcode").is_none()
    {
        return Err(GateFailure::new(
            "gate_blocked",
            "The draft is blocked or lacks a G-code binding; clear the gate and render again",
            1,
        ));
    }
    if draft["schema"] != "3dp/print-authorisation/1" {
        return Err(GateFailure::new(
            "invalid_input",
            "The draft is not a 3dp/print-authorisation/1 document",
            1,
        ));
    }
    if draft.get("confirmation").is_some() {
        return Err(GateFailure::new(
            "already_confirmed",
            "The draft already carries a confirmation block; an authorisation is written once",
            5,
        ));
    }
    let gate_sha = hash(&options.gate)?;
    let gcode_sha = hash(&options.gcode)?;
    if draft["gate"]["sha256"] != gate_sha {
        return Err(GateFailure::new(
            "artifact_changed",
            format!(
                "the draft was rendered from a different gate.txt: it binds {}, {} hashes to {gate_sha}",
                draft["gate"]["sha256"],
                options.gate.display()
            ),
            5,
        ));
    }
    if draft["gcode"]["sha256"] != gcode_sha {
        return Err(GateFailure::new(
            "artifact_changed",
            format!(
                "the draft describes a different file: it binds {}, {} hashes to {gcode_sha}",
                draft["gcode"]["sha256"],
                options.gcode.display()
            ),
            5,
        ));
    }
    let preconditions = draft["preconditions"].as_object().ok_or_else(|| {
        GateFailure::new("precondition_failed", "The draft has no preconditions", 1)
    })?;
    let unmet: Vec<_> = preconditions
        .iter()
        .filter(|(_, value)| *value != true)
        .map(|(key, _)| key.as_str())
        .collect();
    if !unmet.is_empty() {
        return Err(GateFailure::new(
            "precondition_failed",
            format!(
                "the drafted preconditions are not all true: {}. The gate may not even be offered while one is false",
                unmet.join(", ")
            ),
            1,
        ));
    }
    let final_path = out_dir.join("authorisation.json");
    if final_path.exists() {
        return Err(GateFailure::new(
            "already_exists",
            format!(
                "{} already exists. An authorisation is evidence, written once; render a new gate into a new attempt rather than overwriting it",
                final_path.display()
            ),
            5,
        ));
    }
    let selection = readiness::selection_check(&options.gcode, true);
    if selection["ok"] != true {
        return Err(GateFailure::new(
            "selected_slice",
            selection["detail"].as_str().unwrap_or("Selection invalid"),
            1,
        ));
    }
    let root = repository::root()
        .map_err(|error| GateFailure::new("missing_input", error.message, error.exit_code))?;
    let executable = std::env::current_exe()
        .map_err(|error| GateFailure::new("missing_input", error.to_string(), 3))?;
    let coverage = foundation::audit(
        &options.gcode,
        &executable,
        &root.join("profiles/thresholds-default.toml"),
    )
    .map_err(|error| GateFailure::new("model_island_foundations", error, 1))?;
    let foundation = foundation::gate_row(&coverage);
    if foundation["ok"] != true {
        return Err(GateFailure::new(
            "model_island_foundations",
            foundation["detail"]
                .as_str()
                .unwrap_or("Foundation unchecked"),
            1,
        ));
    }
    if let Some(name) = draft["bundle"]["path"].as_str() {
        let bundle_path = draft_path.parent().unwrap_or(Path::new(".")).join(name);
        let bundle = read_json(&bundle_path, "the drafted slice bundle")?;
        let diagnostics = foundation::slicer_warnings(
            &bundle_path
                .parent()
                .unwrap_or(Path::new("."))
                .join("slicer.log"),
            bundle["warning"].as_str().unwrap_or(""),
        )
        .map_err(|error| GateFailure::new("slicer_support_warnings", error, 1))?;
        if diagnostics["log_available"] != true
            || diagnostics["summary_warning"] != ""
            || diagnostics["support_warning_count"].as_u64().unwrap_or(0) > 0
        {
            return Err(GateFailure::new(
                "slicer_support_warnings",
                "Unresolved slicer support warnings; correct the slice and render a new gate.",
                1,
            ));
        }
    }
    let mut record = draft.clone();
    let timestamp = now();
    record["created_utc"] = json!(timestamp);
    record["confirmation"] = json!({"by":options.by,"response":response,"utc":timestamp});
    let pending = out_dir.join(format!(
        ".authorisation.json.{}.pending",
        std::process::id()
    ));
    write_json(&pending, &record).map_err(|error| {
        GateFailure::new(
            "already_exists",
            format!("Cannot publish validation candidate: {error}"),
            5,
        )
    })?;
    let validation = docs_authorisation::validate(&pending, true);
    let _ = fs::remove_file(&pending);
    let validated = validation.map_err(|error| {
        if error.code == "artifact_changed" {
            return GateFailure::new("artifact_changed", error.message, 5);
        }
        GateFailure::new(
            "invalid_document",
            format!(
                "the finished authorisation is not a valid 3dp/print-authorisation/1: {}",
                error.message
            ),
            1,
        )
    })?;
    let unmet: Vec<_> = validated
        .gates
        .iter()
        .filter(|gate| gate["ok"] != true)
        .map(|gate| gate["id"].as_str().unwrap_or("unknown"))
        .collect();
    if !unmet.is_empty() {
        return Err(GateFailure::new(
            "gates_unmet",
            format!(
                "The finished authorisation has unmet gates: {}",
                unmet.join(", ")
            ),
            1,
        ));
    }
    if hash(&options.gate)? != gate_sha || hash(&options.gcode)? != gcode_sha {
        return Err(GateFailure::new(
            "artifact_changed",
            "The rendered gate or G-code changed during authorisation",
            5,
        ));
    }
    write_json(&final_path, &record).map_err(|error| {
        GateFailure::new(
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                "already_exists"
            } else {
                "invalid_input"
            },
            error.to_string(),
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                5
            } else {
                2
            },
        )
    })?;
    Ok(json!({
        "authorisation":{"path":final_path,"sha256":hash(&final_path)?},
        "gate":{"path":options.gate,"sha256":gate_sha},
        "gcode":{"path":options.gcode,"sha256":gcode_sha},
        "draft":draft_path,
        "printer_filename":record["printer_filename"],
        "confirmation":{"by":options.by,"utc":timestamp},
        "validation":{"exit_code":0,"document":"3dp/print-authorisation/1","gates_unmet":[],
            "artifacts_unresolved":validated.unresolved,"error":null,"code":null},
        "printer_contacted":false,
        "note":"This document authorises a print. It does not start one: no path through 3dp gate reaches a printer, an upload or a heater."
    }))
}
