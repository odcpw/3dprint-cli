//! Prusa/QIDI G-code and source-mesh facts for the Q2 slice kernel.
//!
//! `gcode-summary <file.gcode> [model] [--filament-profile <filament.json>]`:
//! with a filament profile the summary additionally reports `filament_g`
//! computed as Σ extruded E × filament cross-section × density (both read
//! from the profile, never hard-coded), the header's own gram figure next to
//! it, and `print_time_s` with its `time_basis` (`model_only` for
//! PrusaSlicer's "estimated printing time (normal mode)", `total_estimated`
//! for the QIDI/Orca "total estimated time"). Without the profile the output
//! is the historical Python-parity document, unchanged.
#[path = "gcode-summary/threemf.rs"]
mod threemf;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

type Document = BTreeMap<&'static str, Value>;
type Result<T> = std::result::Result<T, String>;

fn set(doc: &mut Document, key: &'static str, value: impl Into<Value>) {
    doc.insert(key, value.into());
}

fn rounded(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

#[derive(Default)]
struct Bounds {
    low: [Option<f64>; 3],
    high: [Option<f64>; 3],
}

impl Bounds {
    fn include(&mut self, point: [Option<f64>; 3]) {
        for (axis, value) in point.into_iter().enumerate() {
            if let Some(value) = value {
                self.low[axis] = Some(self.low[axis].map_or(value, |old| old.min(value)));
                self.high[axis] = Some(self.high[axis].map_or(value, |old| old.max(value)));
            }
        }
    }

    fn corners(&self) -> Option<(Vec<f64>, Vec<f64>, Vec<f64>)> {
        let mut low = Vec::with_capacity(3);
        let mut high = Vec::with_capacity(3);
        let mut size = Vec::with_capacity(3);
        for (lo, hi) in self.low.iter().zip(self.high) {
            let (Some(lo), Some(hi)) = (*lo, hi) else {
                return None;
            };
            low.push(rounded(lo));
            high.push(rounded(hi));
            size.push(rounded(hi - lo));
        }
        Some((low, high, size))
    }
}

fn duration(text: &str) -> i64 {
    let words = Regex::new(r"(\d+)\s*([dhms])").expect("duration regex");
    words
        .captures_iter(text)
        .map(|hit| {
            let value = hit[1].parse::<i64>().unwrap_or(0);
            value
                * match &hit[2] {
                    "d" => 86_400,
                    "h" => 3_600,
                    "m" => 60,
                    _ => 1,
                }
        })
        .sum()
}

/// Nominal filament accounting over the whole file: absolute/relative E,
/// `G92 E`, `M221`, and retraction recovery per tool (a retract's length is
/// recovered before extrusion counts again). Not delivered volume.
#[derive(Default)]
struct Extrusion {
    relative_e: bool,
    relative_xyz: bool,
    last_e: Option<f64>,
    factor: f64,
    tool: Option<u32>,
    held: BTreeMap<Option<u32>, f64>,
    /// Σ deposited E over every extruding command.
    extruded_mm: f64,
    /// The part of `extruded_mm` emitted under the `Custom` role.
    custom_mm: f64,
    commands_without_baseline: usize,
}
impl Extrusion {
    fn new() -> Self {
        Self {
            factor: 1.0,
            ..Self::default()
        }
    }
    fn deposit(&mut self, e: f64, custom: bool) {
        let relative = self.relative_e || self.relative_xyz;
        let delta = if relative {
            Some(e)
        } else {
            let d = self.last_e.map(|prior| e - prior);
            if d.is_none() {
                self.commands_without_baseline += 1;
            }
            d
        };
        self.last_e = if relative {
            Some(self.last_e.unwrap_or(0.0) + e)
        } else {
            Some(e)
        };
        let Some(delta) = delta.map(|d| d * self.factor) else {
            return;
        };
        let held = self.held.entry(self.tool).or_default();
        if delta < 0.0 {
            *held -= delta;
            return;
        }
        let recovered = delta.min(*held);
        *held -= recovered;
        let deposited = delta - recovered;
        self.extruded_mm += deposited;
        if custom {
            self.custom_mm += deposited;
        }
    }
}

/// Header values keyed by the comment text before `=` or `:` (QIDI's header
/// block writes `; total filament weight [g] : 1.41`, the config blocks `=`).
struct Scan {
    doc: Document,
    values: BTreeMap<String, f64>,
    time_basis: Option<&'static str>,
    model_time_s: Option<i64>,
    extrusion: Extrusion,
}

fn scan_gcode(path: &Path) -> Result<Scan> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let word = Regex::new(r"([XYZEF])(-?[\d.]+)").expect("gcode word regex");
    let feature = Regex::new(r";\s*(?:TYPE:|FEATURE:)\s*(.*)").expect("feature regex");
    let time_prusa = Regex::new(r";\s*estimated printing time \(normal mode\)\s*=\s*(.+)")
        .expect("Prusa time regex");
    let time_orca = Regex::new(r";\s*model printing time:\s*(.*?);\s*total estimated time:\s*(.+)")
        .expect("Orca time regex");
    let comment_value = Regex::new(r";\s*(.*?)\s*=\s*([-\d.]+)").expect("value regex");
    let colon_value = Regex::new(r"^;\s*([^=:]*?)\s*:\s*([-\d.]+)\s*$").expect("colon value regex");
    let mut doc = Document::new();
    set(&mut doc, "print_time_s", 0);
    set(&mut doc, "filament_g", 0.0);
    set(&mut doc, "filament_mm", 0.0);
    set(&mut doc, "filament_cm3", 0.0);
    set(&mut doc, "layer_height", Value::Null);
    set(&mut doc, "first_command", Value::Null);
    set(&mut doc, "preamble", json!([]));
    set(&mut doc, "preamble_heat", json!([]));
    set(&mut doc, "has_print_start", false);
    set(&mut doc, "has_print_end", false);
    set(&mut doc, "gcode_bbox_mm", Value::Null);
    set(&mut doc, "gcode_min_mm", Value::Null);
    set(&mut doc, "gcode_max_mm", Value::Null);
    set(&mut doc, "warning", "");
    let mut pos = [None; 3];
    let mut bounds = Bounds::default();
    let mut custom = false;
    let mut started = false;
    let mut last_time = None;
    let mut time_basis = None;
    let mut model_time_s = None;
    let mut last_values = BTreeMap::<String, f64>::new();
    let mut extrusion = Extrusion::new();

    for raw in BufReader::new(file).split(b'\n') {
        let raw = raw.map_err(|error| error.to_string())?;
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with(';') {
            if let Some(hit) = feature.captures(line) {
                custom = hit[1].trim() == "Custom";
            }
            if let Some(hit) = time_prusa.captures(line) {
                last_time = Some(duration(&hit[1]));
                time_basis = Some("model_only");
            } else if let Some(hit) = time_orca.captures(line) {
                last_time = Some(duration(&hit[2]));
                model_time_s = Some(duration(&hit[1]));
                time_basis = Some("total_estimated");
            }
            if let Some(hit) = comment_value.captures(line)
                && let Ok(value) = hit[2].parse::<f64>()
            {
                last_values.insert(hit[1].trim().to_owned(), value);
            } else if let Some(hit) = colon_value.captures(line)
                && let Ok(value) = hit[2].parse::<f64>()
            {
                last_values.insert(hit[1].trim().to_owned(), value);
            }
            continue;
        }
        let Some(token) = line.split_whitespace().next() else {
            continue;
        };
        if token == "PRINT_END" {
            set(&mut doc, "has_print_end", true);
        }
        if ![
            "EXCLUDE_OBJECT_DEFINE",
            "EXCLUDE_OBJECT_START",
            "EXCLUDE_OBJECT_END",
        ]
        .iter()
        .any(|prefix| token.starts_with(prefix))
        {
            if doc["first_command"].is_null() {
                set(&mut doc, "first_command", token);
            }
            if !started {
                if token == "PRINT_START" {
                    started = true;
                    set(&mut doc, "has_print_start", true);
                } else {
                    doc.get_mut("preamble")
                        .expect("preamble")
                        .as_array_mut()
                        .expect("array")
                        .push(json!(token));
                    if ["M104", "M109", "M140", "M190", "M141", "M191"].contains(&token) {
                        doc.get_mut("preamble_heat")
                            .expect("heat")
                            .as_array_mut()
                            .expect("array")
                            .push(json!(token));
                    }
                }
            } else if token == "PRINT_START" {
                set(&mut doc, "has_print_start", true);
            }
        }
        let command = line.split(';').next().unwrap_or(line);
        match token {
            "M82" => extrusion.relative_e = false,
            "M83" => extrusion.relative_e = true,
            "G90" => extrusion.relative_xyz = false,
            "G91" => extrusion.relative_xyz = true,
            "M221" => {
                if let Some(hit) = Regex::new(r"S(-?[\d.]+)").expect("M221 regex").captures(command)
                    && let Ok(v) = hit[1].parse::<f64>()
                    && v > 0.0
                {
                    extrusion.factor = v / 100.0;
                }
            }
            "G92" => {
                let mut args = BTreeMap::<char, f64>::new();
                for hit in word.captures_iter(command) {
                    if let Ok(v) = hit[2].parse::<f64>() {
                        args.insert(hit[1].chars().next().expect("axis"), v);
                    }
                }
                if args.is_empty() {
                    extrusion.last_e = Some(0.0);
                } else if let Some(e) = args.get(&'E') {
                    extrusion.last_e = Some(*e);
                }
            }
            _ => {}
        }
        if let Some(tool) = token
            .strip_prefix('T')
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u32>().ok())
        {
            extrusion.tool = Some(tool);
            extrusion.last_e = None;
        }
        if !["G0", "G1", "G2", "G3"].contains(&token) {
            continue;
        }
        let mut args = BTreeMap::<char, String>::new();
        for hit in word.captures_iter(command) {
            args.insert(hit[1].chars().next().expect("axis"), hit[2].to_owned());
        }
        let start = pos;
        for (axis, letter) in ['X', 'Y', 'Z'].into_iter().enumerate() {
            if let Some(value) = args.get(&letter).and_then(|text| text.parse::<f64>().ok()) {
                pos[axis] = Some(value);
            }
        }
        let e_word = args.get(&'E').and_then(|text| text.parse::<f64>().ok());
        if let Some(e) = e_word {
            extrusion.deposit(e, custom);
        }
        let extruding = e_word.is_some_and(|value| value > 0.0);
        if extruding && !custom {
            bounds.include(start);
            bounds.include(pos);
        }
    }
    if let Some(seconds) = last_time {
        set(&mut doc, "print_time_s", seconds);
    }
    for (comment, field) in [
        ("total filament used [g]", "filament_g"),
        ("filament used [mm]", "filament_mm"),
        ("filament used [cm3]", "filament_cm3"),
        ("layer_height", "layer_height"),
    ] {
        if let Some(value) = last_values.get(comment) {
            set(&mut doc, field, *value);
        }
    }
    if let Some((low, high, size)) = bounds.corners() {
        set(&mut doc, "gcode_min_mm", json!(low));
        set(&mut doc, "gcode_max_mm", json!(high));
        set(&mut doc, "gcode_bbox_mm", json!(size));
    }
    Ok(Scan {
        doc,
        values: last_values,
        time_basis,
        model_time_s,
        extrusion,
    })
}

