//! Offline print gate rendering from a retained slice and recorded printer facts.

use crate::docs_gcode;
use crate::evidence::digest;
use crate::foundation;
use crate::gate_authorise::GateFailure;
use crate::gate_derive;
use crate::readiness;
use crate::repository;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

pub struct RenderOptions {
    pub gcode: PathBuf,
    pub bundle: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub printer_filename: Option<String>,
    pub remote_metadata: Option<PathBuf>,
    pub printer_state: Option<PathBuf>,
    pub box_readback: Option<PathBuf>,
    pub rehearsal: bool,
    pub force: bool,
}

pub struct Rendered {
    pub payload: Value,
    pub text: String,
}

fn fail(code: &'static str, message: impl Into<String>, exit: i32) -> GateFailure {
    GateFailure::new(code, message, exit)
}

fn read_json(path: &Path, what: &str) -> Result<Value, GateFailure> {
    let raw = fs::read(path).map_err(|error| {
        fail(
            "missing_input",
            format!("cannot read {what} at {}: {error}", path.display()),
            1,
        )
    })?;
    serde_json::from_slice(&raw).map_err(|error| {
        fail(
            "invalid_input",
            format!("{what} at {} is not JSON: {error}", path.display()),
            1,
        )
    })
}

fn hash(path: &Path) -> Result<String, GateFailure> {
    digest(path).map_err(|error| fail("artifact_changed", error.to_string(), 5))
}

fn num(value: &Value) -> Result<f64, GateFailure> {
    value
        .as_f64()
        .ok_or_else(|| fail("invalid_input", "Expected a number in slice evidence", 1))
}

fn close_enough(actual: f64, claimed: f64, absolute: f64, fraction: f64) -> bool {
    (actual - claimed).abs() <= absolute.max(claimed.abs() * fraction)
}

fn check_rederived(derived: &Value, bundle: &Value) -> Result<(), GateFailure> {
    let mut problems = Vec::new();
    if let Some(time) = derived["time_s"].as_f64() {
        let claim = num(&bundle["time_s"])?;
        if !close_enough(time, claim, 60.0, 0.02) {
            problems.push(format!(
                "time re-derived from the file is {time:.0} s, the bundle says {claim:.0} s"
            ));
        }
    } else {
        problems.push("print time is not in the file and no M73 line gives it".to_owned());
    }
    if let Some(grams) = derived["grams"].as_f64() {
        let claim = num(&bundle["grams"])?;
        if !close_enough(grams, claim, 0.5, 0.02) {
            problems.push(format!(
                "mass re-derived from the file is {grams:.2} g, the bundle says {claim:.2} g"
            ));
        }
    } else {
        problems.push("filament mass is not in the file header (PrusaSlicer reports 0 g without filament_density)".to_owned());
    }
    if derived["min_mm"].is_null() {
        problems.push("no extruding move in the file, so it has no bed footprint".to_owned());
    } else {
        let min = derived["min_mm"]
            .as_array()
            .ok_or_else(|| fail("invalid_input", "Missing derived minimum", 1))?;
        let max = derived["max_mm"]
            .as_array()
            .ok_or_else(|| fail("invalid_input", "Missing derived maximum", 1))?;
        let bbox = bundle["bbox_mm"]
            .as_array()
            .ok_or_else(|| fail("invalid_input", "Missing slice bbox", 1))?;
        if bbox.len() < 2 {
            return Err(fail(
                "invalid_input",
                "Slice bbox has fewer than two axes",
                1,
            ));
        }
        let mut span = [num(&max[0])? - num(&min[0])?, num(&max[1])? - num(&min[1])?];
        let mut source = [num(&bbox[0])?, num(&bbox[1])?];
        span.sort_by(f64::total_cmp);
        source.sort_by(f64::total_cmp);
        let short: Vec<_> = span
            .iter()
            .zip(source.iter())
            .filter(|(a, b)| **a < **b - 1.0)
            .map(|(a, b)| format!("{a:.2} against {b:.2}"))
            .collect();
        if !short.is_empty() {
            problems.push(format!("the toolpath is narrower than the source mesh ({} mm), so this file does not draw that part", short.join("; ")));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(fail(
            "estimate_rederived",
            format!("estimate_rederived: {}", problems.join("; ")),
            1,
        ))
    }
}

fn hard_refusals(start: &Value, derived: &Value) -> Result<(), GateFailure> {
    let bed = start["bed_c"].as_f64().ok_or_else(|| fail("setpoints_unknown", "the gate needs a bed and a hotend setpoint and this file gives one of them as unknown; stop and say so rather than start", 1))?;
    let hotend = start["hotend_c"].as_f64().ok_or_else(|| fail("setpoints_unknown", "the gate needs a bed and a hotend setpoint and this file gives one of them as unknown; stop and say so rather than start", 1))?;
    if bed > 125.0 {
        return Err(fail(
            "temperature_refused",
            format!("bed {} C exceeds the firmware limit 125 C", start["bed_c"]),
            1,
        ));
    }
    if hotend > 375.0 {
        return Err(fail(
            "temperature_refused",
            format!(
                "hotend {} C exceeds the firmware limit 375 C",
                start["hotend_c"]
            ),
            1,
        ));
    }
    if let Some(chamber) = start["chamber_c"].as_f64()
        && chamber > 65.0
    {
        return Err(fail(
            "temperature_refused",
            format!(
                "chamber {} C would be silently clamped at 65 C; re-slice instead",
                start["chamber_c"]
            ),
            1,
        ));
    }
    if derived["min_mm"].is_null() {
        return Ok(());
    }
    let x0 = num(&derived["min_mm"][0])?;
    let y0 = num(&derived["min_mm"][1])?;
    let x1 = num(&derived["max_mm"][0])?;
    let y1 = num(&derived["max_mm"][1])?;
    if x0 < 0.0 || y0 < 0.0 || x1 > 270.0 || y1 > 270.0 {
        return Err(fail(
            "outside_build_volume",
            format!(
                "the toolpath {}-{} leaves the 270.0x270.0 mm bed",
                derived["min_mm"], derived["max_mm"]
            ),
            1,
        ));
    }
    if let Some(top) = derived["top_z_mm"].as_f64()
        && top > 256.0
    {
        return Err(fail(
            "outside_build_volume",
            format!("top layer Z {top} mm exceeds 256.0 mm"),
            1,
        ));
    }
    if x0 < 11.0 && x1 > 0.0 && y0 < 16.0 && y1 > 0.0 {
        return Err(fail(
            "outside_build_volume",
            "the toolpath overlaps the excluded bed corner (0.0, 0.0, 11.0, 16.0)",
            1,
        ));
    }
    Ok(())
}

/// Fast, offline checks of the refusal decisions exposed by `gate render`.
pub fn self_test() -> Value {
    let mut failed = Vec::new();
    let mut checks = 0;
    let mut check = |name: &str, ok: bool| {
        checks += 1;
        if !ok {
            failed.push(name.to_owned());
        }
    };
    let derived = json!({"time_s":1200.0,"grams":10.0,"min_mm":[10.0,10.0],"max_mm":[30.0,30.0]});
    let bundle = json!({"time_s":1200.0,"grams":10.0,"bbox_mm":[20.0,20.0]});
    check(
        "matching_estimates",
        check_rederived(&derived, &bundle).is_ok(),
    );
    let mut altered = bundle.clone();
    altered["time_s"] = json!(1400.0);
    check(
        "time_mismatch_refused",
        check_rederived(&derived, &altered).is_err(),
    );
    altered = bundle.clone();
    altered["grams"] = json!(12.0);
    check(
        "mass_mismatch_refused",
        check_rederived(&derived, &altered).is_err(),
    );
    altered = bundle.clone();
    altered["bbox_mm"] = json!([25.0, 25.0]);
    check(
        "missing_footprint_refused",
        check_rederived(&derived, &altered).is_err(),
    );
    let no_footprint = json!({"min_mm":null});
    let mut start = json!({"bed_c":60.0,"hotend_c":210.0,"chamber_c":30.0});
    check(
        "safe_setpoints",
        hard_refusals(&start, &no_footprint).is_ok(),
    );
    start["bed_c"] = json!(126.0);
    check(
        "bed_limit_refused",
        hard_refusals(&start, &no_footprint).is_err(),
    );
    start["bed_c"] = json!(60.0);
    start["hotend_c"] = json!(376.0);
    check(
        "hotend_limit_refused",
        hard_refusals(&start, &no_footprint).is_err(),
    );
    start["hotend_c"] = json!(210.0);
    start["chamber_c"] = json!(66.0);
    check(
        "chamber_limit_refused",
        hard_refusals(&start, &no_footprint).is_err(),
    );
    start["bed_c"] = Value::Null;
    check(
        "unknown_setpoint_refused",
        hard_refusals(&start, &no_footprint).is_err(),
    );
    json!({"checks":checks,"failed":failed})
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Array(v)) => !v.is_empty(),
        Some(Value::Object(v)) => !v.is_empty(),
        Some(Value::String(v)) => !v.is_empty(),
        Some(Value::Number(v)) => v.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::Bool(true)) => true,
    }
}

