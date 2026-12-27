//! Calibration, iteration and physical measurement document contracts.

use crate::docs_cad::{Context, DocError, choice, name, number, object, sequence, text, utc};
use crate::docs_input;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub struct ValidatedOther {
    pub source: PathBuf,
    pub schema: &'static str,
    pub records: usize,
    pub gates: Vec<Value>,
    pub unresolved: Vec<String>,
    pub summary: Option<Value>,
}

fn mapping<'a>(
    value: &'a Value,
    path: &str,
    min: usize,
    max: usize,
) -> Result<&'a serde_json::Map<String, Value>, DocError> {
    value
        .as_object()
        .filter(|m| (min..=max).contains(&m.len()))
        .ok_or_else(|| DocError::document(path, format!("Expected {min}..{max} named entries")))
}
fn boolean(value: &Value, path: &str) -> Result<bool, DocError> {
    value
        .as_bool()
        .ok_or_else(|| DocError::document(path, "Expected true or false"))
}
fn date(value: &Value, path: &str) -> Result<(), DocError> {
    if value
        .as_str()
        .is_some_and(|s| Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap().is_match(s))
    {
        Ok(())
    } else {
        Err(DocError::document(
            path,
            "Expected an ISO-8601 date, e.g. 2026-09-20",
        ))
    }
}
fn sha(value: &Value, path: &str) -> Result<(), DocError> {
    if value
        .as_str()
        .is_some_and(|s| Regex::new(r"^[0-9a-f]{64}$").unwrap().is_match(s))
    {
        Ok(())
    } else {
        Err(DocError::document(
            path,
            "Expected 64 lowercase hexadecimal characters",
        ))
    }
}
fn integer(value: &Value, path: &str, min: i64, max: i64) -> Result<(), DocError> {
    let Some(n) = value.as_i64() else {
        return Err(DocError::document(path, "Expected a finite integer"));
    };
    if !(min..=max).contains(&n) {
        return Err(DocError::document(
            path,
            format!("Value is outside the permitted range ({min} .. {max})"),
        ));
    }
    Ok(())
}

