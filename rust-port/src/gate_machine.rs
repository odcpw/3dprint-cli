//! Offline machine command gates. No transport or printer control is provided here.
use crate::docs_cad::Context;
use crate::gate_authorise::{GateFailure, confirmed, now};
use crate::{docs_machine, evidence};
use serde_json::{Value, json};
use std::{fs, io, path::Path};

const TEXT: &str = "machine-gate.txt";
const DRAFT: &str = "machine-command.draft.json";
const FINAL: &str = "machine-command.json";

fn write_error(error: io::Error) -> GateFailure {
    if error.kind() == io::ErrorKind::AlreadyExists {
        GateFailure::new(
            "already_exists",
            "This command already has evidence. Use a new output directory.",
            5,
        )
    } else {
        GateFailure::new("write_evidence_failed", error.to_string(), 3)
    }
}

fn read(path: &Path) -> Result<Value, GateFailure> {
    let bytes = fs::read(path).map_err(|e| GateFailure::new("missing_input", e.to_string(), 2))?;
    serde_json::from_slice(&bytes).map_err(|e| GateFailure::new("invalid_input", e.to_string(), 2))
}

/// Stable across JSON formatting and object-key order. Quote free text so that newlines,
/// escapes and directives in a supplied description cannot create extra gate fields.
pub(crate) fn render_text(request: &Value, time: &Value) -> String {
    let mut req = request.clone();
    req.sort_all_objects();
    format!(
        "MACHINE COMMAND (one command only)\nRendered UTC  {}\nPrinter       {}\nPurpose       {}\nCommand       {}\nHeating (C)   {}\nMovement      {}\nDuration (s)  {}\nAbort         {}\nEnd state     {}\nNotes         {}\nReply with --yes for this exact command only. This does not authorise a print.\n",
        time,
        req["printer"],
        req["purpose"],
        req["command"].as_str().unwrap_or_default(),
        req["heats"],
        req["moves"],
        req["expected_duration_s"],
        req["abort"],
        req["leaves"],
        req["notes"]
    )
}

pub fn render(request: &Path, dir: &Path) -> Result<Value, GateFailure> {
    let mut data = read(request)?;
    let mut ctx = Context {
        base: dir.into(),
        require_artifacts: true,
        gates: vec![],
        unresolved: vec![],
    };
    docs_machine::validate_request(&data, &mut ctx).map_err(|e| {
        GateFailure::new(
            "invalid_document",
            format!("{}: {}", e.field, e.message),
            e.exit_code,
        )
    })?;
    if let Some(unmet) = ctx.gates.iter().find(|g| g["ok"] != true) {
        return Err(GateFailure::new(
            "gate_blocked",
            unmet["detail"].to_string(),
            1,
        ));
    }
    let time = json!(now());
    let text = render_text(&data, &time);
    fs::create_dir_all(dir).map_err(write_error)?;
    if dir.join(FINAL).exists() || dir.join(DRAFT).exists() {
        return Err(GateFailure::new(
            "already_exists",
            "Use a new directory for each command.",
            5,
        ));
    }
    crate::gate_render::save_text(&dir.join(TEXT), &text, false)?;
    data["schema"] = json!("3dp/machine-command/1");
    data["gate"] =
        json!({"path":TEXT,"sha256":evidence::digest_bytes(text.as_bytes()),"rendered_utc":time});
    evidence::write_json(&dir.join(DRAFT), &data).map_err(write_error)?;
    Ok(
        json!({"rendered":{"path":dir.join(TEXT),"sha256":data["gate"]["sha256"],"rendered_utc":time},
        "text":text,"draft":dir.join(DRAFT),"printer_contacted":false}),
    )
}

pub fn authorise(dir: &Path, response: Option<String>, by: &str) -> Result<Value, GateFailure> {
    let mut data = read(&dir.join(DRAFT))?;
    if data["gate"]["path"] != TEXT
        || ["created_utc", "confirmation", "readback", "result"]
            .iter()
            .any(|k| data.get(*k).is_some())
    {
        return Err(GateFailure::new(
            "invalid_document",
            "Expected an unanswered machine command draft.",
            1,
        ));
    }
    let response = crate::gate_authorise::answer(response, &dir.join(TEXT))?;
    if !confirmed(&response) {
        return Err(GateFailure::new(
            "unconfirmed",
            "The operator must answer --yes alone for this exact command.",
            2,
        ));
    }
    let time = now();
    data["created_utc"] = json!(time);
    data["confirmation"] = json!({"by":by,"response":response.trim(),"utc":time});
    let target = dir.join(FINAL);
    let validated = docs_machine::validate_value(target.clone(), &data, true).map_err(|e| {
        if e.code == "artifact_changed" {
            GateFailure::new("artifact_changed", e.message, 5)
        } else {
            GateFailure::new(
                "invalid_document",
                format!("{}: {}", e.field, e.message),
                e.exit_code,
            )
        }
    })?;
    if validated.gates.iter().any(|g| g["ok"] != true) {
        return Err(GateFailure::new(
            "gate_blocked",
            "A command gate did not pass.",
            1,
        ));
    }
    evidence::write_json(&target, &data).map_err(write_error)?;
    Ok(json!({"record":target,"gate":data["gate"],"printer_contacted":false,"dispatched":false}))
}