fn display(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(value)) => value.clone(),
        Some(value) => value.to_string(),
    }
}

fn py_repr(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(value)) => format!("'{value}'"),
        Some(value) => value.to_string(),
    }
}

fn py_list(value: &Value) -> String {
    let items = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
    format!(
        "[{}]",
        items
            .iter()
            .map(|v| match v {
                Value::String(s) => format!("'{s}'"),
                _ => v.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn row(id: &str, ok: bool, detail: impl Into<String>) -> Value {
    json!({"id":id,"ok":ok,"detail":detail.into()})
}

fn preconditions(printer: &Value, remote: Option<&Value>) -> Value {
    let idle = ["standby", "complete", "cancelled"]
        .contains(&printer["print_stats_state"].as_str().unwrap_or(""))
        && printer["virtual_sdcard_is_active"] == false;
    json!({
        "klippy_ready":printer["klippy_state"]=="ready",
        "printer_idle":idle,
        "remote_metadata_parsed":truthy(remote.and_then(|r| r.get("filename")))
    })
}

fn precondition_rows(printer: &Value, remote: Option<&Value>, conditions: &Value) -> Vec<Value> {
    let idle = printer["print_stats_state"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("unknown (the printer was not queried)");
    let sdcard = if printer["virtual_sdcard_is_active"].is_null() {
        "unrecorded".to_owned()
    } else if printer["virtual_sdcard_is_active"] == true {
        "True".to_owned()
    } else {
        "False".to_owned()
    };
    let state = printer["klippy_state"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("unknown (the printer was not queried)");
    let remote_name = remote.and_then(|r| r.get("filename"));
    vec![
        row(
            "klippy_ready",
            conditions["klippy_ready"] == true,
            format!("klippy_state {state}; moonraker_printer_info must have reported ready"),
        ),
        row(
            "printer_idle",
            conditions["printer_idle"] == true,
            format!(
                "print_stats={idle}, virtual_sdcard.is_active={sdcard}; the precondition needs both, and an unrecorded field is unknown rather than idle"
            ),
        ),
        row(
            "remote_metadata_parsed",
            conditions["remote_metadata_parsed"] == true,
            if truthy(remote_name) {
                format!("moonraker_files_metadata reported {}", py_repr(remote_name))
            } else {
                "no moonraker_files_metadata result was recorded, so nothing here proves the upload landed and Moonraker could read it".to_owned()
            },
        ),
    ]
}

fn soft_gates(
    start: &Value,
    bundle: &Value,
    remote: Option<&Value>,
    local_size: u64,
    filename: &str,
) -> Result<Vec<Value>, GateFailure> {
    let bed = num(&start["bed_c"])?;
    let hotend = num(&start["hotend_c"])?;
    let warning = bundle
        .get("warning")
        .filter(|v| truthy(Some(v)))
        .or_else(|| bundle.get("warnings"));
    let empty = json!([]);
    let mapping = bundle
        .get("box_mapping")
        .unwrap_or(&empty)
        .as_array()
        .ok_or_else(|| fail("invalid_input", "box_mapping is not a list", 1))?;
    let override_rows = bundle.get("gate_overridden").unwrap_or(&empty);
    let painted = override_rows
        .as_array()
        .is_some_and(|rows| rows.iter().any(|item| item == "painted_input"));
    let bbox = bundle["bbox_mm"]
        .as_array()
        .ok_or_else(|| fail("invalid_input", "Missing slice bbox", 1))?;
    if bbox.len() != 3 {
        return Err(fail("invalid_input", "Slice bbox needs three axes", 1));
    }
    let mut rows = vec![
        row(
            "temperature_source_is_print_start",
            start["source"] == "print_start",
            format!(
                "source {}; PRINT_START owns homing, Z_TILT_ADJUST, the bed mesh and every wait, and a file without it skips all of them",
                display(start.get("source"))
            ),
        ),
        row(
            "chamber_setpoint_explicit",
            start["chamber_source"] == "explicit",
            format!(
                "chamber_source {}; a macro default is an assumption, not a setpoint the slicer wrote",
                display(start.get("chamber_source"))
            ),
        ),
        row(
            "bed_within_working_ceiling",
            bed <= 110.0,
            format!("bed {} C against the 110 C working ceiling", start["bed_c"]),
        ),
        row(
            "bed_within_vendor_spec",
            bed <= 120.0,
            format!("bed {} C against the 120 C vendor spec", start["bed_c"]),
        ),
        row(
            "hotend_within_vendor_spec",
            hotend <= 370.0,
            format!(
                "hotend {} C against the 370 C vendor spec",
                start["hotend_c"]
            ),
        ),
        row(
            "no_heating_conflicts",
            !truthy(start.get("conflicts")),
            start["conflicts"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "none".to_owned()),
        ),
        row(
            "warnings_reviewed",
            !truthy(warning),
            if truthy(warning) {
                format!("slicer warning carried by the bundle: {}", display(warning))
            } else {
                "the bundle carries no unreviewed slicer warning".to_owned()
            },
        ),
        row(
            "single_material_or_box_declared",
            mapping.is_empty() || mapping.iter().all(|entry| truthy(entry.get("slot"))),
            if mapping.is_empty() {
                "single-material job, no Box mapping declared".to_owned()
            } else {
                format!("{} Box mapping rows, each naming a slot", mapping.len())
            },
        ),
    ];
    if let Some(remote) = remote {
        let size = remote.get("size");
        let size_num = size
            .and_then(Value::as_u64)
            .or_else(|| size.and_then(Value::as_str).and_then(|s| s.parse().ok()));
        rows.push(row(
            "file_arrived_intact",
            size_num == Some(local_size),
            format!(
                "remote size {} against local {local_size} bytes",
                display(size)
            ),
        ));
        let name = remote["filename"].as_str().unwrap_or("");
        rows.push(row("printer_filename_matches",name.rsplit('/').next()==Some(filename),format!("the printer reports {} and this block is for {}; the start tool is called with the second one, so a mismatch would start a different job from the one described above",py_repr(Some(&json!(name))),py_repr(Some(&json!(filename))))));
    }
    rows.push(row(
        "painted_input",
        !painted,
        if painted {
            "paint discarded by explicit override"
        } else {
            "no painted input was discarded"
        },
    ));
    rows.push(row(
        "bed_fit",
        bbox.iter()
            .zip([270.0, 270.0, 256.0])
            .all(|(v, limit)| v.as_f64().is_some_and(|n| n <= limit)),
        format!("source-mesh extents {} mm", py_list(&bundle["bbox_mm"])),
    ));
    rows.push(row(
        "zero_filament",
        num(&bundle["grams"])? > 0.0,
        format!("{} g", bundle["grams"]),
    ));
    Ok(rows)
}

fn now() -> String {
    if let Ok(raw) = std::env::var("SOURCE_DATE_EPOCH")
        && let Ok(seconds) = raw.parse::<i64>()
        && let Some(time) = DateTime::<Utc>::from_timestamp(seconds, 0)
    {
        return time.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    }
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn relative(target: &Path, base: &Path) -> PathBuf {
    let a: Vec<_> = target.components().collect();
    let b: Vec<_> = base.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0
        || a.iter().any(|part| matches!(part, Component::Prefix(_)))
            && b.iter().any(|part| matches!(part, Component::Prefix(_)))
            && a[0] != b[0]
    {
        return target.to_path_buf();
    }
    let mut result = PathBuf::new();
    for _ in common..b.len() {
        result.push("..");
    }
    for component in &a[common..] {
        result.push(component.as_os_str());
    }
    result
}

pub(crate) fn save_text(path: &Path, content: &str, force: bool) -> Result<(), GateFailure> {
    if path.is_symlink() {
        return Err(fail(
            "output_exists",
            "Refusing to overwrite a linked gate or draft",
            5,
        ));
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    if force {
        options.truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = options.open(path).map_err(|error| {
        fail(
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                "output_exists"
            } else {
                "invalid_input"
            },
            format!("Cannot write {}: {error}", path.display()),
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                5
            } else {
                2
            },
        )
    })?;
    file.write_all(content.as_bytes())
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    file.sync_all()
        .map_err(|error| fail("invalid_input", error.to_string(), 2))
}

fn save_json(path: &Path, value: &Value, force: bool) -> Result<(), GateFailure> {
    let mut body = serde_json::to_string_pretty(value)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    body.push('\n');
    save_text(path, &body, force)
}

fn format_temps(value: Option<&Value>) -> Result<String, GateFailure> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok("unknown - the printer was not queried".to_owned());
    };
    if let Some(text) = value.as_str() {
        if text.trim().is_empty() || text.chars().any(char::is_control) {
            return Err(fail(
                "invalid_input",
                "Supply current heater readings on a single line",
                1,
            ));
        }
        return Ok(text.to_owned());
    }
    let source = value
        .get("status")
        .filter(|item| item.is_object())
        .unwrap_or(value);
    let mut parts = Vec::new();
    for (key, label) in [
        ("extruder", "nozzle"),
        ("heater_bed", "bed"),
        ("heater_generic chamber", "chamber"),
        ("chamber", "chamber"),
    ] {
        if parts
            .iter()
            .any(|part: &String| part.starts_with(&format!("{label} ")))
        {
            continue;
        }
        let Some(reading) = source.get(key) else {
            continue;
        };
        let (now, target) = if let Some(row) = reading.as_object() {
            (row.get("temperature"), row.get("target"))
        } else if let Some(row) = reading.as_array().filter(|row| row.len() == 2) {
            (row.first(), row.get(1))
        } else {
            (None, None)
        };
        let (Some(now), Some(target)) = (now, target) else {
            break;
        };
        let (Some(now), Some(target)) = (now.as_f64(), target.as_f64()) else {
            break;
        };
        parts.push(format!("{label} {now}/{target} C"));
    }
    if parts.len() == 3 {
        return Ok(parts.join("  "));
    }
    Err(fail(
        "invalid_input",
        "Supply temps_now as formatted readings or a temperature map with current and target readings for nozzle, bed and chamber",
        1,
    ))
}

/// Tool order and material come from the frozen profiles. A slot assignment is
/// an independent claim that has to agree with the live-state snapshot.
pub(crate) fn material_rows(bundle: &Value) -> Result<Vec<Value>, GateFailure> {
    let profiles = bundle["input_profiles"].as_array().ok_or_else(|| {
        fail(
            "missing_input",
            "Missing frozen profiles. Slice a new attempt before requesting approval.",
            1,
        )
    })?;
    let mapping = bundle["box_mapping"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (tool, profile) in profiles
        .iter()
        .filter(|p| p.get("material").is_some())
        .enumerate()
    {
        let mut row = profile["material"].clone();
        let slot = mapping
            .iter()
            .find(|m| m["tool"] == tool)
            .and_then(|m| m["slot"].as_str());
        row["tool"] = json!(tool);
        row["box_slot"] = json!(
            slot.and_then(|s| s.strip_prefix("slot"))
                .and_then(|n| n.parse::<u8>().ok())
        );
        if mapping.is_empty() {
            row["grams"] = bundle["grams"].clone();
        }
        rows.push(row);
    }
    if rows.is_empty()
        || (!mapping.is_empty()
            && (rows.len() != mapping.len() || rows.iter().any(|m| m["box_slot"].is_null())))
    {
        return Err(fail(
            "missing_input",
            "Each tool needs an identified material and an unambiguous feed path.",
            1,
        ));
    }
    Ok(rows)
}

fn box_matches(material: &[Value], snapshot: Option<&Value>) -> bool {
    let Some(data) = snapshot else {
        return false;
    };
    let data = data.get("result").unwrap_or(data);
    let vars = &data.get("status").unwrap_or(data)["save_variables"]["variables"];
    vars["enable_box"] == 1
        && material
            .iter()
            .all(|m| vars[format!("value_t{}", m["tool"])] == format!("slot{}", m["box_slot"]))
}

fn estimate_provenance(derived: &Value) -> String {
    let time = derived["time_source"].as_str().unwrap_or("unknown source");
    let mass = derived["grams_source"].as_str().unwrap_or("unknown source");
    let read = if time == mass {
        format!("this file's own {time}")
    } else {
        format!("this file's own {time} and {mass}")
    };
    format!(
        "time and mass read from {read}, footprint integrated from its extruding moves, all checked against the bundle"
    )
}

#[allow(clippy::too_many_arguments)]
fn render_text(
    bundle: &Value,
    start: &Value,
    derived: &Value,
    printer: &Value,
    gates: &[Value],
    notes: &[String],
    filename: &str,
    local_size: u64,
    gcode_sha: &str,
    material_line: &str,
    rehearsal: bool,
) -> Result<String, GateFailure> {
    let address = printer["address"].as_str().unwrap_or("not configured");
    let mut lines = Vec::new();
    if rehearsal {
        lines.push(
            "PRINT REHEARSAL - NOT A GATE, NOTHING WAS SENT, NOTHING MAY BE STARTED".to_owned(),
        );
        lines.push(format!("  Printer       : {address}"));
    } else {
        lines.push(format!("PRINT CONFIRMATION - QIDI Q2 @ {address}"));
    }
    lines.push(format!(
        "  Job file      : {filename}  ({local_size} B, sha256 {gcode_sha})"
    ));
    lines.push(format!(
        "  Source model  : {}  bbox {} mm",
        bundle["source_model"]["path"].as_str().unwrap_or("unknown"),
        bundle["bbox_mm"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| num(value).map(|n| n.to_string()))
            .collect::<Result<Vec<_>, _>>()?
            .join("x")
    ));
    lines.push(format!(
        "  Sliced by     : {}  route {}  binds {}",
        bundle["slicer_version"]
            .as_str()
            .or_else(|| bundle["route"].as_str())
            .unwrap_or("unknown"),
        display(bundle.get("route")),
        display(bundle.get("slicer_bundle_binds"))
    ));
    lines.push(format!(
        "  Printer state : klippy={}  print_stats={}",
        printer["klippy_state"].as_str().unwrap_or("unknown"),
        printer["print_stats_state"].as_str().unwrap_or("unknown")
    ));
    lines.push(format!(
        "  Temps now     : {}",
        printer["temps_now"]
            .as_str()
            .unwrap_or("unknown - the printer was not queried")
    ));
    let setpoint_line = start["print_start"]["raw"]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "BED={} HOTEND={} CHAMBER={} (no PRINT_START line; read from M-codes)",
                display(start.get("bed_c")),
                display(start.get("hotend_c")),
                display(start.get("chamber_c"))
            )
        });
    lines.push(format!(
        "  Job setpoints : {setpoint_line}   (chamber source {})",
        display(start.get("chamber_source"))
    ));
    for event in start["temperature_schedule"].as_array().unwrap() {
        let tool = event["tool"]
            .as_u64()
            .map(|i| format!(" T{i}"))
            .unwrap_or_default();
        lines.push(format!(
            "  Line {}  {}{} {} C",
            event["line"],
            event["heater"].as_str().unwrap(),
            tool,
            event["target_c"]
        ));
    }
    let mut tool = 0;
    for profile in bundle["input_profiles"].as_array().unwrap() {
        let mut label = profile["role"].as_str().unwrap().to_owned();
        if profile.get("material").is_some() {
            label.push_str(&format!(" T{tool}"));
            tool += 1;
        }
        lines.push(format!(
            "  Profile {label}  {}  SHA-256 {}",
            profile["path"].as_str().unwrap(),
            profile["sha256"].as_str().unwrap()
        ));
    }
    lines.push(format!("  Material      : {material_line}"));
    let seconds = derived["time_s"].as_f64().unwrap_or(0.0).round_ties_even() as u64;
    let changes = if bundle["box_mapping"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        "not recorded in the bundle; read the slicer preview"
    } else {
        "0, single material"
    };
    lines.push(format!("  Estimate      : {:02}:{:02}:{:02}  |  filament {:.2} g  |  layers {}  |  tool changes {changes}  ({})",seconds/3600,(seconds%3600)/60,seconds%60,num(&derived["grams"] )?,derived["layers"],estimate_provenance(derived)));
    let (x0, y0, x1, y1) = (
        num(&derived["min_mm"][0])?,
        num(&derived["min_mm"][1])?,
        num(&derived["max_mm"][0])?,
        num(&derived["max_mm"][1])?,
    );
    lines.push(format!("  Bed footprint : {:.1}x{:.1} mm at {x0:.1},{y0:.1}  (within 270x270 mm, clear of the 11x16 mm excluded corner at 0,0)",x1-x0,y1-y0));
    lines.push(format!(
        "  Top layer Z   : {} mm of toolpath against a source height of {} mm",
        display(derived.get("top_z_mm")),
        num(&bundle["bbox_mm"][2])?
    ));
    for gate in gates {
        let mark = if gate["ok"] == true { "ok  " } else { "UNMET" };
        lines.push(format!(
            "  [{mark}] {}: {}",
            gate["id"].as_str().unwrap_or(""),
            gate["detail"].as_str().unwrap_or("")
        ));
    }
    for note in notes {
        lines.push(format!("  note          : {note}"));
    }
    if rehearsal {
        lines.push(
            "This is a rehearsal against a file on disk. No printer was contacted, no".to_owned(),
        );
        lines.push(
            "authorisation record was drafted, and answering it authorises nothing.".to_owned(),
        );
    } else if gates.iter().any(|gate| gate["ok"] != true) {
        lines.push(
            "BLOCKED: at least one row above is UNMET. Clear it and render again; do not"
                .to_owned(),
        );
        lines.push("answer this block.".to_owned());
    } else {
        lines.push(
            "Approve this exact physical print? Reply with --yes alone. Recording approval does not start the printer."
                .to_owned(),
        );
    }
    Ok(lines.join("\n") + "\n")
}

#[allow(clippy::too_many_arguments)]
fn draft(
    bundle: &Value,
    start: &Value,
    derived: &Value,
    printer: &Value,
    remote: Option<&Value>,
    conditions: &Value,
    material: &[Value],
    filename: &str,
    local_size: u64,
    gcode_rel: &Path,
    gcode_sha: &str,
    bundle_rel: &Path,
    bundle_sha: &str,
    gate_sha: &str,
    rendered_utc: &str,
) -> Result<Value, GateFailure> {
    let mut printer_row = json!({"id":printer["id"],"address":printer["address"],"klippy_state":printer["klippy_state"],"print_stats_state":printer["print_stats_state"]});
    if truthy(printer.get("software_version")) {
        printer_row["software_version"] = printer["software_version"].clone();
    }
    let gcode_rel = gcode_rel.to_string_lossy().to_string();
    let mut record = json!({
        "schema":"3dp/print-authorisation/1","created_utc":rendered_utc,
        "gcode":{"path":gcode_rel,"sha256":gcode_sha},
        "printer_filename":filename,
        "remote":{"filename":remote.and_then(|r|r.get("filename")).cloned().unwrap_or(json!(filename)),
            "root":remote.and_then(|r|r.get("root")).cloned().unwrap_or(json!("gcodes")),
            "size_bytes":remote.and_then(|r|r.get("size")).and_then(Value::as_u64).unwrap_or(local_size),
            "modified":remote.and_then(|r|r.get("modified_utc")).cloned().unwrap_or(json!(rendered_utc))},
        "printer":printer_row,
        "print_start":{"bed_c":start["bed_c"],"hotend_c":start["hotend_c"],"chamber_c":start["chamber_c"],
            "extruder":start["extruder"].as_i64().unwrap_or(0),"source":start["source"],
            "chamber_source":start["chamber_source"],"raw":start["print_start"]["raw"],
            "line_number":start["print_start"]["line_number"],"conflicts":start["conflicts"]},
        "material":material,
        "temperature_schedule":start["temperature_schedule"],
        "input_profiles":bundle["input_profiles"],
        "estimate":{"print_time_s":num(&derived["time_s"])?.round_ties_even() as i64,
            "filament_g":(num(&derived["grams"])?*1000.0).round_ties_even()/1000.0,
            "source":format!("3dp gate on {gcode_rel}: {}",estimate_provenance(derived))},
        "footprint":{"min_mm":derived["min_mm"],"max_mm":derived["max_mm"],"height_mm":bundle["bbox_mm"][2]},
        "preconditions":conditions,
        "bundle":{"path":bundle_rel.to_string_lossy(),"sha256":bundle_sha},
        "gate":{"path":"gate.txt","sha256":gate_sha,"rendered_utc":rendered_utc}
    });
    if truthy(bundle["source_model"].get("sha256")) {
        record["source_model"] = bundle["source_model"].clone();
    }
    Ok(record)
}

/// The FS03 advisory rows of a native package (I10): the captured macro
/// runtime effects its lowering audit reports but never blocks on. They are
/// read from the package's own `audit.json` member, whose bytes must hash to
/// the manifest's member digest, and are rendered as `[advisory]` lines. They
/// are not gate rows: they cannot clear, add or replace an UNMET row, and the
/// trailer is decided by the gate rows alone. The manifest is re-read here, so
/// its bytes must still hash to the package digest readiness replayed.
fn native_advisory_rows(
    attempt: &Path,
    manifest: &Path,
    package_sha: &str,
) -> Result<(Value, Vec<String>), GateFailure> {
    const MAX_AUDIT_BYTES: u64 = 64 * 1024 * 1024;
    let manifest_bytes = fs::read(manifest).map_err(|error| {
        fail(
            "native_provenance",
            format!(
                "cannot read the native package manifest at {}: {error}",
                manifest.display()
            ),
            1,
        )
    })?;
    if crate::evidence::digest_bytes(&manifest_bytes) != package_sha {
        return Err(fail(
            "artifact_changed",
            "Native package manifest changed after its replay",
            5,
        ));
    }
    let manifest: Value = serde_json::from_slice(&manifest_bytes).map_err(|error| {
        fail(
            "native_provenance",
            format!("native package manifest is not JSON: {error}"),
            1,
        )
    })?;
    let member = &manifest["members"]["audit.json"];
    let (Some(relative), Some(expected), Some(size)) = (
        member["path"].as_str(),
        member["sha256"].as_str(),
        member["bytes"].as_u64(),
    ) else {
        return Err(fail(
            "native_provenance",
            "Native package manifest binds no audit.json member",
            1,
        ));
    };
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || size > MAX_AUDIT_BYTES
    {
        return Err(fail(
            "native_provenance",
            "Native audit.json member must be a bounded relative path inside the attempt",
            1,
        ));
    }
    let path = attempt.join(relative);
    let bytes = fs::read(&path).map_err(|error| {
        fail(
            "native_provenance",
            format!(
                "cannot read the native audit at {}: {error}",
                path.display()
            ),
            1,
        )
    })?;
    if bytes.len() as u64 != size || crate::evidence::digest_bytes(&bytes) != expected {
        return Err(fail(
            "artifact_changed",
            "Native audit.json differs from its package member",
            5,
        ));
    }
    let audit: Value = serde_json::from_slice(&bytes).map_err(|error| {
        fail(
            "native_provenance",
            format!("native audit.json is not JSON: {error}"),
            1,
        )
    })?;
    let rows = audit["advisory"]
        .as_array()
        .ok_or_else(|| {
            fail(
                "native_provenance",
                "Native audit.json has no advisory list",
                1,
            )
        })?
        .iter()
        .map(|row| {
            row.as_str().map(str::to_owned).ok_or_else(|| {
                fail(
                    "native_provenance",
                    "Native audit advisory row is not text",
                    1,
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((json!({"path":path,"sha256":expected}), rows))
}

/// Render the hash-verified native package as a blocked exact-file gate. Current
/// native output has unresolved comparison/firmware scope and no trustworthy
/// print-time or loaded-material claim, so this path never drafts approval.
fn render_native_blocked(
    options: &RenderOptions,
    gcode: &Path,
    out_dir: &Path,
    gcode_sha: &str,
    local_size: u64,
) -> Result<Rendered, GateFailure> {
    let attempt = gcode.parent().unwrap();
    let state = readiness::slice_readiness(attempt);
    let package_path = attempt.join("native-package.json");
    let package_sha = state["package"]["sha256"].as_str().unwrap_or("");
    if state["kind"] != "native_route_package"
        || state["gcode"]["sha256"] != gcode_sha
        || state["gcode"]["path"] != json!(gcode)
        || state["package"]["path"] != json!(package_path)
        || package_sha.len() != 64
    {
        let cause = state["checks"]
            .as_array()
            .and_then(|checks| checks.iter().find(|check| check["id"] == "evidence"))
            .map(|check| {
                format!(
                    "{}: {}",
                    display(check.get("code")),
                    display(check.get("detail"))
                )
            })
            .unwrap_or_else(|| "native package is not verified for this exact attempt".into());
        return Err(fail("native_provenance", cause, 1));
    }
    let derived = gate_derive::derive(gcode).map_err(|error| fail("invalid_input", error, 1))?;
    if derived["min_mm"].is_null() {
        return Err(fail(
            "estimate_rederived",
            "Native G-code has no extruding footprint",
            1,
        ));
    }
    let start = docs_gcode::parse_file(gcode, docs_gcode::DEFAULT_SCAN_LINES)
        .map_err(|error| fail("setpoints_unknown", error.to_string(), 1))?;
    if start["ok"] != true {
        return Err(fail(
            "setpoints_unknown",
            "Native G-code has no usable PRINT_START setpoints",
            1,
        ));
    }
    hard_refusals(&start, &derived)?;
    let mut remote = options
        .remote_metadata
        .as_deref()
        .map(|path| read_json(path, "the moonraker_files_metadata result"))
        .transpose()?;
    if let Some(value) = remote.as_mut()
        && value.get("result").is_some()
    {
        *value = value["result"].clone();
    }
    let observed = options
        .printer_state
        .as_deref()
        .map(|path| read_json(path, "the recorded printer state"))
        .transpose()?
        .unwrap_or_else(|| json!({}));
    let printer = json!({
        "address":observed["address"].as_str().filter(|s| !s.is_empty()).unwrap_or("not configured (MOONRAKER_URL is a placeholder)"),
        "klippy_state":observed["klippy_state"],
        "print_stats_state":observed["print_stats_state"],
        "virtual_sdcard_is_active":observed["virtual_sdcard_is_active"],
        "temps_now":format_temps(observed.get("temps_now"))?
    });
    let address = printer["address"].as_str().unwrap();
    if address.contains('@') || address.to_ascii_lowercase().contains("api_key") {
        return Err(fail(
            "credential_in_address",
            "Printer address carries a credential",
            1,
        ));
    }
    let filename = options
        .printer_filename
        .clone()
        .or_else(|| {
            if options.rehearsal {
                return gcode.file_name().map(|s| s.to_string_lossy().into_owned());
            }
            let name = attempt.file_name()?.to_str()?;
            if !Regex::new(r"^\d{4}-[a-z0-9][a-z0-9_-]*$")
                .unwrap()
                .is_match(name)
            {
                return None;
            }
            let project = attempt.parent()?.parent()?.file_name()?.to_str()?;
            Some(format!("{project}-{name}.gcode"))
        })
        .ok_or_else(|| {
            fail(
                "missing_input",
                "the printer-side filename is unknown; pass --printer-filename",
                1,
            )
        })?;
    if filename == "plate_1.gcode" && !options.rehearsal {
        return Err(fail(
            "ambiguous_printer_filename",
            "Choose a unique printer-side filename for this exact native attempt",
            1,
        ));
    }
    let conditions = preconditions(&printer, remote.as_ref());
    let mut gates = if options.rehearsal {
        Vec::new()
    } else {
        precondition_rows(&printer, remote.as_ref(), &conditions)
    };
    let bed = num(&start["bed_c"])?;
    let hotend = num(&start["hotend_c"])?;
    gates.extend([
        row(
            "temperature_source_is_print_start",
            start["source"] == "print_start",
            format!("source {}", display(start.get("source"))),
        ),
        row(
            "chamber_setpoint_explicit",
            start["chamber_source"] == "explicit",
            format!("chamber_source {}", display(start.get("chamber_source"))),
        ),
        row(
            "bed_within_working_ceiling",
            bed <= 110.,
            format!("bed {bed} C against 110 C"),
        ),
        row(
            "bed_within_vendor_spec",
            bed <= 120.,
            format!("bed {bed} C against 120 C"),
        ),
        row(
            "hotend_within_vendor_spec",
            hotend <= 370.,
            format!("hotend {hotend} C against 370 C"),
        ),
        row(
            "no_heating_conflicts",
            !truthy(start.get("conflicts")),
            display(start.get("conflicts")),
        ),
    ]);
    if let Some(remote) = remote.as_ref() {
        let size = remote["size"]
            .as_u64()
            .or_else(|| remote["size"].as_str().and_then(|s| s.parse().ok()));
        gates.push(row(
            "file_arrived_intact",
            size == Some(local_size),
            format!(
                "remote size {} against local {local_size} bytes",
                display(remote.get("size"))
            ),
        ));
        gates.push(row(
            "printer_filename_matches",
            remote["filename"]
                .as_str()
                .and_then(|s| s.rsplit('/').next())
                == Some(filename.as_str()),
            format!(
                "remote {} against selected {filename}",
                display(remote.get("filename"))
            ),
        ));
    }
    for check in state["checks"]
        .as_array()
        .ok_or_else(|| fail("native_provenance", "Native package checks are missing", 1))?
    {
        let id = check["id"].as_str().ok_or_else(|| {
            fail(
                "native_provenance",
                "Native package check has no identity",
                1,
            )
        })?;
        gates.push(row(
            id,
            check["state"] == "pass",
            format!(
                "{}: {}",
                display(check.get("state")),
                display(check.get("detail"))
            ),
        ));
    }
    gates.push(row("native_estimate", derived["time_s"].as_f64().is_some() && derived["grams"].as_f64().is_some(), "Native time and mass are unknown unless the exact file supplies them; no estimate is invented"));
    gates.push(row(
        "native_material",
        false,
        "Declared command material is not verified loaded-spool identity",
    ));
    gates.push(readiness::selection_check(gcode, !options.rehearsal));
    let root = repository::root()
        .map_err(|error| fail("missing_input", error.message, error.exit_code))?;
    let executable =
        std::env::current_exe().map_err(|error| fail("missing_input", error.to_string(), 3))?;
    let coverage = foundation::audit(
        gcode,
        &executable,
        &root.join("profiles/thresholds-default.toml"),
    )
    .map_err(|error| fail("model_island_foundations", error, 1))?;
    gates.push(foundation::gate_row(&coverage));
    let blocked = gates
        .iter()
        .filter(|gate| gate["ok"] != true)
        .filter_map(|gate| gate["id"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    if blocked.is_empty() {
        return Err(fail(
            "native_unqualified",
            "Native gate cannot draft an authorisation without qualified estimate, material and firmware semantics",
            1,
        ));
    }
    let (advisory_source, advisory_rows) =
        native_advisory_rows(attempt, &package_path, package_sha)?;
    let mut lines = vec![
        if options.rehearsal {
            "PRINT REHEARSAL - NOT A GATE, NOTHING WAS SENT".to_owned()
        } else {
            format!("PRINT CONFIRMATION - QIDI Q2 @ {address}")
        },
        format!(
            "  Job file      : {filename}  ({local_size} B, sha256 {})",
            &gcode_sha[..16]
        ),
        format!(
            "  Source        : native package {} ({})",
            &package_sha[..16],
            display(state.get("workspace_layout"))
        ),
        "  Sliced by     : FSlicer native route package; no QIDI output identity is claimed".into(),
        format!(
            "  Job setpoints : {}",
            display(start["print_start"].get("raw"))
        ),
        "  Estimate      : print time, physical mass and loaded spool unverified".into(),
        format!(
            "  Bed footprint : {} to {} mm; top Z {} mm (toolpath only)",
            derived["min_mm"], derived["max_mm"], derived["top_z_mm"]
        ),
    ];
    for gate in &gates {
        lines.push(format!(
            "  [{}] {}: {}",
            if gate["ok"] == true { "ok  " } else { "UNMET" },
            display(gate.get("id")),
            display(gate.get("detail"))
        ));
    }
    // FS03 advisory rows: reported captured macro runtime effects, never a
    // gate row. The trailer below is decided by the gate rows alone.
    for (index, row) in advisory_rows.iter().enumerate() {
        lines.push(format!("  [advisory] fs03_advisory/{index}: {row}"));
    }
    lines.push("BLOCKED: unresolved native rows above are UNMET. Do not answer this block.".into());
    let gate_text = lines.join("\n") + "\n";
    let target = out_dir.join(if options.rehearsal {
        "rehearsal.txt"
    } else {
        "gate.txt"
    });
    let draft_path = out_dir.join("authorisation.draft.json");
    if !options.force && (target.exists() || (!options.rehearsal && draft_path.exists())) {
        return Err(fail(
            "output_exists",
            "The gate or draft already exists; use a new attempt or --force",
            5,
        ));
    }
    if !options.rehearsal && out_dir.join("authorisation.json").exists() {
        return Err(fail(
            "already_exists",
            "An authorisation already exists in this attempt",
            5,
        ));
    }
    if hash(gcode)? != gcode_sha || hash(&package_path)? != package_sha {
        return Err(fail(
            "artifact_changed",
            "Native G-code or package changed during gate rendering",
            5,
        ));
    }
    save_text(&target, &gate_text, options.force)?;
    let gate_sha = hash(&target)?;
    let mut payload = json!({
        "rehearsal":options.rehearsal,
        "gcode":{"path":gcode,"sha256":gcode_sha,"size_bytes":local_size},
        "bundle":null,"native_package":state["package"],"native_readiness":state,
        "printer_filename":filename,"rendered":{"path":target,"sha256":gate_sha,"rendered_utc":now()},
        "derived":derived,"print_start":start,"gates":gates,"gates_unmet":blocked,
        "fs03_advisory":{"audit":advisory_source,"rows":advisory_rows,
            "scope":"Captured macro runtime effects reported by the FS03 lowering audit; not gate rows and not print qualification"},
        "support_coverage":coverage,"slicer_diagnostics":null
    });
    if !options.rehearsal {
        let mut superseded = Value::Null;
        if options.force && draft_path.exists() {
            save_json(
                &draft_path,
                &json!({"blocked":blocked,"gate":{"path":"gate.txt","sha256":gate_sha},"note":"Native gate is blocked; this is not an authorisation"}),
                true,
            )?;
            superseded = json!(draft_path);
        }
        payload["draft"] = json!({"path":null,"superseded_draft":superseded,"reason":"native gates unmet; no authorisation drafted"});
    }
    Ok(Rendered {
        payload,
        text: gate_text,
    })
}

pub fn render(options: &RenderOptions) -> Result<Rendered, GateFailure> {
    let gcode = options.gcode.canonicalize().map_err(|_| {
        fail(
            "invalid_arguments",
            format!("no such G-code file: {}", options.gcode.display()),
            2,
        )
    })?;
    if !gcode.is_file() {
        return Err(fail(
            "invalid_arguments",
            format!("no such G-code file: {}", gcode.display()),
            2,
        ));
    }
    let out_dir = options
        .out_dir
        .as_deref()
        .unwrap_or(gcode.parent().unwrap());
    let out_dir = out_dir.canonicalize().map_err(|_| {
        fail(
            "invalid_arguments",
            format!("--out-dir is not a directory: {}", out_dir.display()),
            2,
        )
    })?;
    if !out_dir.is_dir() {
        return Err(fail(
            "invalid_arguments",
            format!("--out-dir is not a directory: {}", out_dir.display()),
            2,
        ));
    }
    let gcode_sha = hash(&gcode)?;
    let local_size = fs::metadata(&gcode)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?
        .len();
    let attempt = gcode.parent().unwrap();
    let native_entry = match fs::symlink_metadata(attempt.join("native-package.json")) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(fail("native_provenance", error.to_string(), 1)),
    };
    let native_name = gcode.file_name().is_some_and(|name| name == "native.gcode")
        && attempt
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("-slice-native"));
    if native_entry || native_name {
        if options.bundle.is_some() {
            return Err(fail(
                "invalid_arguments",
                "Native packages have no slice bundle; omit --bundle",
                2,
            ));
        }
        return render_native_blocked(options, &gcode, &out_dir, &gcode_sha, local_size);
    }
    let bundle_path = options
        .bundle
        .clone()
        .unwrap_or_else(|| gcode.parent().unwrap().join("summary.json"));
    let bundle_path = bundle_path.canonicalize().map_err(|error| {
        fail(
            "missing_input",
            format!(
                "cannot read the normalised slice bundle at {}: {error}",
                bundle_path.display()
            ),
            1,
        )
    })?;
    let bundle_sha = hash(&bundle_path)?;
    let bundle = read_json(&bundle_path, "the normalised slice bundle")?;
    if bundle["schema"] != "3dp/slice-bundle/1" {
        return Err(fail(
            "wrong_schema",
            format!(
                "the bundle is {}, not 3dp/slice-bundle/1; raw slicer output is an input to slice_record.py, never gate evidence",
                py_repr(bundle.get("schema"))
            ),
            1,
        ));
    }
    if bundle["gcode"]["sha256"] != gcode_sha {
        return Err(fail(
            "bundle_provenance",
            format!(
                "bundle_provenance: {} hashes to {gcode_sha}, and the bundle describes {}. The gate is not offered for a file no bundle describes",
                gcode.file_name().unwrap().to_string_lossy(),
                display(bundle["gcode"].get("sha256"))
            ),
            1,
        ));
    }
    let derived = gate_derive::derive(&gcode).map_err(|error| fail("invalid_input", error, 1))?;
    check_rederived(&derived, &bundle)?;
    let start = docs_gcode::parse_file(&gcode, docs_gcode::DEFAULT_SCAN_LINES)
        .map_err(|error| fail("setpoints_unknown", error.to_string(), 1))?;
    if start["ok"] != true {
        return Err(fail(
            "setpoints_unknown",
            format!(
                "no PRINT_START and no usable M-code setpoints in the file: {}",
                start["error"]
                    .as_str()
                    .or_else(|| start["reason"].as_str())
                    .unwrap_or("unparsed")
            ),
            1,
        ));
    }
    hard_refusals(&start, &derived)?;
    let mut remote = if let Some(path) = options.remote_metadata.as_deref() {
        Some(read_json(path, "the moonraker_files_metadata result")?)
    } else {
        None
    };
    if let Some(value) = remote.as_mut()
        && value.get("result").is_some()
    {
        *value = value["result"].clone();
    }
    let state = if let Some(path) = options.printer_state.as_deref() {
        read_json(path, "the recorded printer state")?
    } else {
        json!({})
    };
    let box_readback = if let Some(path) = options.box_readback.as_deref() {
        Some(read_json(path, "the save_variables read-back")?)
    } else {
        None
    };
    let mut printer = Map::new();
    printer.insert(
        "id".to_owned(),
        json!(
            state["id"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("q2")
        ),
    );
    printer.insert(
        "address".to_owned(),
        json!(
            state["address"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("not configured (MOONRAKER_URL is a placeholder)")
        ),
    );
    for key in [
        "klippy_state",
        "print_stats_state",
        "software_version",
        "virtual_sdcard_is_active",
    ] {
        if let Some(value) = state.get(key).filter(|value| !value.is_null()) {
            printer.insert(key.to_owned(), value.clone());
        }
    }
    printer.insert(
        "temps_now".to_owned(),
        json!(format_temps(state.get("temps_now"))?),
    );
    let printer = Value::Object(printer);
    let address = printer["address"].as_str().unwrap();
    if address.contains('@') || address.to_ascii_lowercase().contains("api_key") {
        return Err(fail(
            "credential_in_address",
            "the printer address carries a credential; an evidence document holds host:port and nothing else",
            1,
        ));
    }
    let mut filename = options.printer_filename.clone();
    if filename.is_none() && !options.rehearsal {
        let attempt = gcode
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if Regex::new(r"^\d{4}-[a-z0-9][a-z0-9_-]*$")
            .unwrap()
            .is_match(attempt)
        {
            let project = gcode
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .unwrap_or("");
            filename = Some(format!("{project}-{attempt}.gcode"));
        }
    }
    if filename.is_none() && options.rehearsal {
        filename = Some(gcode.file_name().unwrap().to_string_lossy().to_string());
    }
    if filename.as_deref() == Some("plate_1.gcode") && !options.rehearsal {
        return Err(fail(
            "ambiguous_printer_filename",
            "both slicer routes call every attempt plate_1.gcode, so uploading under that name lets one attempt overwrite another and lets a gate rendered for one file authorise the start of another; pass --printer-filename <flat-name>-NNNN-<label>.gcode",
            1,
        ));
    }
    let filename = filename.ok_or_else(|| {
        fail(
            "missing_input",
            "the printer-side filename is unknown; pass --printer-filename",
            1,
        )
    })?;
    let validated = crate::docs_slice::validate(&bundle_path, true).map_err(|e| {
        fail(
            "bundle_provenance",
            format!("{}: {}", e.field, e.message),
            1,
        )
    })?;
    if !validated.unresolved.is_empty()
        || validated
            .gates
            .iter()
            .any(|g| g["ok"] != true && g["id"] != "painted_input")
    {
        return Err(fail(
            "bundle_provenance",
            "Unresolved artifacts or failed checks in the slice bundle",
            1,
        ));
    }
    let mut start = start;
    let material = material_rows(&bundle)?;
    let schedule = docs_gcode::temperature_schedule(&gcode, material.len())
        .map_err(|e| fail("temperature_refused", e, 1))?;
    start["temperature_schedule"] = Value::Array(schedule);
    let uses_box = material.iter().any(|m| !m["box_slot"].is_null());
    let material_line = material
        .iter()
        .map(|m| {
            let feed = m["box_slot"]
                .as_u64()
                .map(|s| format!("Box slot{s}"))
                .unwrap_or_else(|| "direct feed".into());
            let colour = m["colour"]
                .as_str()
                .map(|v| format!(", profile colour {v}"))
                .unwrap_or_default();
            format!(
                "T{} {} ({}{colour}) via {feed}",
                m["tool"],
                m["name"].as_str().unwrap(),
                m["type"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    if [
        filename.as_str(),
        address,
        printer["id"].as_str().unwrap_or(""),
        bundle["source_model"]["path"].as_str().unwrap_or(""),
        bundle["slicer_version"].as_str().unwrap_or(""),
        bundle["slicer_bundle_binds"].as_str().unwrap_or(""),
    ]
    .iter()
    .any(|s| s.chars().any(char::is_control))
    {
        return Err(fail(
            "invalid_input",
            "A displayed file, profile or printer identity contains a control character",
            1,
        ));
    }
    let conditions = preconditions(&printer, remote.as_ref());
    let mut gates = soft_gates(&start, &bundle, remote.as_ref(), local_size, &filename)?;
    if uses_box && !options.rehearsal {
        gates.push(row(
            "box_readback",
            box_matches(&material, box_readback.as_ref()),
            "Box must be enabled and every value_tN must match its declared slot in --box-readback",
        ));
    }
    gates.push(row(
        "profile_start",
        ["bed", "hotend", "chamber"]
            .iter()
            .all(|k| bundle["print_start"][*k].as_f64() == start[format!("{k}_c")].as_f64()),
        "Recorded start targets must agree with the G-code",
    ));
    gates.push(readiness::selection_check(&gcode, !options.rehearsal));
    let root = repository::root()
        .map_err(|error| fail("missing_input", error.message, error.exit_code))?;
    let executable =
        std::env::current_exe().map_err(|error| fail("missing_input", error.to_string(), 3))?;
    let coverage = foundation::audit(
        &gcode,
        &executable,
        &root.join("profiles/thresholds-default.toml"),
    )
    .map_err(|error| fail("model_island_foundations", error, 1))?;
    gates.push(foundation::gate_row(&coverage));
    let diagnostics = foundation::slicer_warnings(
        &bundle_path.parent().unwrap().join("slicer.log"),
        bundle["warning"].as_str().unwrap_or(""),
    )
    .map_err(|error| fail("slicer_support_warnings", error, 1))?;
    let available = diagnostics["log_available"] == true;
    let count = diagnostics["support_warning_count"].as_u64().unwrap_or(0);
    gates.push(row(
        "slicer_support_warnings",
        available && count == 0,
        if available {
            format!("{count} recognized internal support-generation warnings; inspect slicer.log")
        } else {
            "Slicer log unavailable; use the original attempt bundle with its retained slicer.log"
                .to_owned()
        },
    ));
    if !options.rehearsal {
        let mut first = precondition_rows(&printer, remote.as_ref(), &conditions);
        first.push(row(
            "printer_identified",
            ["address", "id"]
                .iter()
                .all(|k| state[*k].as_str().is_some_and(|s| !s.trim().is_empty()))
                && state.get("temps_now").is_some_and(|v| !v.is_null()),
            "Recorded printer ID, address and current heater readings required",
        ));
        first.extend(gates);
        gates = first;
    }
    let mut notes: Vec<String> = start["notes"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if bundle["gate_overridden"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|item| item == "painted_input"))
    {
        notes.push("paint discarded by explicit override".to_owned());
    }
    if derived["relative_moves"] == true {
        notes.push("the file switches to relative moves (G91); the footprint was tracked through the switch but check it against the slicer preview".to_owned());
    }
    if let Some(top) = derived["top_z_mm"].as_f64()
        && (top - num(&bundle["bbox_mm"][2])?).abs() > 1.0
    {
        notes.push(format!("top toolpath Z {top} mm and source height {} mm differ by more than 1 mm; the bundle records mesh extents, not printed extents, so read this rather than assume it",num(&bundle["bbox_mm"][2])?));
    }
    let blocked: Vec<String> = gates
        .iter()
        .filter(|gate| gate["ok"] != true)
        .filter_map(|gate| gate["id"].as_str().map(str::to_owned))
        .collect();
    let rendered_utc = now();
    let mut gate_text = render_text(
        &bundle,
        &start,
        &derived,
        &printer,
        &gates,
        &notes,
        &filename,
        local_size,
        &gcode_sha,
        &material_line,
        options.rehearsal,
    )?;
    let target = out_dir.join(if options.rehearsal {
        "rehearsal.txt"
    } else {
        "gate.txt"
    });
    let draft_path = out_dir.join("authorisation.draft.json");
    if !options.force && (target.exists() || (!options.rehearsal && draft_path.exists())) {
        return Err(fail(
            "output_exists",
            "The gate or drafted authorisation already exists; use a new attempt or pass --force to replace an unanswered gate",
            5,
        ));
    }
    if !options.rehearsal && out_dir.join("authorisation.json").exists() {
        return Err(fail(
            "already_exists",
            "An authorisation already exists in this attempt; render a new gate in a new attempt",
            5,
        ));
    }
    if hash(&gcode)? != gcode_sha {
        return Err(fail(
            "artifact_changed",
            "G-code changed during gate rendering",
            5,
        ));
    }
    if hash(&bundle_path)? != bundle_sha {
        return Err(fail(
            "artifact_changed",
            "Slice bundle changed during gate rendering",
            5,
        ));
    }
    let gcode_rel = relative(&gcode, &out_dir);
    let bundle_rel = relative(&bundle_path, &out_dir);
    let pending = if !options.rehearsal && blocked.is_empty() {
        let mut record = draft(
            &bundle,
            &start,
            &derived,
            &printer,
            remote.as_ref(),
            &conditions,
            &material,
            &filename,
            local_size,
            &gcode_rel,
            &gcode_sha,
            &bundle_rel,
            &bundle_sha,
            "",
            &rendered_utc,
        )?;
        if let Some(path) = record["source_model"]["path"].as_str() {
            record["source_model"]["path"] = json!(relative(
                &bundle_path.parent().unwrap().join(path),
                &out_dir
            ));
        }
        gate_text = crate::docs_authorisation::seal(&record, &gate_text);
        Some(record)
    } else {
        None
    };
    save_text(&target, &gate_text, options.force)?;
    let gate_sha = hash(&target)?;
    if gate_sha != crate::evidence::digest_bytes(gate_text.as_bytes()) {
        return Err(fail(
            "artifact_changed",
            "Rendered gate changed while saving",
            5,
        ));
    }
    let mut payload = json!({
        "rehearsal":options.rehearsal,
        "gcode":{"path":gcode,"sha256":gcode_sha,"size_bytes":local_size},
        "bundle":{"path":bundle_path,"sha256":bundle_sha},
        "printer_filename":filename,
        "rendered":{"path":target,"sha256":gate_sha,"rendered_utc":rendered_utc},
        "derived":derived,"print_start":start,"gates":gates,"gates_unmet":blocked,"notes":notes,
        "support_coverage":coverage,"slicer_diagnostics":diagnostics
    });
    if let Some(mut record) = pending {
        record["gate"]["sha256"] = json!(gate_sha);
        save_json(&draft_path, &record, options.force)?;
        payload["draft"] = json!({"path":draft_path,"preconditions":conditions,"confirmation":"absent by design - the operator answers the gate"});
    } else if !options.rehearsal {
        let mut superseded = Value::Null;
        if options.force && draft_path.exists() {
            let marker = json!({"blocked":blocked,"note":"Not an authorisation. The gate rendered beside this file is BLOCKED, and the draft that stood here was rendered from an earlier gate.txt. A draft is only ever valid for the gate.txt whose sha256 it carries.",
                "gate":{"path":"gate.txt","sha256":gate_sha,"rendered_utc":rendered_utc}});
            save_json(&draft_path, &marker, true)?;
            superseded = json!(draft_path);
        }
        payload["draft"] = json!({"path":null,"superseded_draft":superseded,"reason":"gates unmet; a draft authorisation is not written for a block that must not be answered"});
    }
    Ok(Rendered {
        payload,
        text: gate_text,
    })
}
