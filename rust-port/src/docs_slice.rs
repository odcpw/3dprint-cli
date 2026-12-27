//! Normalized slice bundle contract, including hard Q2 temperature and Box refusals.

use crate::docs_cad::{Context, DocError, choice, name, number, object, sequence, text, utc};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub struct ValidatedSlice {
    pub source: PathBuf,
    pub data: Value,
    pub gates: Vec<Value>,
    pub unresolved: Vec<String>,
}

fn integer(value: &Value, path: &str, min: i64, max: i64) -> Result<i64, DocError> {
    let Some(value) = value.as_i64() else {
        return Err(DocError::document(path, "Expected a finite integer"));
    };
    if value < min || value > max {
        return Err(DocError::document(
            path,
            format!("Value is outside the permitted range ({min} .. {max})"),
        ));
    }
    Ok(value)
}

fn sha(value: &Value, path: &str) -> Result<(), DocError> {
    if !value
        .as_str()
        .is_some_and(|value| Regex::new(r"^[0-9a-f]{64}$").unwrap().is_match(value))
    {
        return Err(DocError::document(
            path,
            "Expected 64 lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn display_array(items: &[Value]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn box_mapping(value: &Value) -> Result<Vec<i64>, DocError> {
    let empty = json!([]);
    let mut tools = Vec::new();
    let mut seen = BTreeSet::new();
    let slot_pattern = Regex::new(r"^slot(?:[0-9]|1[0-5])$").unwrap();
    let refused = Regex::new(
        r"(?:^|[^a-z0-9])(?:glow|silk|tpu|tpe|pva|[a-z0-9]+[-_](?:cf|gf))(?:[^a-z0-9]|$)",
    )
    .unwrap();
    for (index, row) in sequence(
        value.get("box_mapping").unwrap_or(&empty),
        "$.box_mapping",
        0,
        16,
    )?
    .iter()
    .enumerate()
    {
        let label = format!("$.box_mapping[{index}]");
        object(
            row,
            &label,
            &["filament_index", "tool", "slot"],
            &["variable", "material", "colour"],
        )?;
        let filament = integer(
            &row["filament_index"],
            &format!("{label}.filament_index"),
            1,
            16,
        )?;
        let tool = integer(&row["tool"], &format!("{label}.tool"), 0, 15)?;
        if tool != filament - 1 {
            return Err(DocError::named(
                format!("{label}.tool"),
                format!(
                    "Filament index {filament} is T{}, not T{tool}: the slicer index, the tool number and value_t<n> are one chain (q2-limits.md §6.2)",
                    filament - 1
                ),
                "box_mapping_inconsistent",
            ));
        }
        if !seen.insert(tool) {
            return Err(DocError::document(
                format!("{label}.tool"),
                "Two rows map the same tool",
            ));
        }
        let valid_slot = row["slot"]
            .as_str()
            .is_some_and(|slot| slot_pattern.is_match(slot));
        if !valid_slot {
            return Err(DocError::document(
                format!("{label}.slot"),
                "Expected the save_variables value, 'slot0'..'slot15' — the string SAVE_VARIABLE VARIABLE=value_t<n> VALUE='slot<n>' actually carries",
            ));
        }
        if let Some(variable) = row.get("variable")
            && variable != &json!(format!("value_t{tool}"))
        {
            return Err(DocError::document(
                format!("{label}.variable"),
                format!("Expected value_t{tool}"),
            ));
        }
        for key in ["material", "colour"] {
            if let Some(value) = row.get(key) {
                text(value, &format!("{label}.{key}"), 1, 64)?;
            }
        }
        let frozen = &value["input_profiles"][tool as usize + 2]["material"];
        for material in [&row["material"], &frozen["name"], &frozen["type"]]
            .into_iter()
            .filter_map(Value::as_str)
        {
            let material = material.to_ascii_lowercase();
            if refused.is_match(&format!(" {material} ")) {
                return Err(DocError::named(
                    format!("{label}.material"),
                    format!(
                        "{} is on QIDI's own do-not-use-in-the-Box list (q2-limits.md §6.3): glow, some silk, fibre-reinforced CF/GF, TPU, TPE and PVA damage the tubes or jam the hub. Feed it directly as a single-material job instead",
                        material
                    ),
                    "material_refused_in_box",
                ));
            }
        }
        tools.push(tool);
    }
    Ok(tools)
}

pub fn validate(path: &Path, require_artifacts: bool) -> Result<ValidatedSlice, DocError> {
    let (source, data) = crate::docs_input::read_one(path)?;
    if data["schema"] == "3dp/native-slice-bundle/1" {
        // Native evidence has its own contract. It must never acquire a donor
        // label or borrow a donor's estimated duration/filament declarations.
        let package = crate::lowering::read_package(
            source.parent().unwrap(),
            &crate::deposition::Limits::default(),
        )
        .map_err(|e| DocError::document("$", format!("{}: {}", e.code, e.message)))?;
        return Ok(ValidatedSlice {
            source,
            data,
            gates: vec![
                json!({"id":"native_geometry","ok":package.audit.nominal_geometry_verified,"detail":"Exact-byte geometry, extrusion and subspan audit"}),
                json!({"id":"native_machine","ok":package.audit.complete,"detail":"Complete machine effects, source-bound intent and exact native output required"}),
            ],
            unresolved: package.audit.unresolved,
        });
    }
    if data["schema"] != "3dp/slice-bundle/1" {
        return Err(DocError::input(
            "$.schema",
            "Rust document validation currently accepts 3dp/cad-part/1 and 3dp/slice-bundle/1.",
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
            "route",
            "slicer_sha256",
            "slicer_bundle_binds",
            "gcode",
            "grams",
            "time_s",
            "layer_height",
            "bbox_mm",
            "print_start",
        ],
        &[
            "box_mapping",
            "gate_overridden",
            "pruned",
            "created_utc",
            "source_model",
            "slicer_version",
            "notes",
            "warning",
            "time_basis",
            "filament_changes",
            "input_profiles",
        ],
    )?;
    if data.get("input_profiles").is_some() {
        crate::slice_profiles::validate(&mut ctx, &data)?;
    }
    if let Some(value) = data.get("time_basis") {
        choice(
            value,
            "$.time_basis",
            &["model_only", "total_estimated", "unknown"],
        )?;
    }
    if let Some(value) = data
        .get("filament_changes")
        .filter(|value| !value.is_null())
    {
        integer(value, "$.filament_changes", 0, i64::MAX)?;
    }
    if let Some(value) = data.get("warning") {
        text(value, "$.warning", 1, 2000)?;
    }
    choice(
        &data["route"],
        "$.route",
        &["qidi_studio", "orca", "prusaslicer"],
    )?;
    sha(&data["slicer_sha256"], "$.slicer_sha256")?;
    let bundle = text(
        &data["slicer_bundle_binds"],
        "$.slicer_bundle_binds",
        1,
        300,
    )?;
    if let Some(value) = data.get("created_utc") {
        utc(value, "$.created_utc")?;
    }
    if let Some(value) = data.get("slicer_version") {
        text(value, "$.slicer_version", 1, 100)?;
    }
    let empty = json!([]);
    let pruned: Vec<_> = sequence(data.get("pruned").unwrap_or(&empty), "$.pruned", 0, 16)?
        .iter()
        .enumerate()
        .map(|(i, item)| text(item, &format!("$.pruned[{i}]"), 1, 200).map(str::to_owned))
        .collect::<Result<_, _>>()?;
    if pruned.iter().any(|item| {
        Path::new(item).file_name().is_some_and(|name| {
            matches!(
                name.to_str(),
                Some("summary.json" | "result.json" | "gate.txt")
            )
        })
    }) {
        return Err(DocError::named(
            "$.pruned",
            "One of summary.json, result.json or gate.txt is never pruned (A13): these make a superseded attempt readable",
            "not_prunable",
        ));
    }
    object(&data["gcode"], "$.gcode", &["path", "sha256"], &[])?;
    let gcode_name = data["gcode"]["path"].as_str().unwrap_or("");
    let gcode_pruned = pruned
        .iter()
        .any(|item| Path::new(item).file_name() == Path::new(gcode_name).file_name());
    if gcode_pruned {
        text(&data["gcode"]["path"], "$.gcode.path", 1, 300)?;
        sha(&data["gcode"]["sha256"], "$.gcode.sha256")?;
        ctx.unresolved.push(gcode_name.to_owned());
    } else {
        ctx.artifact(&data["gcode"], "$.gcode")?;
    }
    if let Some(value) = data.get("source_model") {
        ctx.artifact(value, "$.source_model")?;
    }
    let grams = number(&data["grams"], "$.grams", 0.0, 1e5, false)?;
    number(&data["time_s"], "$.time_s", 0.0, 1e7, true)?;
    number(&data["layer_height"], "$.layer_height", 0.0, 2.0, true)?;
    let bbox = sequence(&data["bbox_mm"], "$.bbox_mm", 3, 3)?;
    for (index, value) in bbox.iter().enumerate() {
        number(value, &format!("$.bbox_mm[{index}]"), 0.0, 1e4, true)?;
    }
    object(
        &data["print_start"],
        "$.print_start",
        &["bed", "hotend", "chamber", "source"],
        &[],
    )?;
    let start = &data["print_start"];
    let bed = number(&start["bed"], "$.print_start.bed", 0.0, 500.0, false)?;
    let hotend = number(&start["hotend"], "$.print_start.hotend", 0.0, 500.0, false)?;
    let chamber = if start["chamber"].is_null() {
        None
    } else {
        Some(number(
            &start["chamber"],
            "$.print_start.chamber",
            0.0,
            200.0,
            false,
        )?)
    };
    choice(
        &start["source"],
        "$.print_start.source",
        &["print_start", "mcodes"],
    )?;
    if bed > 125.0 {
        return Err(DocError::named(
            "$.print_start.bed",
            format!("{bed} C exceeds the firmware limit 125 C"),
            "temperature_refused",
        ));
    }
    if hotend > 375.0 {
        return Err(DocError::named(
            "$.print_start.hotend",
            format!("{hotend} C exceeds the firmware limit 375 C"),
            "temperature_refused",
        ));
    }
    if chamber.is_some_and(|value| value > 65.0) {
        return Err(DocError::named(
            "$.print_start.chamber",
            format!(
                "{} C would be silently clamped at 65 C; re-slice instead",
                chamber.unwrap()
            ),
            "temperature_refused",
        ));
    }
    let mut tools = box_mapping(&data)?;
    let overridden: Vec<_> = sequence(
        data.get("gate_overridden").unwrap_or(&empty),
        "$.gate_overridden",
        0,
        16,
    )?
    .iter()
    .enumerate()
    .map(|(i, item)| {
        name(item, &format!("$.gate_overridden[{i}]")).map(|()| item.as_str().unwrap().to_owned())
    })
    .collect::<Result<_, _>>()?;
    ctx.gate("zero_filament",grams>0.0,
        format!("grams {}: a zero means filament_density was unset, and the print gate would have no mass to show",data["grams"]));
    let fits = bbox[0].as_f64().unwrap() <= 270.0
        && bbox[1].as_f64().unwrap() <= 270.0
        && bbox[2].as_f64().unwrap() <= 256.0;
    ctx.gate(
        "bed_fit",
        fits,
        format!(
            "source-mesh extents {} against 270.0x270.0x256.0 mm",
            display_array(bbox)
        ),
    );
    tools.sort();
    let continuous = tools.iter().copied().eq(0..tools.len() as i64);
    let declared = if tools.is_empty() {
        "nothing, which asserts a single-material job".to_owned()
    } else {
        tools
            .iter()
            .map(|tool| format!("T{tool}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    ctx.gate("box_mapping_declared",continuous,format!(
        "A multi-tool job declares the whole filament-index -> T<n> -> slot table here, starting at T0 with no gaps; this one declares {declared}. Declaring is all this gate does: enable_box == 1 and each slot value are read back by q2-print before its print gate is rendered"));
    ctx.gate("provenance_recorded",bundle.contains('/'),format!(
        "slicer_sha256 is the digest of {bundle}; name the file by path (QIDI_STUDIO points at a 372-byte wrapper, not the 130 MB AppImage)"));
    let painted = !overridden.iter().any(|item| item == "painted_input");
    ctx.gate("painted_input",painted,format!(
        "ALLOW_PAINTED_3MF discarded the paint on a 3MF the Prusa route would have refused; q2-print's rendered gate must carry \"paint discarded by explicit override\". Overridden: {}",
        if overridden.is_empty(){"none".to_owned()}else{overridden.join(", ")}));
    Ok(ValidatedSlice {
        source,
        data,
        gates: ctx.gates,
        unresolved: ctx.unresolved,
    })
}
