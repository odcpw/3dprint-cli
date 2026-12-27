//! Print authorisation contract. Validation reads evidence but never contacts a printer.

use crate::docs_cad::{Context, DocError, choice, name, number, object, sequence, text, utc};
use crate::docs_machine::{boolean, moment, stamp};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct ValidatedAuthorisation {
    pub source: PathBuf,
    pub gates: Vec<Value>,
    pub unresolved: Vec<String>,
}

fn integer(value: &Value, path: &str, min: i64, max: i64, strict: bool) -> Result<i64, DocError> {
    let Some(value) = value.as_i64() else {
        return Err(DocError::document(path, "Expected a finite integer"));
    };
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

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
        Some(Value::Number(value)) => value.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::Bool(true)) => true,
    }
}

fn py_optional(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(value)) => value.to_owned(),
        Some(Value::Array(items)) => format!(
            "[{}]",
            items
                .iter()
                .map(|item| match item {
                    Value::String(s) => format!("'{s}'"),
                    _ => item.to_string(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Some(value) => value.to_string(),
    }
}

fn hard_temperature(value: &Value, path: &str, limit: f64, chamber: bool) -> Result<(), DocError> {
    if let Some(temp) = value.as_f64()
        && temp > limit
    {
        let message = if chamber {
            format!("{value} C would be silently clamped at {limit} C; re-slice instead")
        } else {
            format!("{value} C exceeds the firmware limit {limit} C")
        };
        return Err(DocError::named(path, message, "temperature_refused"));
    }
    Ok(())
}

const REVIEW: &str = "Review SHA-256  ";

/// Bind the exact displayed text to the unanswered draft. Only the digest of
/// the finished gate and the later operator response are unavailable at render.
pub(crate) fn seal(record: &Value, text: &str) -> String {
    let mut review = record.clone();
    if let Some(fields) = review.as_object_mut() {
        fields.remove("confirmation");
        fields.remove("created_utc");
    }
    if let Some(gate) = review["gate"].as_object_mut() {
        gate.remove("sha256");
    }
    review.sort_all_objects();
    let sha = crate::evidence::digest_bytes(format!("{text}\n{review}").as_bytes());
    format!("{text}{REVIEW}{sha}\n")
}

fn verify_review(ctx: &mut Context, data: &Value) -> Result<(), DocError> {
    sequence(&data["input_profiles"], "$.input_profiles", 1, 18)?;
    sequence(
        &data["temperature_schedule"],
        "$.temperature_schedule",
        3,
        100_000,
    )?;
    let path = |field: &str| ctx.base.join(data[field]["path"].as_str().unwrap());
    let gate = path("gate");
    if ctx.require_artifacts || gate.is_file() {
        let text = std::fs::read_to_string(&gate)
            .map_err(|e| DocError::named("$.gate", e.to_string(), "artifact_changed"))?;
        if !text
            .rsplit_once(REVIEW)
            .is_some_and(|(plain, _)| seal(data, plain) == text)
        {
            return Err(DocError::named(
                "$.gate",
                "Gate and authorisation details differ. Render a new gate and ask again.",
                "artifact_changed",
            ));
        }
    }
    let bundle = path("bundle");
    if ctx.require_artifacts || bundle.is_file() {
        let checked = crate::docs_slice::validate(&bundle, ctx.require_artifacts)?;
        let materials = crate::gate_render::material_rows(&checked.data)
            .map_err(|e| DocError::document("$.material", e.message))?;
        if checked.data["input_profiles"] != data["input_profiles"]
            || checked.data["gcode"]["sha256"] != data["gcode"]["sha256"]
            || checked.data["source_model"]["sha256"] != data["source_model"]["sha256"]
            || data["material"] != Value::Array(materials)
            || checked
                .gates
                .iter()
                .any(|g| g["ok"] != true && g["id"] != "painted_input")
        {
            return Err(DocError::named(
                "$.bundle",
                "Slice evidence differs from the gate",
                "artifact_changed",
            ));
        }
        ctx.unresolved.extend(checked.unresolved);
    }
    let gcode = path("gcode");
    if ctx.require_artifacts || gcode.is_file() {
        let schedule = crate::docs_gcode::temperature_schedule(
            &gcode,
            data["material"].as_array().unwrap().len(),
        )
        .map_err(|e| DocError::named("$.temperature_schedule", e, "temperature_refused"))?;
        if data["temperature_schedule"] != Value::Array(schedule) {
            return Err(DocError::named(
                "$.temperature_schedule",
                "Heater schedule differs from the G-code",
                "artifact_changed",
            ));
        }
    }
    Ok(())
}

pub fn validate(path: &Path, require_artifacts: bool) -> Result<ValidatedAuthorisation, DocError> {
    let (source, data) = crate::docs_input::read_one(path)?;
    if data["schema"] != "3dp/print-authorisation/1" {
        return Err(DocError::input(
            "$.schema",
            "Rust document validation expects 3dp/print-authorisation/1.",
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
            "created_utc",
            "gcode",
            "printer_filename",
            "remote",
            "printer",
            "print_start",
            "material",
            "bundle",
            "temperature_schedule",
            "input_profiles",
            "estimate",
            "footprint",
            "preconditions",
            "gate",
            "confirmation",
        ],
        &["source_model", "slicer", "warnings", "notes"],
    )?;
    utc(&data["created_utc"], "$.created_utc")?;
    ctx.artifact(&data["gcode"], "$.gcode")?;
    for key in ["source_model", "bundle"] {
        if let Some(value) = data.get(key) {
            ctx.artifact(value, &format!("$.{key}"))?;
        }
    }
    let filename = text(&data["printer_filename"], "$.printer_filename", 1, 200)?;
    if filename.contains(['/', '\\']) {
        return Err(DocError::document(
            "$.printer_filename",
            "The printer-side name is a filename, not a path; the Moonraker root belongs in remote.root",
        ));
    }
    if !filename.to_ascii_lowercase().ends_with(".gcode") {
        return Err(DocError::document(
            "$.printer_filename",
            "A job filename ends in .gcode",
        ));
    }
    if filename == "plate_1.gcode" {
        return Err(DocError::named(
            "$.printer_filename",
            "plate_1.gcode is what both slicer routes call every attempt. Uploaded under that name a second attempt overwrites the first on the printer and a gate rendered for one file would authorise the other; upload as <flat-name>-NNNN-<label>.gcode instead",
            "ambiguous_printer_filename",
        ));
    }
    let remote = &data["remote"];
    object(
        remote,
        "$.remote",
        &["filename"],
        &["root", "size_bytes", "modified"],
    )?;
    text(&remote["filename"], "$.remote.filename", 1, 300)?;
    if let Some(value) = remote.get("size_bytes") {
        integer(value, "$.remote.size_bytes", 0, i64::MAX, true)?;
    }
    let printer = &data["printer"];
    object(
        printer,
        "$.printer",
        &["id", "address", "klippy_state", "print_stats_state"],
        &["software_version"],
    )?;
    name(&printer["id"], "$.printer.id")?;
    let address = text(&printer["address"], "$.printer.address", 1, 200)?;
    if address.contains('@') || address.to_ascii_lowercase().contains("api_key") {
        return Err(DocError::document(
            "$.printer.address",
            "Never put credentials in an evidence document; host:port only",
        ));
    }
    choice(
        &printer["klippy_state"],
        "$.printer.klippy_state",
        &["ready", "startup", "shutdown", "error"],
    )?;
    choice(
        &printer["print_stats_state"],
        "$.printer.print_stats_state",
        &[
            "standby",
            "printing",
            "paused",
            "complete",
            "cancelled",
            "error",
        ],
    )?;
    let start = &data["print_start"];
    object(
        start,
        "$.print_start",
        &["bed_c", "hotend_c", "chamber_c", "extruder", "source"],
        &["chamber_source", "raw", "line_number", "conflicts"],
    )?;
    let bed = number(&start["bed_c"], "$.print_start.bed_c", 0.0, 500.0, false)?;
    let hotend = number(
        &start["hotend_c"],
        "$.print_start.hotend_c",
        0.0,
        500.0,
        false,
    )?;
    if !start["chamber_c"].is_null() {
        number(
            &start["chamber_c"],
            "$.print_start.chamber_c",
            0.0,
            200.0,
            false,
        )?;
    }
    integer(&start["extruder"], "$.print_start.extruder", 0, 15, false)?;
    choice(
        &start["source"],
        "$.print_start.source",
        &["print_start", "mcodes"],
    )?;
    if let Some(value) = start.get("chamber_source").filter(|value| !value.is_null()) {
        choice(
            value,
            "$.print_start.chamber_source",
            &["explicit", "macro_default", "mcode"],
        )?;
    }
    let empty = json!([]);
    let conflicts = sequence(
        start.get("conflicts").unwrap_or(&empty),
        "$.print_start.conflicts",
        0,
        16,
    )?;
    for (index, item) in conflicts.iter().enumerate() {
        text(item, &format!("$.print_start.conflicts[{index}]"), 1, 300)?;
    }
    let material = sequence(&data["material"], "$.material", 1, 16)?;
    for (index, row) in material.iter().enumerate() {
        let label = format!("$.material[{index}]");
        object(
            row,
            &label,
            &["tool", "name", "type"],
            &["box_slot", "grams", "colour"],
        )?;
        integer(&row["tool"], &format!("{label}.tool"), 0, 15, false)?;
        text(&row["name"], &format!("{label}.name"), 1, 100)?;
        text(&row["type"], &format!("{label}.type"), 1, 32)?;
        if let Some(slot) = row.get("box_slot").filter(|value| !value.is_null()) {
            integer(slot, &format!("{label}.box_slot"), 0, 15, false)?;
        }
        if let Some(colour) = row.get("colour") {
            text(colour, &format!("{label}.colour"), 1, 32)?;
        }
        if let Some(grams) = row.get("grams") {
            number(grams, &format!("{label}.grams"), 0.0, 1e5, false)?;
        }
    }
    let estimate = &data["estimate"];
    object(
        estimate,
        "$.estimate",
        &["print_time_s", "filament_g"],
        &["filament_m", "tool_changes", "source"],
    )?;
    number(
        &estimate["print_time_s"],
        "$.estimate.print_time_s",
        0.0,
        1e7,
        true,
    )?;
    number(
        &estimate["filament_g"],
        "$.estimate.filament_g",
        0.0,
        1e5,
        true,
    )?;
    if let Some(value) = estimate.get("tool_changes") {
        integer(value, "$.estimate.tool_changes", 0, 10000, false)?;
    }
    let footprint = &data["footprint"];
    object(
        footprint,
        "$.footprint",
        &["min_mm", "max_mm", "height_mm"],
        &[],
    )?;
    for key in ["min_mm", "max_mm"] {
        let values = sequence(&footprint[key], &format!("$.footprint.{key}"), 2, 2)?;
        for (index, value) in values.iter().enumerate() {
            number(
                value,
                &format!("$.footprint.{key}[{index}]"),
                -1e4,
                1e4,
                false,
            )?;
        }
    }
    let height = number(
        &footprint["height_mm"],
        "$.footprint.height_mm",
        0.0,
        1e4,
        true,
    )?;
    let preconditions = &data["preconditions"];
    object(
        preconditions,
        "$.preconditions",
        &["klippy_ready", "printer_idle", "remote_metadata_parsed"],
        &[],
    )?;
    for (key, value) in preconditions.as_object().unwrap() {
        boolean(value, &format!("$.preconditions.{key}"))?;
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
            "The operator's answer for this exact print must be --yes alone",
            "unconfirmed",
        ));
    }
    for (key, value) in preconditions.as_object().unwrap() {
        if value != true {
            return Err(DocError::named(
                format!("$.preconditions.{key}"),
                "The gate may not even be offered while this precondition is false",
                "precondition_failed",
            ));
        }
    }
    hard_temperature(&start["bed_c"], "$.print_start.bed_c", 125.0, false)?;
    hard_temperature(&start["hotend_c"], "$.print_start.hotend_c", 375.0, false)?;
    hard_temperature(&start["chamber_c"], "$.print_start.chamber_c", 65.0, true)?;
    let min = footprint["min_mm"].as_array().unwrap();
    let max = footprint["max_mm"].as_array().unwrap();
    let (x0, y0, x1, y1) = (
        min[0].as_f64().unwrap(),
        min[1].as_f64().unwrap(),
        max[0].as_f64().unwrap(),
        max[1].as_f64().unwrap(),
    );
    if x1 < x0 || y1 < y0 {
        return Err(DocError::document(
            "$.footprint.max_mm",
            "Footprint maximum is below its minimum",
        ));
    }
    if x0 < 0.0 || y0 < 0.0 || x1 > 270.0 || y1 > 270.0 || height > 256.0 {
        return Err(DocError::named(
            "$.footprint",
            "Footprint leaves the 270.0x270.0x256.0 mm build volume",
            "outside_build_volume",
        ));
    }
    if x0 < 11.0 && x1 > 0.0 && y0 < 16.0 && y1 > 0.0 {
        return Err(DocError::named(
            "$.footprint",
            "Footprint overlaps the excluded bed corner (0.0, 0.0, 11.0, 16.0)",
            "outside_build_volume",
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
    ctx.gate(
        "bed_within_working_ceiling",
        bed <= 110.0,
        format!(
            "bed {} C against working ceiling 110 C (spec 120, firmware 125)",
            start["bed_c"]
        ),
    );
    ctx.gate(
        "bed_within_vendor_spec",
        bed <= 120.0,
        format!("bed {} C against vendor spec 120 C", start["bed_c"]),
    );
    ctx.gate(
        "hotend_within_vendor_spec",
        hotend <= 370.0,
        format!("hotend {} C against vendor spec 370 C", start["hotend_c"]),
    );
    ctx.gate(
        "chamber_setpoint_explicit",
        start.get("chamber_source") == Some(&json!("explicit")),
        format!(
            "chamber source {}; a macro default is an assumption, not a setpoint the slicer wrote",
            py_optional(start.get("chamber_source"))
        ),
    );
    ctx.gate(
        "temperature_source_is_print_start",
        start["source"] == "print_start",
        "Temperatures read from bare M-codes mean PRINT_START is absent; the Q2 macro does levelling and meshing that the file then skips".to_owned(),
    );
    ctx.gate(
        "no_heating_conflicts",
        conflicts.is_empty(),
        format!(
            "PRINT_START and M140/M104 disagree: {}",
            if conflicts.is_empty() {
                "none".to_owned()
            } else {
                conflicts
                    .iter()
                    .map(|item| item.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ),
    );
    ctx.gate(
        "warnings_reviewed",
        !truthy(data.get("warnings")),
        format!(
            "Slicer warning_message must be empty or explicitly reviewed: {}",
            py_optional(data.get("warnings"))
        ),
    );
    ctx.gate(
        "single_material_or_box_declared",
        material.len() == 1
            || material
                .iter()
                .all(|row| row.get("box_slot").is_some_and(|slot| !slot.is_null())),
        "A multi-filament job must name a Box slot per tool, or it prints mono-colour".to_owned(),
    );
    let remote_name = remote["filename"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    ctx.gate(
        "printer_filename_matches",
        remote_name == filename,
        format!(
            "moonraker_files_metadata reported {}; this authorisation is for {}, and the start tool is called with that name",
            remote["filename"].as_str().unwrap(),
            filename
        ),
    );
    verify_review(&mut ctx, &data)?;
    Ok(ValidatedAuthorisation {
        source,
        gates: ctx.gates,
        unresolved: ctx.unresolved,
    })
}