fn validate_calibration(ctx: &mut Context, data: &Value) -> Result<(), DocError> {
    object(
        data,
        "$",
        &[
            "schema",
            "printer",
            "material",
            "nozzle_mm",
            "process_family",
            "updated",
            "evidence",
            "slicer",
        ],
        &["klipper", "fit_defaults_mm", "notes"],
    )?;
    name(&data["printer"], "$.printer")?;
    name(&data["material"], "$.material")?;
    number(&data["nozzle_mm"], "$.nozzle_mm", 0.0, 5.0, true)?;
    text(&data["process_family"], "$.process_family", 1, 32)?;
    date(&data["updated"], "$.updated")?;
    for (i, item) in sequence(&data["evidence"], "$.evidence", 1, 32)?
        .iter()
        .enumerate()
    {
        let p = format!("$.evidence[{i}]");
        if item.is_object() {
            ctx.artifact(item, &p)?;
        } else {
            text(item, &p, 1, 300)?;
        }
    }
    const QIDI: &[&str] = &[
        "filament_flow_ratio",
        "pressure_advance",
        "xy_contour_compensation",
        "xy_hole_compensation",
        "filament_shrink",
        "elefant_foot_compensation",
        "enable_circle_compensation",
        "circle_compensation_manual_offset",
        "apply_top_surface_compensation",
    ];
    const ORCA: &[&str] = &[
        "filament_flow_ratio",
        "pressure_advance",
        "xy_contour_compensation",
        "xy_hole_compensation",
        "filament_shrink",
        "elefant_foot_compensation",
    ];
    const PRUSA: &[&str] = &[
        "xy_size_compensation",
        "elefant_foot_compensation",
        "filament_shrinkage_compensation_xy",
        "extrusion_multiplier",
    ];
    let mut allowed = BTreeSet::new();
    for key in QIDI.iter().chain(ORCA).chain(PRUSA) {
        allowed.insert(*key);
    }
    let all = allowed.iter().copied().collect::<Vec<_>>();
    let slicer = object(&data["slicer"], "$.slicer", &["route"], &all)?;
    let route = choice(
        &slicer["route"],
        "$.slicer.route",
        &["qidi_studio", "orca", "prusaslicer"],
    )?;
    let known = match route {
        "qidi_studio" => QIDI,
        "orca" => ORCA,
        _ => PRUSA,
    };
    let mut unknown = Vec::new();
    for (key, value) in slicer {
        if key == "route" {
            continue;
        }
        if route == "prusaslicer"
            && [
                "xy_hole_compensation",
                "xy_contour_compensation",
                "filament_shrink",
            ]
            .contains(&key.as_str())
        {
            return Err(DocError::named(
                format!("$.slicer.{key}"),
                format!(
                    "PrusaSlicer has no {key}; it offers only xy_size_compensation (verify against the installed slicer version). Record the value under the key the chosen slicer actually has."
                ),
                "wrong_slicer_key",
            ));
        }
        if !known.contains(&key.as_str()) {
            unknown.push(key.as_str());
        }
        if !(value.is_number() || value.is_string()) {
            return Err(DocError::document(
                format!("$.slicer.{key}"),
                "Expected a number or a slicer string such as \"100.2%\"",
            ));
        }
    }
    ctx.gate(
        "slicer_keys_known_for_route",
        unknown.is_empty(),
        format!(
            "Keys not recorded for route {route}: {}",
            if unknown.is_empty() {
                "none".to_owned()
            } else {
                unknown.join(", ")
            }
        ),
    );
    if let Some(klipper) = data.get("klipper").filter(|v| !v.is_null()) {
        for key in mapping(klipper, "$.klipper", 0, 32)?.keys() {
            name(&json!(key), &format!("$.klipper.{key}"))?;
        }
    }
    let fits = data.get("fit_defaults_mm").filter(|v| !v.is_null());
    if let Some(fits) = fits {
        for (key, value) in mapping(fits, "$.fit_defaults_mm", 0, 7)? {
            choice(
                &json!(key),
                &format!("$.fit_defaults_mm.{key}"),
                &[
                    "press",
                    "transition",
                    "sliding",
                    "free",
                    "moving",
                    "component",
                    "port",
                ],
            )?;
            number(value, &format!("$.fit_defaults_mm.{key}"), -1.0, 2.0, false)?;
        }
    }
    let evidence = data["evidence"].as_array().unwrap().iter().any(|item| {
        item.get("path")
            .and_then(Value::as_str)
            .or_else(|| item.as_str())
            .is_some_and(|s| s.contains("measurement"))
    });
    ctx.gate(
        "evidence_is_a_measurement",
        evidence,
        "Every compensation value needs the measurement record it came from".to_owned(),
    );
    ctx.gate(
        "fit_defaults_present",
        fits.is_some(),
        "Fit clearances belong here, validated by the tolerance coupon, not in CAD".to_owned(),
    );
    Ok(())
}

