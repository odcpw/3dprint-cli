//! Offline validation of one reviewed machine command and its consent evidence.

use crate::docs_cad::{Context, DocError, choice, name, number, object, sequence, text, utc};
use chrono::DateTime;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub struct ValidatedMachine {
    pub source: PathBuf,
    pub gates: Vec<Value>,
    pub unresolved: Vec<String>,
}

pub(crate) fn boolean(value: &Value, path: &str) -> Result<bool, DocError> {
    value
        .as_bool()
        .ok_or_else(|| DocError::document(path, "Expected true or false"))
}

pub(crate) fn stamp(
    ctx: &mut Context,
    value: &Value,
    path: &str,
    key: &str,
) -> Result<(), DocError> {
    object(value, path, &["path", "sha256", key], &[])?;
    utc(&value[key], &format!("{path}.{key}"))?;
    ctx.artifact(
        &json!({"path":value["path"],"sha256":value["sha256"]}),
        path,
    )
}

pub(crate) fn moment(value: &Value, path: &str) -> Result<DateTime<chrono::FixedOffset>, DocError> {
    DateTime::parse_from_rfc3339(value.as_str().unwrap_or("")).map_err(|_| {
        DocError::document(
            path,
            "Expected an ISO-8601 UTC timestamp, e.g. 2026-09-20T14:02:11Z",
        )
    })
}

pub fn validate(path: &Path, require_artifacts: bool) -> Result<ValidatedMachine, DocError> {
    let (source, data) = crate::docs_input::read_one(path)?;
    validate_value(source, &data, require_artifacts)
}

pub(crate) fn validate_value(
    source: PathBuf,
    data: &Value,
    require_artifacts: bool,
) -> Result<ValidatedMachine, DocError> {
    if data["schema"] != "3dp/machine-command/1" {
        return Err(DocError::input(
            "$.schema",
            "Rust document validation expects 3dp/machine-command/1.",
            "unknown_schema",
        ));
    }
    let mut ctx = Context {
        base: source.parent().unwrap().to_path_buf(),
        require_artifacts,
        gates: Vec::new(),
        unresolved: Vec::new(),
    };
    utc(&data["created_utc"], "$.created_utc")?;
    if let Some(result) = data.get("result") {
        text(result, "$.result", 1, 500)?;
    }
    let request = request_fields(data);
    validate_request(&request, &mut ctx)?;
    if let Some(readback) = data.get("readback") {
        stamp(&mut ctx, readback, "$.readback", "confirmed_utc")?;
    }
    stamp(&mut ctx, &data["gate"], "$.gate", "rendered_utc")?;
    let confirmation = &data["confirmation"];
    object(
        confirmation,
        "$.confirmation",
        &["by", "response", "utc"],
        &[],
    )?;
    text(&confirmation["by"], "$.confirmation.by", 1, 100)?;
    let response = text(&confirmation["response"], "$.confirmation.response", 1, 500)?;
    utc(&confirmation["utc"], "$.confirmation.utc")?;
    if !crate::gate_authorise::confirmed(response) {
        return Err(DocError::named(
            "$.confirmation.response",
            "macro_authorised: every command that heats, moves or persists state carries its own explicit --yes for that command string. An approval given for another command, or for a print, is not consent for this one",
            "unconfirmed",
        ));
    }
    let rendered = moment(&data["gate"]["rendered_utc"], "$.gate.rendered_utc")?;
    if moment(&confirmation["utc"], "$.confirmation.utc")? < rendered {
        return Err(DocError::named(
            "$.confirmation.utc",
            format!(
                "Pre-emptive approval: the confirmation at {} predates the gate rendered at {}. A gate rendered after the answer is paperwork, not consent; render it again and ask again",
                confirmation["utc"].as_str().unwrap(),
                data["gate"]["rendered_utc"].as_str().unwrap()
            ),
            "preemptive_approval",
        ));
    }
    if moment(&data["created_utc"], "$.created_utc")? < rendered {
        return Err(DocError::named(
            "$.created_utc",
            format!(
                "Pre-emptive approval: this record was created at {}, before the gate at $.gate was rendered at {}",
                data["created_utc"].as_str().unwrap(),
                data["gate"]["rendered_utc"].as_str().unwrap()
            ),
            "preemptive_approval",
        ));
    }
    let expected = crate::gate_machine::render_text(&request, &data["gate"]["rendered_utc"]);
    if data["gate"]["sha256"] != crate::evidence::digest_bytes(expected.as_bytes()) {
        return Err(DocError::named(
            "$.gate",
            "Command or reviewed effects differ from the rendered machine gate. Render and confirm a new request.",
            "artifact_changed",
        ));
    }
    Ok(ValidatedMachine {
        source,
        gates: ctx.gates,
        unresolved: ctx.unresolved,
    })
}

fn request_fields(data: &Value) -> Value {
    let mut request = data.clone();
    if let Some(map) = request.as_object_mut() {
        for key in [
            "schema",
            "created_utc",
            "readback",
            "result",
            "gate",
            "confirmation",
        ] {
            map.remove(key);
        }
    }
    request
}

