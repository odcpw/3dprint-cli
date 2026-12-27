//! Read startup metadata cheaply and audit the complete temperature schedule for approval.

use crate::evidence::digest;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

pub const DEFAULT_SCAN_LINES: i64 = 2000;
const MAX_LINE_BYTES: usize = 1024 * 1024;

fn line(reader: &mut impl Read) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0_u8];
        if reader.read(&mut byte)? == 0 {
            return Ok((!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned()));
        }
        bytes.push(byte[0]);
        if bytes.len() > MAX_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "G-code header line exceeds 1 MiB",
            ));
        }
        if byte[0] == b'\n' {
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

fn number(raw: &str) -> Value {
    let value: f64 = raw.parse().unwrap();
    if value.is_finite()
        && value.fract() == 0.0
        && value >= i64::MIN as f64
        && value < i64::MAX as f64
    {
        json!(value as i64)
    } else {
        json!(value)
    }
}

pub fn parse_file(path: &Path, scan_lines: i64) -> io::Result<Value> {
    let mut reader = BufReader::new(File::open(path)?);
    let print_start = Regex::new(r"(?i)^\s*PRINT_START\b(?P<args>.*)$").unwrap();
    let argument =
        Regex::new(r"\b(?P<key>[A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?P<value>-?\d+(?:\.\d+)?)").unwrap();
    let unparsed = Regex::new(r"\b(?P<key>[A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?P<value>\S+)").unwrap();
    let mcode = Regex::new(r"(?i)^\s*(?P<code>M1(?:04|09|40|90|41|91))\b(?P<args>.*)$").unwrap();
    let setpoint = Regex::new(r"(?i)\bS\s*(-?\d+(?:\.\d+)?)").unwrap();
    let mut result = json!({"ok":false,"source":null,"bed_c":null,"hotend_c":null,
        "chamber_c":null,"extruder":null,"chamber_source":null,"print_start":null,
        "mcodes":{"bed_c":null,"hotend_c":null,"chamber_c":null},
        "conflicts":[],"notes":[],"occurrences":0,"lines_scanned":0,"truncated":false});
    // Changes after the first depositing move belong to the print schedule.
    // They must still pass the whole-file scan, but need not equal startup.
    let deposition = Regex::new(r"(?i)^\s*G0?[123]\s+.*[XY][-+0-9.]+.*\sE[+]?[0-9.]+").unwrap();
    let mut deposition_line = None;
    let mut first = None::<Value>;
    let mut mcode_lines = BTreeMap::<String, i64>::new();
    let mut line_number = 0_i64;
    while let Some(raw) = line(&mut reader)? {
        line_number += 1;
        if line_number > scan_lines {
            result["truncated"] = json!(true);
            break;
        }
        result["lines_scanned"] = json!(line_number);
        let code = raw
            .split_once(';')
            .map_or(raw.as_str(), |(before, _)| before)
            .trim_end();
        if code.trim().is_empty() {
            continue;
        }
        if let Some(found) = print_start.captures(code) {
            result["occurrences"] = json!(result["occurrences"].as_i64().unwrap() + 1);
            if first.is_none() {
                let args_text = found.name("args").unwrap().as_str();
                let mut args = Map::new();
                for item in argument.captures_iter(args_text) {
                    args.insert(item["key"].to_ascii_uppercase(), number(&item["value"]));
                }
                let missing: Vec<_> = unparsed
                    .captures_iter(args_text)
                    .map(|item| item["key"].to_ascii_uppercase())
                    .filter(|key| !args.contains_key(key))
                    .collect();
                first = Some(json!({"line_number":line_number,"raw":code.trim(),
                    "args":args,"unparsed":missing}));
            }
            continue;
        }
        if first.is_some() && deposition_line.is_none() && deposition.is_match(code) {
            deposition_line = Some(line_number);
        }
        if let Some(found) = mcode.captures(code) {
            let Some(s_value) = setpoint.captures(&found["args"]) else {
                continue;
            };
            let value = number(&s_value[1]);
            let field = match found["code"].to_ascii_uppercase().as_str() {
                "M140" | "M190" => "bed_c",
                "M104" | "M109" => "hotend_c",
                _ => "chamber_c",
            };
            if value.as_f64().is_some_and(|value| value > 0.0) && result["mcodes"][field].is_null()
            {
                result["mcodes"][field] = value;
                mcode_lines.insert(field.to_owned(), line_number);
            }
        }
    }
    if let Some(first) = first {
        result["print_start"] = first.clone();
        let unknown = first["unparsed"].as_array().unwrap();
        if !unknown.is_empty() {
            result["notes"].as_array_mut().unwrap().push(json!(format!(
                "Unsubstituted placeholder arguments: {}",
                unknown
                    .iter()
                    .map(|item| item.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let occurrences = result["occurrences"].as_i64().unwrap();
        if occurrences > 1 {
            result["notes"].as_array_mut().unwrap().push(json!(format!(
                "{} PRINT_START lines; the first one is used",
                occurrences
            )));
        }
        let args = &first["args"];
        let missing: Vec<_> = ["BED", "HOTEND"]
            .into_iter()
            .filter(|key| args[*key].is_null())
            .collect();
        if !missing.is_empty() {
            result["notes"].as_array_mut().unwrap().push(json!(format!(
                "PRINT_START has no {}; these have no macro default",
                missing.join(" and no ")
            )));
        } else {
            result["ok"] = json!(true);
            result["source"] = json!("print_start");
            result["bed_c"] = args["BED"].clone();
            result["hotend_c"] = args["HOTEND"].clone();
            result["extruder"] = args.get("EXTRUDER").cloned().unwrap_or(json!(0));
            if let Some(chamber) = args.get("CHAMBER") {
                result["chamber_c"] = chamber.clone();
                result["chamber_source"] = json!("explicit");
            } else {
                result["chamber_c"] = json!(0);
                result["chamber_source"] = json!("macro_default");
                result["notes"].as_array_mut().unwrap().push(json!(
                    "No CHAMBER= argument; the macro default 0 is an assumption, not a slicer setpoint"));
            }
            for field in ["bed_c", "hotend_c", "chamber_c"] {
                if let Some(line) = mcode_lines.get(field) {
                    let other = result["mcodes"][field].clone();
                    if *line < first["line_number"].as_i64().unwrap() {
                        result["notes"].as_array_mut().unwrap().push(json!(format!(
                            "{field} also set by an M-code at line {line}, before PRINT_START; PRINT_START already heats and homes")));
                    }
                    let declared = result[field].clone();
                    if other != declared && deposition_line.is_none_or(|n| *line < n) {
                        result["conflicts"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!(format!(
                                "{field}: PRINT_START says {}, M-code at line {line} says {other}",
                                declared
                            )));
                    }
                }
            }
        }
    } else if !result["mcodes"]["bed_c"].is_null() && !result["mcodes"]["hotend_c"].is_null() {
        result["ok"] = json!(true);
        result["source"] = json!("mcodes");
        for field in ["bed_c", "hotend_c", "chamber_c"] {
            result[field] = result["mcodes"][field].clone();
        }
        result["extruder"] = json!(0);
        if !result["mcodes"]["chamber_c"].is_null() {
            result["chamber_source"] = json!("mcode");
        }
        result["notes"].as_array_mut().unwrap().push(json!(
            "No PRINT_START call in this file; temperatures come from bare M-codes and the Q2 macro levelling/meshing will not run"));
        if result["mcodes"]["chamber_c"].is_null() {
            result["notes"]
                .as_array_mut()
                .unwrap()
                .push(json!("No chamber setpoint anywhere in the header"));
        }
    } else {
        let tail = if result["truncated"] == true {
            format!(" in the first {scan_lines} lines")
        } else {
            String::new()
        };
        result["notes"].as_array_mut().unwrap().push(json!(format!(
            "Neither PRINT_START nor a non-zero M140/M190 plus M104/M109 pair was found{tail}"
        )));
    }
    let resolved = path.canonicalize()?;
    result["file"] = json!({"path":resolved,"sha256":digest(path)?});
    Ok(result)
}

/// Review every explicit heater target. The bounded header parser remains
/// available separately for fast inspection.
pub(crate) fn temperature_schedule(path: &Path, tools: usize) -> Result<Vec<Value>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    scan_targets(BufReader::new(file), Some(tools))
}

/// One machine command has no print header. Check explicit heater targets
/// against the same limits used for print jobs.
pub(crate) fn command_targets(command: &str) -> Result<Vec<Value>, String> {
    scan_targets(command.as_bytes(), None)
}

fn scan_targets(
    mut reader: impl std::io::BufRead,
    tools: Option<usize>,
) -> Result<Vec<Value>, String> {
    use std::io::BufRead;
    let mut events = vec![];
    let mut buf = vec![];
    let mut started = false;
    let mut index = 0usize;
    let mcode = Regex::new(r"^(M104|M109|M140|M190|M141|M191)(.*)$").unwrap();
    let parameter = Regex::new(r"^([SRT])\s*([+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+))").unwrap();
    let line_number = Regex::new(r"^N[0-9]+\s*").unwrap();
    loop {
        buf.clear();
        if (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?
            == 0
        {
            break;
        }
        index += 1;
        if buf.len() > MAX_LINE_BYTES || index > 20_000_000 {
            return Err(format!("Temperature scan limit at line {index}"));
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        if line.strip_suffix(b"\r").unwrap_or(line).contains(&b'\r') {
            return Err(format!("Unexpected carriage return at line {index}"));
        }
        let bytes = buf.split(|c| *c == b';').next().unwrap();
        let raw = std::str::from_utf8(bytes)
            .map_err(|_| format!("Invalid text at line {index}"))?
            .trim();
        if raw.is_empty() {
            continue;
        }
        let unknown = || {
            format!(
                "Unresolved temperature or unsupported command at line {index}. Review this line before approval."
            )
        };
        if raw.chars().any(|c| c.is_control() && c != '\t') {
            return Err(unknown());
        }
        let upper = raw.to_ascii_uppercase();
        let code = line_number.replace(&upper, "");
        let head = code.split_whitespace().next().ok_or_else(unknown)?;
        if let Some(count) = tools
            && let Some(tool) = head.strip_prefix('T').and_then(|t| t.parse::<usize>().ok())
            && tool >= count
        {
            return Err(format!("T{tool} at line {index} has no filament profile"));
        }
        let mut push = |heater: &str, target: &str, tool: Option<u8>| -> Result<(), String> {
            let temp = target.parse::<f64>().map_err(|_| unknown())?;
            let max = match heater {
                "bed" => 110.,
                "hotend" => 370.,
                "chamber" => 65.,
                "box" => 0.,
                _ => return Err(unknown()),
            };
            if !temp.is_finite() || !(0.0..=max).contains(&temp) {
                return Err(format!(
                    "{heater} target {temp} C at line {index} is outside the reviewed range 0..{max} C"
                ));
            }
            if let (Some(count), Some(tool)) = (tools, tool)
                && usize::from(tool) >= count
            {
                return Err(format!(
                    "Heater T{tool} at line {index} has no filament profile"
                ));
            }
            if events.len() >= 100_000 {
                return Err("Too many temperature changes to review".into());
            }
            events
                .push(json!({"line":index,"heater":heater,"target_c":number(target),"tool":tool}));
            Ok(())
        };
        if matches!(
            head,
            "PRINT_START" | "SET_HEATER_TEMPERATURE" | "BOX_TEMP_SET"
        ) {
            let mut args = BTreeMap::new();
            for arg in code.split_whitespace().skip(1) {
                let (key, val) = arg.split_once('=').ok_or_else(unknown)?;
                if args.insert(key, val).is_some() {
                    return Err(unknown());
                }
            }
            if head == "BOX_TEMP_SET" {
                // QIDI emits VT0=0 even on a direct-feed job. Only the off
                // setting is qualified. A positive dryer target needs review.
                if args.is_empty() {
                    return Err(unknown());
                }
                for (key, target) in args {
                    let tool = key
                        .strip_prefix("VT")
                        .and_then(|n| n.parse::<u8>().ok())
                        .ok_or_else(unknown)?;
                    push("box", target, Some(tool))?;
                }
            } else if head == "PRINT_START" {
                if started
                    || args
                        .keys()
                        .any(|&k| !matches!(k, "HOTEND" | "BED" | "CHAMBER" | "EXTRUDER"))
                {
                    return Err(unknown());
                }
                started = true;
                let tool = args
                    .get("EXTRUDER")
                    .unwrap_or(&"0")
                    .parse::<u8>()
                    .map_err(|_| unknown())?;
                for (key, heater) in [("BED", "bed"), ("HOTEND", "hotend"), ("CHAMBER", "chamber")]
                {
                    let target = args.get(key).ok_or_else(unknown)?;
                    push(heater, target, (key == "HOTEND").then_some(tool))?;
                }
            } else {
                if args.len() != 2 {
                    return Err(unknown());
                }
                let heater = match *args.get("HEATER").ok_or_else(unknown)? {
                    "EXTRUDER" => "hotend",
                    "HEATER_BED" => "bed",
                    "CHAMBER" => "chamber",
                    _ => return Err(unknown()),
                };
                push(heater, args.get("TARGET").ok_or_else(unknown)?, None)?;
            }
        } else if let Some(cap) = mcode.captures(&code) {
            let mut tail = cap[2].trim();
            let mut target = None;
            let mut tool = None;
            while !tail.is_empty() {
                let p = parameter.captures(tail).ok_or_else(unknown)?;
                let val = p.get(2).unwrap().as_str();
                match &p[1] {
                    "T" if tool.is_none() => tool = Some(val.parse::<u8>().map_err(|_| unknown())?),
                    "S" if target.is_none() => target = Some(val),
                    "R" if target.is_none() && matches!(&cap[1], "M109" | "M190" | "M191") => {
                        target = Some(val)
                    }
                    _ => return Err(unknown()),
                }
                tail = tail[p[0].len()..].trim_start();
            }
            let heater = match &cap[1] {
                "M140" | "M190" => "bed",
                "M104" | "M109" => "hotend",
                _ => "chamber",
            };
            push(heater, target.ok_or_else(unknown)?, tool)?;
        } else if head == "TURN_OFF_HEATERS" {
            for heater in ["bed", "hotend", "chamber"] {
                push(heater, "0", None)?;
            }
        } else if head == "DISABLE_BOX_HEATER" {
            push("box", "0", None)?;
        } else if tools.is_some() && !crate::toolpaths::known_non_temperature_command(head) {
            return Err(unknown());
        }
    }
    if tools.is_some() && !started {
        return Err("Missing explicit PRINT_START temperature schedule".into());
    }
    Ok(events)
}