fn validate_iteration(
    ctx: &mut Context,
    data: &Value,
    previous: Option<i64>,
) -> Result<(), DocError> {
    object(
        data,
        "$",
        &[
            "schema",
            "seq",
            "utc",
            "design_id",
            "measurement",
            "rule",
            "verdict",
            "reason",
            "changes",
            "cad_changed",
            "next_action",
        ],
        &["cad_rev", "notes"],
    )?;
    integer(&data["seq"], "$.seq", 1, 10000)?;
    utc(&data["utc"], "$.utc")?;
    name(&data["design_id"], "$.design_id")?;
    if data["measurement"].is_object() {
        ctx.artifact(&data["measurement"], "$.measurement")?;
    } else {
        text(&data["measurement"], "$.measurement", 1, 300)?;
    }
    let rule = choice(
        &data["rule"],
        "$.rule",
        &[
            "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8", "R9", "R10", "pass",
        ],
    )?;
    let verdict = choice(
        &data["verdict"],
        "$.verdict",
        &[
            "reprint",
            "remeasure",
            "adjust_slicer",
            "adjust_firmware",
            "redesign",
            "accept",
        ],
    )?;
    text(&data["reason"], "$.reason", 1, 1000)?;
    let cad_changed = boolean(&data["cad_changed"], "$.cad_changed")?;
    text(&data["next_action"], "$.next_action", 1, 300)?;
    if let Some(rev) = data.get("cad_rev") {
        text(rev, "$.cad_rev", 1, 64)?;
    }
    let mut targets = BTreeSet::new();
    for (i, change) in sequence(&data["changes"], "$.changes", 0, 32)?
        .iter()
        .enumerate()
    {
        let p = format!("$.changes[{i}]");
        object(change, &p, &["target", "key", "from", "to"], &["file"])?;
        targets.insert(choice(
            &change["target"],
            &format!("{p}.target"),
            &["slicer", "klipper", "cad", "brief", "process"],
        )?);
        text(&change["key"], &format!("{p}.key"), 1, 100)?;
        for side in ["from", "to"] {
            let v = &change[side];
            if !(v.is_null() || v.is_number() || v.is_string() || v.is_boolean()) {
                return Err(DocError::document(
                    format!("{p}.{side}"),
                    "Expected a scalar value or null",
                ));
            }
        }
        if change["from"] == change["to"] {
            return Err(DocError::document(
                format!("{p}.to"),
                "A change that changes nothing is not a change",
            ));
        }
        if let Some(file) = change.get("file") {
            text(file, &format!("{p}.file"), 1, 300)?;
        }
    }
    if cad_changed && (targets.contains("slicer") || targets.contains("klipper")) {
        return Err(DocError::named(
            "$.cad_changed",
            "One variable per iteration: a CAD change and a compensation change never happen together (print-qa 10.1 rule 4)",
            "two_variables",
        ));
    }
    if verdict == "redesign" && !cad_changed && !data["changes"].as_array().unwrap().is_empty() {
        ctx.gate(
            "redesign_touches_cad",
            false,
            "A redesign verdict that changes only slicer keys is mislabelled".to_owned(),
        );
    }
    if let Some(previous) = previous {
        let actual = data["seq"].as_i64().unwrap();
        if actual != previous + 1 {
            return Err(DocError::named(
                "$.seq",
                format!(
                    "Append-only log: expected seq {}, found {actual}",
                    previous + 1
                ),
                "not_append_only",
            ));
        }
    }
    ctx.gate(
        "every_change_has_a_from",
        true,
        "Every changed key lists from and to, or the iteration is not reproducible".to_owned(),
    );
    ctx.gate(
        "one_variable_per_iteration",
        targets.len() <= 1,
        format!(
            "Changing {} in one iteration makes the next measurement unattributable",
            if targets.is_empty() {
                "nothing".to_owned()
            } else {
                targets.iter().copied().collect::<Vec<_>>().join(", ")
            }
        ),
    );
    let expected = match rule {
        "R1" | "R2" => "reprint",
        "R3" | "R10" => "remeasure",
        "R4" => "adjust_slicer",
        "R5" => "adjust_firmware",
        "R6" | "R7" | "R8" | "R9" => "redesign",
        _ => "accept",
    };
    ctx.gate(
        "verdict_matches_rule",
        verdict == expected,
        format!(
            "rule {rule} against verdict {verdict} (print-qa 10: the first matching rule wins)"
        ),
    );
    Ok(())
}