pub(crate) fn validate_request(data: &Value, ctx: &mut Context) -> Result<(), DocError> {
    object(
        data,
        "$",
        &[
            "printer",
            "command",
            "heats",
            "moves",
            "expected_duration_s",
            "abort",
            "leaves",
        ],
        &["purpose", "notes"],
    )?;

    let command = text(&data["command"], "$.command", 1, 500)?;
    if command.chars().any(char::is_control) {
        return Err(DocError::named(
            "$.command",
            "One reviewed command string per record: a multi-line script is a batch, and there is no batch approval. Write one record per command",
            "batch_command",
        ));
    }
    let head = command
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    if head.is_empty()
        || head.starts_with(';')
        || head.starts_with('N') && head.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
    {
        return Err(DocError::document(
            "$.command",
            "Supply one unnumbered command with a visible verb",
        ));
    }
    let verb = head.split(';').next().unwrap_or("");
    if [
        "PRINT_START",
        "SDCARD_PRINT_FILE",
        "M24",
        "RESUME",
        "RESTART_PRINT",
    ]
    .contains(&verb)
        || verb
            .strip_prefix("M24")
            .is_some_and(|tail| tail.starts_with(['S', 'P']))
    {
        return Err(DocError::named(
            "$.command",
            format!(
                "{head} starts a print. A machine-command gate describes a heat, a move and an abort path; it cannot show the file, the setpoints, the estimate and the footprint a print gate shows. Use 3dp/print-authorisation/1"
            ),
            "use_the_print_gate",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut hot = std::collections::BTreeMap::new();
    for (index, row) in sequence(&data["heats"], "$.heats", 0, 4)?
        .iter()
        .enumerate()
    {
        let label = format!("$.heats[{index}]");
        object(row, &label, &["component", "to_c"], &["from_c", "waits"])?;
        let component = choice(
            &row["component"],
            &format!("{label}.component"),
            &["bed", "hotend", "chamber", "box"],
        )?;
        if !seen.insert(component) {
            return Err(DocError::document(
                format!("{label}.component"),
                "Two rows heat the same component",
            ));
        }
        let to = number(&row["to_c"], &format!("{label}.to_c"), 0.0, 500.0, false)?;
        if let Some(value) = row.get("from_c") {
            number(value, &format!("{label}.from_c"), 0.0, 500.0, false)?;
        }
        if let Some(value) = row.get("waits") {
            boolean(value, &format!("{label}.waits"))?;
        }
        hot.insert(component, to);
    }
    for (index, movement) in sequence(&data["moves"], "$.moves", 0, 16)?
        .iter()
        .enumerate()
    {
        text(movement, &format!("$.moves[{index}]"), 1, 200)?;
    }
    number(
        &data["expected_duration_s"],
        "$.expected_duration_s",
        0.0,
        86400.0,
        true,
    )?;
    text(&data["abort"], "$.abort", 1, 300)?;
    text(&data["leaves"], "$.leaves", 1, 300)?;
    for key in ["purpose", "notes"] {
        if let Some(value) = data.get(key) {
            text(value, &format!("$.{key}"), 1, 500)?;
        }
    }
    if let Some(printer) = data.get("printer") {
        object(printer, "$.printer", &["id", "address"], &[])?;
        name(&printer["id"], "$.printer.id")?;
        let address = text(&printer["address"], "$.printer.address", 1, 200)?;
        if address.contains('@') || address.to_ascii_lowercase().contains("api_key") {
            return Err(DocError::document(
                "$.printer.address",
                "Never put credentials in an evidence document; host:port only",
            ));
        }
    }
    for (component, limit) in [("bed", 125.0), ("hotend", 375.0), ("chamber", 65.0)] {
        if let Some(&temperature) = hot.get(component)
            && temperature > limit
        {
            let message = if component == "chamber" {
                format!("{temperature} C would be silently clamped at {limit} C; re-slice instead")
            } else {
                format!("{temperature} C exceeds the firmware limit {limit} C")
            };
            return Err(DocError::named(
                format!("$.heats.{component}"),
                message,
                "temperature_refused",
            ));
        }
    }
    let targets = crate::docs_gcode::command_targets(command)
        .map_err(|msg| DocError::named("$.command", msg, "temperature_refused"))?;
    for event in &targets {
        let heater = event["heater"].as_str().unwrap();
        if hot.get(heater).copied() != event["target_c"].as_f64() {
            return Err(DocError::named(
                "$.heats",
                "Declare every heater and its exact target from the command",
                "temperature_refused",
            ));
        }
    }
    if matches!(
        verb,
        "G0" | "G00" | "G1" | "G01" | "G2" | "G3" | "G28" | "Z_TILT_ADJUST" | "BED_MESH_CALIBRATE"
    ) && data["moves"].as_array().unwrap().is_empty()
    {
        return Err(DocError::document(
            "$.moves",
            "Describe the motion this command requests",
        ));
    }
    let mut over = Vec::new();
    for (component, limit) in [("bed", 110.0), ("hotend", 370.0), ("chamber", 65.0)] {
        if let Some(&temperature) = hot.get(component)
            && temperature > limit
        {
            over.push(format!("{component} {temperature} C over {limit} C"));
        }
    }
    ctx.gate(
        "heats_within_working_ceiling",
        over.is_empty(),
        format!(
            "Working ceilings bed 110, hotend 370, chamber 65 C: {}",
            if over.is_empty() {
                "none".to_owned()
            } else {
                over.join(", ")
            }
        ),
    );
    ctx.gate(
        "printer_named",
        data.get("printer").is_some(),
        "A command record with no printer cannot be traced to the machine it was sent to"
            .to_owned(),
    );
    Ok(())
}