struct FilamentProfile {
    path: String,
    sha256: String,
    diameter_mm: f64,
    density_g_cm3: f64,
}

/// Reads `filament_diameter` and `filament_density` from a slicer filament
/// profile JSON (QIDI/Orca style `["1.75"]` arrays, or plain numbers/strings).
fn filament_profile(path: &Path) -> Result<FilamentProfile> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    let number = |key: &str| -> Result<f64> {
        let raw = value
            .get(key)
            .ok_or_else(|| format!("{} has no {key}", path.display()))?;
        let raw = match raw {
            Value::Array(items) => items
                .first()
                .ok_or_else(|| format!("{} has an empty {key}", path.display()))?,
            other => other,
        };
        let parsed = match raw {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        parsed
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| format!("{} {key} is not a positive number", path.display()))
    };
    let digest = <sha2::Sha256 as sha2::Digest>::digest(&bytes);
    let mut sha256 = String::with_capacity(64);
    for byte in digest.iter() {
        sha256.push_str(&format!("{byte:02x}"));
    }
    Ok(FilamentProfile {
        path: path.display().to_string(),
        sha256,
        diameter_mm: number("filament_diameter")?,
        density_g_cm3: number("filament_density")?,
    })
}

fn append_metrics(scan: &Scan, profile: &FilamentProfile, doc: &mut Document) {
    let area_mm2 = std::f64::consts::PI * profile.diameter_mm.powi(2) / 4.0;
    let grams = scan.extrusion.extruded_mm * area_mm2 * profile.density_g_cm3 / 1000.0;
    let header = [
        "total filament weight [g]",
        "total filament used [g]",
        "filament used [g]",
    ]
    .into_iter()
    .find_map(|key| scan.values.get(key).map(|v| (key, *v)));
    set(
        doc,
        "filament_profile",
        json!({"path": profile.path, "sha256": profile.sha256}),
    );
    set(doc, "filament_diameter_mm", profile.diameter_mm);
    set(doc, "filament_density_g_cm3", profile.density_g_cm3);
    set(doc, "filament_area_mm2", area_mm2);
    set(doc, "filament_mm_extruded", scan.extrusion.extruded_mm);
    set(doc, "filament_mm_custom", scan.extrusion.custom_mm);
    set(
        doc,
        "filament_commands_without_baseline",
        scan.extrusion.commands_without_baseline,
    );
    set(doc, "filament_g", grams);
    match header {
        Some((key, value)) => {
            set(doc, "filament_g_header", value);
            set(doc, "filament_g_header_source", key);
            set(
                doc,
                "filament_g_header_relative_error",
                if value > 0.0 {
                    Value::from((grams - value).abs() / value)
                } else {
                    Value::Null
                },
            );
        }
        None => {
            set(doc, "filament_g_header", Value::Null);
            set(doc, "filament_g_header_source", Value::Null);
            set(doc, "filament_g_header_relative_error", Value::Null);
        }
    }
    set(
        doc,
        "time_basis",
        scan.time_basis.map_or(Value::Null, Value::from),
    );
    set(
        doc,
        "print_time_model_s",
        scan.model_time_s.map_or(Value::Null, Value::from),
    );
}

