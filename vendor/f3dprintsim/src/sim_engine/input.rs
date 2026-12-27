//! Pure slicer metadata parsing shared by both command-line applications.
use regex::Regex;
use serde_json::{Value,json};
use std::{collections::BTreeMap,sync::LazyLock};
const SETTINGS: &[&str] = &[
    "filament_density",
    "filament_diameter",
    "filament_max_volumetric_speed",
    "nozzle_temperature",
    "nozzle_diameter",
    "temperature",
    "filament_type",
    "filament_colour",
    "extruder_colour",
    "layer_height",
    "slow_down_layer_time",
    "fan_cooling_layer_time",
    "first_layer_temperature",
];
static S_VALUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"S\s*([-+]?\d+(?:\.\d+)?)").unwrap());
static START_FACT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(BED|HOTEND|CHAMBER)=(\d+(?:\.\d+)?)").unwrap());
static DURATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*([dhms])").unwrap());
static SETTING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^;\s*([A-Za-z_]+)\s*[=:]\s*(.+?)\s*$").unwrap());
static FIRST_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[-+]?\d+(?:\.\d+)?").unwrap());
pub fn first_number(text: &str) -> Option<f64> {
    FIRST_NUMBER
        .find(text)
        .and_then(|hit| hit.as_str().parse().ok())
}

pub fn gcode_settings(text: &str) -> (BTreeMap<String, String>, Option<f64>) {
    let mut found = BTreeMap::new();
    let mut estimate = None;
    for line in text.lines().filter(|line| line.starts_with(';')) {
        let lower = line.to_ascii_lowercase();
        if lower.contains("estimated printing time") || lower.contains("total estimated time") {
            let body = line
                .split_once('=')
                .map(|(_, part)| part)
                .or_else(|| line.rsplit_once(':').map(|(_, part)| part))
                .unwrap_or(line);
            let parts: Vec<_> = DURATION.captures_iter(body).collect();
            if !parts.is_empty() {
                estimate = Some(
                    parts
                        .iter()
                        .map(|cap| {
                            cap[1].parse::<f64>().unwrap_or(0.0)
                                * match cap[2].to_ascii_lowercase().as_str() {
                                    "d" => 86400.0,
                                    "h" => 3600.0,
                                    "m" => 60.0,
                                    _ => 1.0,
                                }
                        })
                        .sum(),
                );
            }
            continue;
        }
        if let Some(cap) = SETTING.captures(line) {
            let key = &cap[1];
            if SETTINGS.contains(&key) {
                found
                    .entry(key.to_owned())
                    .or_insert_with(|| cap[2].to_owned());
            }
        }
    }
    (found, estimate)
}

pub fn print_start_facts(text: &str) -> Value {
    let mut facts = json!({"bed_c":null,"chamber_c":null,"hotend_c":null});
    for line in text.lines() {
        let code = line.split(';').next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        if code.starts_with("PRINT_START") {
            for cap in START_FACT.captures_iter(code) {
                let key = match &cap[1] {
                    "BED" => "bed_c",
                    "HOTEND" => "hotend_c",
                    _ => "chamber_c",
                };
                if facts[key].is_null() {
                    facts[key] = json!(cap[2].parse::<f64>().unwrap_or(0.0));
                }
            }
            continue;
        }
        let head = code.split_whitespace().next().unwrap_or("");
        let key = match head {
            "M140" | "M190" => "bed_c",
            "M141" | "M191" => "chamber_c",
            "M104" | "M109" => "hotend_c",
            _ => continue,
        };
        if facts[key].is_null()
            && let Some(value) = S_VALUE
                .captures(code)
                .and_then(|cap| cap[1].parse::<f64>().ok())
            && value != 0.0
        {
            facts[key] = json!(value);
        }
    }
    facts
}