fn py_round4(value: f64) -> f64 {
    (value * 10000.0).round_ties_even() / 10000.0
}
fn validate_measurement(ctx: &mut Context, data: &Value) -> Result<Value, DocError> {
    object(
        data,
        "$",
        &[
            "schema",
            "id",
            "taken_utc",
            "part",
            "print",
            "instrument",
            "features",
        ],
        &["defects", "notes", "ambient_c", "readback", "stage"],
    )?;
    if let Some(stage) = data.get("stage") {
        choice(stage, "$.stage", crate::capture::store::PHOTO_STAGES)?;
    }
    name(&data["id"], "$.id")?;
    utc(&data["taken_utc"], "$.taken_utc")?;
    if let Some(readback) = data.get("readback") {
        object(
            readback,
            "$.readback",
            &["path", "sha256", "confirmed_utc"],
            &[],
        )?;
        utc(&readback["confirmed_utc"], "$.readback.confirmed_utc")?;
        ctx.artifact(
            &json!({"path":readback["path"],"sha256":readback["sha256"]}),
            "$.readback",
        )?;
        let expected = format!("{}.request.toml", data["id"].as_str().unwrap());
        if Path::new(readback["path"].as_str().unwrap_or(""))
            .file_name()
            .and_then(|s| s.to_str())
            != Some(&expected)
        {
            return Err(DocError::document(
                "$.readback.path",
                format!(
                    "Expected {expected}; a readback names the intake file it was rendered from, not another document"
                ),
            ));
        }
    }
    object(
        &data["part"],
        "$.part",
        &["design_id", "cad_rev"],
        &["cad_part", "params"],
    )?;
    name(&data["part"]["design_id"], "$.part.design_id")?;
    text(&data["part"]["cad_rev"], "$.part.cad_rev", 1, 64)?;
    if let Some(item) = data["part"].get("cad_part") {
        ctx.artifact(item, "$.part.cad_part")?;
    }
    if let Some(params) = data["part"].get("params") {
        for (key, value) in mapping(params, "$.part.params", 0, 64)? {
            name(&json!(key), &format!("$.part.params.{key}"))?;
            number(value, &format!("$.part.params.{key}"), -1e6, 1e6, false)?;
        }
    }
    let printed = &data["print"];
    object(
        printed,
        "$.print",
        &[
            "material",
            "nozzle_mm",
            "layer_height_mm",
            "calibration_ref",
        ],
        &[
            "authorisation",
            "gcode_sha256",
            "orientation",
            "bed_position_mm",
            "temps_c",
        ],
    )?;
    object(
        &printed["material"],
        "$.print.material",
        &["type"],
        &["vendor", "colour", "spool_id", "dried"],
    )?;
    text(&printed["material"]["type"], "$.print.material.type", 1, 32)?;
    if let Some(dried) = printed["material"].get("dried") {
        boolean(dried, "$.print.material.dried")?;
    }
    number(&printed["nozzle_mm"], "$.print.nozzle_mm", 0.0, 5.0, true)?;
    number(
        &printed["layer_height_mm"],
        "$.print.layer_height_mm",
        0.0,
        2.0,
        true,
    )?;
    text(
        &printed["calibration_ref"],
        "$.print.calibration_ref",
        1,
        300,
    )?;
    if let Some(item) = printed.get("authorisation") {
        ctx.artifact(item, "$.print.authorisation")?;
    }
    if let Some(item) = printed.get("gcode_sha256") {
        sha(item, "$.print.gcode_sha256")?;
    }
    if let Some(item) = printed.get("bed_position_mm") {
        for (i, v) in sequence(item, "$.print.bed_position_mm", 2, 2)?
            .iter()
            .enumerate()
        {
            number(
                v,
                &format!("$.print.bed_position_mm[{i}]"),
                0.0,
                270.0,
                false,
            )?;
        }
    }
    let instrument = &data["instrument"];
    object(
        instrument,
        "$.instrument",
        &["tool", "resolution_mm", "zeroed"],
        &["force_note"],
    )?;
    text(&instrument["tool"], "$.instrument.tool", 1, 64)?;
    number(
        &instrument["resolution_mm"],
        "$.instrument.resolution_mm",
        0.0,
        1.0,
        true,
    )?;
    let zeroed = boolean(&instrument["zeroed"], "$.instrument.zeroed")?;
    let mut identifiers = BTreeSet::new();
    let mut summary = Vec::new();
    for (i, feature) in sequence(&data["features"], "$.features", 1, 128)?
        .iter()
        .enumerate()
    {
        let p = format!("$.features[{i}]");
        object(
            feature,
            &p,
            &[
                "id",
                "kind",
                "axis",
                "nominal_mm",
                "measured_mm",
                "confidence",
            ],
            &["z_mm", "through", "derivation", "note", "instrument"],
        )?;
        name(&feature["id"], &format!("{p}.id"))?;
        let id = feature["id"].as_str().unwrap();
        if !identifiers.insert(id) {
            return Err(DocError::document(
                format!("{p}.id"),
                "Duplicate feature id",
            ));
        }
        let kind = choice(
            &feature["kind"],
            &format!("{p}.kind"),
            &["outer", "hole", "slot", "boss", "wall", "derived"],
        )?;
        let axis = choice(
            &feature["axis"],
            &format!("{p}.axis"),
            &["X", "Y", "Z", "XY"],
        )?;
        let nominal = number(
            &feature["nominal_mm"],
            &format!("{p}.nominal_mm"),
            0.0,
            1e4,
            true,
        )?;
        let confidence = choice(
            &feature["confidence"],
            &format!("{p}.confidence"),
            &["measured", "derived", "low_confidence"],
        )?;
        let readings = sequence(&feature["measured_mm"], &format!("{p}.measured_mm"), 1, 16)?;
        let mut values = Vec::new();
        for (j, value) in readings.iter().enumerate() {
            values.push(number(
                value,
                &format!("{p}.measured_mm[{j}]"),
                0.0,
                1e4,
                true,
            )?);
        }
        if confidence == "derived" && feature.get("derivation").is_none() {
            return Err(DocError::document(
                format!("{p}.derivation"),
                "A derived feature must show its arithmetic",
            ));
        }
        if confidence == "low_confidence" && feature.get("note").is_none() {
            return Err(DocError::document(
                format!("{p}.note"),
                "A low-confidence reading must say why (soft material, thin wall, force)",
            ));
        }
        if confidence == "measured" && readings.len() < 2 {
            return Err(DocError::document(
                format!("{p}.measured_mm"),
                "A measured feature needs at least two readings; one cannot show spread (private background reference not included)",
            ));
        }
        values.sort_by(f64::total_cmp);
        let len = values.len();
        let median = if len % 2 == 1 {
            values[len / 2]
        } else {
            (values[len / 2 - 1] + values[len / 2]) / 2.0
        };
        let spread = values[len - 1] - values[0];
        summary.push(json!({"id":id,"axis":axis,"kind":kind,"nominal_mm":feature["nominal_mm"],"median_mm":py_round4(median),"spread_mm":py_round4(spread),"error_mm":py_round4(median-nominal),"remeasure":spread>0.08 && confidence=="measured"}));
    }
    if let Some(defects) = data.get("defects") {
        for (i, defect) in sequence(defects, "$.defects", 0, 32)?.iter().enumerate() {
            let p = format!("$.defects[{i}]");
            object(
                defect,
                &p,
                &["code", "severity"],
                &["location", "photo", "note"],
            )?;
            text(&defect["code"], &format!("{p}.code"), 1, 64)?;
            choice(
                &defect["severity"],
                &format!("{p}.severity"),
                &["minor", "major", "fatal"],
            )?;
            if let Some(photo) = defect.get("photo") {
                ctx.artifact(photo, &format!("{p}.photo"))?;
            }
        }
    }
    let noisy = summary
        .iter()
        .filter(|r| r["remeasure"] == true)
        .map(|r| r["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    ctx.gate(
        "spread_within_instrument_limit",
        noisy.is_empty(),
        format!(
            "R3: spread above 0.08 mm is the instrument or the technique, not the print: {}",
            if noisy.is_empty() {
                "none".to_owned()
            } else {
                noisy.join(", ")
            }
        ),
    );
    ctx.gate(
        "instrument_zeroed",
        zeroed,
        "Zero the caliper at the start of every session (print-qa 3.1)".to_owned(),
    );
    let mut axes: BTreeMap<&str, BTreeSet<u64>> = BTreeMap::new();
    for (row, feature) in summary.iter().zip(data["features"].as_array().unwrap()) {
        if feature["confidence"] != "measured" {
            continue;
        }
        if row["kind"] == "outer" && ["X", "Y", "Z"].contains(&row["axis"].as_str().unwrap()) {
            axes.entry(row["axis"].as_str().unwrap())
                .or_default()
                .insert(row["nominal_mm"].as_f64().unwrap().to_bits());
        }
    }
    let weak = axes
        .iter()
        .filter(|(_, vals)| vals.len() < 2)
        .map(|(axis, _)| *axis)
        .collect::<Vec<_>>();
    ctx.gate("two_nominals_per_axis",weak.is_empty(),format!("Separating a constant offset from a scale error needs two different nominal sizes on the same axis (print-qa 5.1); single-nominal axes: {}",if weak.is_empty(){"none".to_owned()}else{weak.join(", ")}));
    let holes = data["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "hole" && row["confidence"] == "measured")
        .collect::<Vec<_>>();
    let hole_sizes = holes
        .iter()
        .map(|row| row["nominal_mm"].as_f64().unwrap().to_bits())
        .collect::<BTreeSet<_>>();
    ctx.gate(
        "two_hole_sizes",
        holes.is_empty() || hole_sizes.len() >= 2,
        "Two hole diameters separate a per-side offset from a proportional chord effect".to_owned(),
    );
    ctx.gate("calibration_record_named",printed["calibration_ref"].as_str().is_some_and(|s|!s.is_empty()),"Without cad_rev and the calibration record version, a measurement is not admissible (print-qa 10.1 rule 3)".to_owned());
    ctx.gate("readback_confirmed",data.get("readback").is_some(),format!("Every reading came through a transcription. readback {{path, sha256, confirmed_utc}} names the {}.request.toml that was read back and confirmed before this document was written (measurement-entry.md §1)",data["id"].as_str().unwrap()));
    Ok(json!({"features":summary}))
}

pub fn validate(path: &Path, require_artifacts: bool) -> Result<ValidatedOther, DocError> {
    let is_log = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("jsonl"));
    let (source, documents) = if is_log {
        let source = path.canonicalize().map_err(|e| {
            DocError::input(
                "document",
                format!("Cannot read {}: {e}", path.display()),
                "missing_file",
            )
        })?;
        let raw = fs::read_to_string(&source).map_err(|e| {
            DocError::input(
                "document",
                format!("Cannot read {}: {e}", path.display()),
                "unreadable_file",
            )
        })?;
        let mut docs = Vec::new();
        for (index, line) in raw.lines().enumerate() {
            if !line.trim().is_empty() {
                let value = serde_json::from_str(line).map_err(|e| {
                    DocError::input(
                        "document",
                        format!("Cannot parse {}: {e}", path.display()),
                        "invalid_json",
                    )
                })?;
                docs.push((index + 1, value));
            }
        }
        if docs.is_empty() {
            return Err(DocError::input(
                "document",
                format!("{} has no records", path.display()),
                "unreadable_file",
            ));
        }
        (source, docs)
    } else {
        let (source, data) = docs_input::read_one(path)?;
        (source, vec![(1, data)])
    };
    let mut ctx = Context {
        base: source.parent().unwrap().to_path_buf(),
        require_artifacts,
        gates: Vec::new(),
        unresolved: Vec::new(),
    };
    let mut schema = None;
    let mut summary = None;
    let mut previous = None;
    for (line, data) in &documents {
        let found = match data["schema"].as_str() {
            Some("3dp/measurement/1") => "3dp/measurement/1",
            Some("3dp/calibration/1") => "3dp/calibration/1",
            Some("3dp/iteration/1") => "3dp/iteration/1",
            _ => {
                return Err(DocError::input(
                    "$.schema",
                    format!(
                        "Unknown or missing schema {:?}; expected one of: 3dp/brief/1, 3dp/cad-part/1, 3dp/slice-bundle/1, 3dp/print-authorisation/1, 3dp/machine-command/1, 3dp/measurement/1, 3dp/calibration/1, 3dp/iteration/1",
                        data.get("schema")
                    ),
                    "unknown_schema",
                ));
            }
        };
        if schema.is_some_and(|s| s != found) {
            return Err(DocError::input(
                "$.schema",
                format!("line {line}: mixed schemas in one file"),
                "unknown_schema",
            ));
        }
        schema = Some(found);
        let result = match found {
            "3dp/measurement/1" => validate_measurement(&mut ctx, data).map(Some),
            "3dp/calibration/1" => validate_calibration(&mut ctx, data).map(|_| None),
            _ => validate_iteration(&mut ctx, data, previous).map(|_| None),
        };
        if let Err(mut e) = result {
            if documents.len() > 1 {
                e.field = format!("line {line}: {}", e.field);
            }
            return Err(e);
        }
        if let Ok(Some(value)) = result {
            summary = Some(value);
        }
        if found == "3dp/iteration/1" {
            previous = data["seq"].as_i64();
        } else if documents.len() > 1 {
            return Err(DocError::input(
                "$.schema",
                "Only 3dp/iteration/1 may appear as a .jsonl log",
                "unknown_schema",
            ));
        }
    }
    Ok(ValidatedOther {
        source,
        schema: schema.unwrap(),
        records: documents.len(),
        gates: ctx.gates,
        unresolved: ctx.unresolved,
        summary,
    })
}