struct MeshStats {
    triangles: u64,
    painted: u64,
    bounds: Bounds,
}

impl MeshStats {
    fn empty() -> Self {
        Self {
            triangles: 0,
            painted: 0,
            bounds: Bounds::default(),
        }
    }

    fn append(&self, doc: &mut Document) {
        set(
            &mut *doc,
            "triangles",
            if self.triangles == 0 {
                Value::Null
            } else {
                json!(self.triangles)
            },
        );
        set(&mut *doc, "painted_triangles", self.painted);
        set(
            &mut *doc,
            "bbox_mm",
            self.bounds
                .low
                .iter()
                .zip(self.bounds.high)
                .map(|(lo, hi)| lo.zip(hi).map(|(lo, hi)| hi - lo))
                .collect::<Option<Vec<_>>>()
                .map_or(Value::Null, |size| json!(size)),
        );
    }
}

fn stl_stats(path: &Path) -> Result<MeshStats> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let mut stats = MeshStats::empty();
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes(bytes[80..84].try_into().expect("count bytes")) as usize;
        if count > 0 && count.checked_mul(50).and_then(|n| n.checked_add(84)) == Some(bytes.len()) {
            stats.triangles = count as u64;
            for chunk in bytes[84..].as_chunks::<50>().0 {
                for vertex in 0..3 {
                    let mut point = [None; 3];
                    for (axis, entry) in point.iter_mut().enumerate() {
                        let offset = 12 + vertex * 12 + axis * 4;
                        *entry = Some(f32::from_le_bytes(
                            chunk[offset..offset + 4].try_into().expect("float bytes"),
                        ) as f64);
                    }
                    if point.iter().flatten().any(|v| !v.is_finite()) {
                        return Err("STL has a non-finite vertex".into());
                    }
                    stats.bounds.include(point);
                }
            }
            return Ok(stats);
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("facet") => stats.triangles += 1,
            Some("vertex") => {
                let coords: Vec<_> = parts.take(3).collect();
                if coords.len() != 3 {
                    return Err("STL vertex requires three coordinates".into());
                }
                {
                    let mut point = [None; 3];
                    for (axis, coord) in coords.iter().enumerate() {
                        point[axis] =
                            Some(coord.parse::<f64>().map_err(|error| error.to_string())?);
                    }
                    if point.iter().flatten().any(|v| !v.is_finite()) {
                        return Err("STL has a non-finite vertex".into());
                    }
                    stats.bounds.include(point);
                }
            }
            _ => {}
        }
    }
    Ok(stats)
}

