//! Read the hashed G-code again for gate time, mass and extruding footprint.

use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

const MAX_LINES: usize = 20_000_000;
const MAX_LINE_BYTES: usize = 65_536;

fn lines(path: &Path) -> Result<impl Iterator<Item = Result<String, String>>, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    Ok(BufReader::new(file).split(b'\n').map(|line| {
        let bytes = line.map_err(|error| error.to_string())?;
        if bytes.len() > MAX_LINE_BYTES {
            return Err("G-code line exceeds gate scan limit".to_owned());
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }))
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

fn words(raw: &str, pattern: &Regex) -> BTreeMap<String, f64> {
    let mut result = BTreeMap::new();
    for capture in pattern.captures_iter(raw) {
        if let Ok(value) = capture[2].parse::<f64>() {
            result.insert(capture[1].to_ascii_uppercase(), value);
        }
    }
    result
}

fn scan_mode(path: &Path, word_pattern: &Regex) -> Result<(&'static str, &'static str), String> {
    let mut previous_e: Option<f64> = None;
    let mut decreases = false;
    for (index, raw) in lines(path)?.enumerate() {
        if index >= MAX_LINES {
            return Err("G-code line count exceeds gate scan limit".to_owned());
        }
        let raw = raw?;
        let head = raw.split(';').next().unwrap_or("").trim();
        let word = head
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        match word.as_str() {
            "M83" => return Ok(("relative", "M83 in the file")),
            "M82" => return Ok(("absolute", "M82 in the file")),
            "G92" if head.to_ascii_uppercase().contains('E') => {
                return Ok(("absolute", "G92 E reset in the file"));
            }
            "G0" | "G1" | "G00" | "G01" => {
                if let Some(&e) = words(head.get(2..).unwrap_or(""), word_pattern).get("E") {
                    if previous_e.is_some_and(|previous| e < previous) {
                        decreases = true;
                    }
                    previous_e = Some(e);
                }
            }
            _ => (),
        }
    }
    Ok(if decreases {
        ("relative", "no M82/M83, and E decreases with no G92 reset")
    } else {
        ("absolute", "no M82/M83, and E never decreases")
    })
}

fn duration(raw: &str, parts: &Regex) -> Option<f64> {
    let mut total = 0.0;
    let mut seen = false;
    for capture in parts.captures_iter(raw) {
        seen = true;
        let count: f64 = capture[1].parse().ok()?;
        total += count
            * match capture[2].to_ascii_lowercase().as_str() {
                "d" => 86400.0,
                "h" => 3600.0,
                "m" => 60.0,
                _ => 1.0,
            };
    }
    seen.then_some(total)
}

pub fn derive(path: &Path) -> Result<Value, String> {
    let word_pattern = Regex::new(r"([A-Za-z])([+-]?(?:\d+(?:\.\d*)?|\.\d+))").unwrap();
    let time_comment =
        Regex::new(r"(?i);\s*(?:total\s+)?estimated\s+printing\s+time[^=\n]*=\s*([0-9hmsd :]+)")
            .unwrap();
    let time_parts = Regex::new(r"(?i)(\d+)\s*([dhms])").unwrap();
    let mass_total =
        Regex::new(r"(?i);\s*total\s+filament\s+used\s*\[g\]\s*[=:]\s*([0-9.,\s]+)").unwrap();
    let mass_any = Regex::new(r"(?i);\s*filament\s+used\s*\[g\]\s*[=:]\s*([0-9.,\s]+)").unwrap();
    // QIDI's total weight includes exchange waste; its later "used" footer does not.
    let mass_weight = Regex::new(r"(?i);\s*total\s+filament\s+weight\s*\[g\]\s*[=:]\s*([0-9.,\s]+)").unwrap();
    let layer = Regex::new(r"(?i)^;\s*(?:LAYER_CHANGE|CHANGE_LAYER|LAYER:\s*\d+)\s*$").unwrap();
    let m73 = Regex::new(r"(?i)^M73\b.*?\bR(\d+)").unwrap();
    let (e_mode, e_why) = scan_mode(path, &word_pattern)?;
    let mut time_s = None;
    let mut time_source: Option<&str> = None;
    let mut grams = None;
    let mut grams_source: Option<&str> = None;
    let mut m73_minutes = None;
    let (mut x, mut y, mut z) = (0.0_f64, 0.0_f64, 0.0_f64);
    let (mut minx, mut miny, mut maxx, mut maxy) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    let mut top_z: Option<f64> = None;
    let mut last_e = 0.0;
    let mut relative_e = e_mode == "relative";
    let mut absolute_moves = true;
    let mut relative_moves = false;
    let mut layers = 0;
    let mut extruding_moves = 0;
    let mut line_count = 0;
    for raw in lines(path)? {
        line_count += 1;
        if line_count > MAX_LINES {
            return Err("G-code line count exceeds gate scan limit".to_owned());
        }
        let raw = raw?;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with(';') {
            if layer.is_match(line) {
                layers += 1;
            }
            if time_s.is_none()
                && let Some(capture) = time_comment.captures(line)
                && let Some(seconds) = duration(&capture[1], &time_parts)
                && seconds != 0.0
            {
                time_s = Some(seconds);
                time_source = Some("header comment");
            }
            if (grams.is_none() || mass_weight.is_match(line))
                && let Some(capture) = mass_weight
                    .captures(line)
                    .or_else(|| mass_total.captures(line))
                    .or_else(|| mass_any.captures(line))
            {
                let mass: f64 = capture[1]
                    .split(|character: char| character == ',' || character.is_whitespace())
                    .filter(|piece| !piece.is_empty())
                    .map(|piece| piece.parse::<f64>())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .sum();
                if mass != 0.0 {
                    grams = Some(mass);
                    grams_source = Some("header comment");
                }
            }
            continue;
        }
        let head = line.split(';').next().unwrap_or("").trim();
        let word = head
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        match word.as_str() {
            "M73" => {
                if m73_minutes.is_none()
                    && let Some(capture) = m73.captures(head)
                {
                    m73_minutes = capture[1].parse::<f64>().ok();
                }
                continue;
            }
            "M82" => {
                relative_e = false;
                continue;
            }
            "M83" => {
                relative_e = true;
                continue;
            }
            "G90" => {
                absolute_moves = true;
                continue;
            }
            "G91" => {
                absolute_moves = false;
                relative_moves = true;
                continue;
            }
            "G92" => {
                if let Some(&value) = words(head.get(3..).unwrap_or(""), &word_pattern).get("E") {
                    last_e = value;
                }
                continue;
            }
            "G0" | "G1" | "G00" | "G01" => (),
            _ => continue,
        }
        let fields = words(head.get(2..).unwrap_or(""), &word_pattern);
        let mut extruding = false;
        if let Some(&e) = fields.get("E") {
            if relative_e {
                extruding = e > 0.0;
            } else {
                extruding = e > last_e;
                last_e = e;
            }
        }
        let previous = (x, y, z);
        if absolute_moves {
            x = fields.get("X").copied().unwrap_or(x);
            y = fields.get("Y").copied().unwrap_or(y);
            z = fields.get("Z").copied().unwrap_or(z);
        } else {
            x += fields.get("X").copied().unwrap_or(0.0);
            y += fields.get("Y").copied().unwrap_or(0.0);
            z += fields.get("Z").copied().unwrap_or(0.0);
        }
        if extruding {
            extruding_moves += 1;
            for (px, py) in [(previous.0, previous.1), (x, y)] {
                minx = minx.min(px);
                miny = miny.min(py);
                maxx = maxx.max(px);
                maxy = maxy.max(py);
            }
            top_z = Some(top_z.map_or(z, |old| old.max(z)));
        }
    }
    if time_s.is_none()
        && let Some(minutes) = m73_minutes.filter(|value| *value != 0.0)
    {
        time_s = Some(minutes * 60.0);
        time_source = Some("first M73 R");
    }
    let (min_mm, max_mm) = if extruding_moves > 0 {
        (
            json!([round3(minx), round3(miny)]),
            json!([round3(maxx), round3(maxy)]),
        )
    } else {
        (Value::Null, Value::Null)
    };
    Ok(json!({
        "time_s":time_s,"time_source":time_source,"grams":grams,"grams_source":grams_source,
        "min_mm":min_mm,"max_mm":max_mm,"top_z_mm":top_z,"layers":layers,
        "relative_moves":relative_moves,"extruding_moves":extruding_moves,"lines":line_count,
        "e_mode":e_mode,"e_mode_source":e_why
    }))
}