fn mesh_stats(path: &Path) -> Result<MeshStats> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".3mf") {
        threemf::stats(path)
    } else if lower.ends_with(".stl") {
        stl_stats(path)
    } else {
        Ok(MeshStats::empty())
    }
}

const USAGE: &str = "usage: gcode-summary <file.gcode> [model.stl|model.3mf] [--filament-profile <filament.json>] | --mesh <model.stl|model.3mf>";

fn run(args: &[String]) -> Result<Document> {
    if args.is_empty() {
        return Err(USAGE.to_owned());
    }
    if args[0] == "--mesh" {
        if args.len() != 2 {
            return Err("usage: gcode-summary --mesh <model.stl|model.3mf>".to_owned());
        }
        let mut doc = Document::new();
        mesh_stats(Path::new(&args[1]))?.append(&mut doc);
        return Ok(doc);
    }
    let mut positional = Vec::new();
    let mut profile = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--filament-profile" {
            let path = iter
                .next()
                .ok_or_else(|| "--filament-profile needs a path".to_owned())?;
            profile = Some(filament_profile(Path::new(path))?);
        } else if arg.starts_with("--") {
            return Err(format!("unknown option {arg}\n{USAGE}"));
        } else {
            positional.push(arg.clone());
        }
    }
    if positional.is_empty() || positional.len() > 2 {
        return Err(USAGE.to_owned());
    }
    let scan = scan_gcode(Path::new(&positional[0]))?;
    let mut doc = scan.doc.clone();
    MeshStats::empty().append(&mut doc);
    if let Some(mesh) = positional.get(1) {
        match mesh_stats(Path::new(mesh)) {
            Ok(stats) => stats.append(&mut doc),
            Err(error) => set(&mut doc, "warning", format!("mesh not parsed: {error}")),
        }
    }
    if let Some(profile) = &profile {
        append_metrics(&scan, profile, &mut doc);
    }
    Ok(doc)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(doc) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).expect("JSON summary")
            );
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(
                if args.is_empty() || (args[0] == "--mesh" && args.len() != 2) || error.starts_with("usage") {
                    2
                } else {
                    1
                },
            );
        }
    }
}
