//! Bounded interpretation of explicit G-code deposition for offline colour layout.

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::LazyLock;

static PARAMETER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([A-Z])\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+))").unwrap());
static COMMAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([GMT]\d+(?:\.\d+)?)(?:\s|[A-Z]|$)").unwrap());
static LINE_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^N\d+\s*").unwrap());
static LAYER_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^LAYER:\s*\d+$").unwrap());
static EXTRUDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bEXTRUDER=(\d+)\b").unwrap());

const MODEL_ROLES: [&str; 10] = [
    "Outer wall",
    "Inner wall",
    "Sparse infill",
    "Internal solid infill",
    "Top surface",
    "Bottom surface",
    "Bridge",
    "Overhang wall",
    "Gap infill",
    "Floating vertical shell",
];
const OTHER_ROLES: [&str; 9] = [
    "Prime tower",
    "Support",
    "Support interface",
    "Support transition",
    "Skirt",
    "Brim",
    "Custom",
    "Skirt/Brim",
    "Wipe tower",
];
const PASSIVE: [&str; 26] = [
    "M73",
    "M104",
    "M109",
    "M140",
    "M141",
    "M190",
    "M191",
    "M106",
    "M107",
    "M204",
    "M205",
    "M220",
    "M400",
    "M900",
    "SET_PRESSURE_ADVANCE",
    "SET_PRINT_STATS_INFO",
    "EXCLUDE_OBJECT_DEFINE",
    "EXCLUDE_OBJECT_START",
    "EXCLUDE_OBJECT_END",
    "DISABLE_BOX_HEATER",
    "BOX_TEMP_SET",
    "BUFFER_MONITORING",
    "DISABLE_ALL_SENSOR",
    "ENABLE_ALL_SENSOR",
    "INIT_SYNC_BUFFER_STATE",
    "SET_PRINT_MAIN_STATUS",
];
const OPAQUE: [&str; 13] = [
    "PRINT_START",
    "PRINT_END",
    "TIMELAPSE_TAKE_FRAME",
    "MOVE_TO_TRASH",
    "CLEAR_OOZE",
    "TOOL_CHANGE_START",
    "TOOL_CHANGE_END",
    "CUT_FILAMENT",
    "UNLOAD_T0",
    "UNLOAD_T1",
    "UNLOAD_T2",
    "UNLOAD_T3",
    "UNLOAD_FILAMENT",
];

fn canonical_role(role: &str) -> &str {
    match role {
        "External perimeter" => "Outer wall",
        "Perimeter" => "Inner wall",
        "Internal infill" => "Sparse infill",
        "Solid infill" => "Internal solid infill",
        "Top solid infill" => "Top surface",
        "Bridge infill" => "Bridge",
        "Overhang perimeter" => "Overhang wall",
        "Gap fill" => "Gap infill",
        "Support material" => "Support",
        "Support material interface" => "Support interface",
        "Wipe tower" => "Prime tower",
        _ => role,
    }
}

#[derive(Debug, Clone)]
pub struct Segment {
    pub line: usize,
    pub layer: usize,
    pub tool: u32,
    pub role: String,
    pub end_z: f64,
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub extrusion_mm: f64,
    pub width_mm: Option<f64>,
    pub height_mm: Option<f64>,
    /// Last G-code F word. M220, acceleration and flow limits may change actual speed.
    pub feed_mm_min: Option<f64>,
}

#[derive(Debug)]
pub struct Parser {
    xyz: [Option<f64>; 3],
    offset: [f64; 3],
    absolute: bool,
    relative_e: bool,
    last_e: Option<f64>,
    tool: Option<u32>,
    retracted: HashMap<Option<u32>, f64>,
    flow: f64,
    plane: String,
    role: String,
    width: Option<f64>,
    height: Option<f64>,
    feed_mm_min: Option<f64>,
    step: f64,
    chord_error: f64,
    max_lines: usize,
    pub layer: usize,
    pub lines: usize,
    pub role_counts: HashMap<String, usize>,
    pub opaque: HashMap<String, usize>,
    pub issues: Vec<Value>,
    pub issue_count: usize,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new(1.0, 0.01, 5_000_000).expect("default toolpath policy is valid")
    }
}

impl Parser {
    pub fn new(step: f64, chord_error: f64, max_lines: usize) -> Result<Self, String> {
        if !step.is_finite()
            || !(0.0..=1.0).contains(&step)
            || step == 0.0
            || !chord_error.is_finite()
            || !(0.0..=0.1).contains(&chord_error)
            || chord_error == 0.0
        {
            return Err("Use step in (0,1] mm and chord error in (0,.1] mm".to_owned());
        }
        if !(1..=5_000_000).contains(&max_lines) {
            return Err("Line budget must be an integer in [1,5000000]".to_owned());
        }
        Ok(Self {
            xyz: [None; 3],
            offset: [0.0; 3],
            absolute: true,
            relative_e: false,
            last_e: None,
            tool: None,
            retracted: HashMap::new(),
            flow: 1.0,
            plane: "G17".to_owned(),
            role: "unknown".to_owned(),
            width: None,
            height: None,
            feed_mm_min: None,
            step,
            chord_error,
            max_lines,
            layer: 0,
            lines: 0,
            role_counts: HashMap::new(),
            opaque: HashMap::new(),
            issues: Vec::new(),
            issue_count: 0,
        })
    }
}

impl Parser {
    pub fn current_tool(&self) -> Option<u32> {
        self.tool
    }

    fn issue(&mut self, line: usize, reason: impl Into<String>) {
        self.issue_count += 1;
        if self.issues.len() < 32 {
            self.issues
                .push(json!({"line":line,"reason":reason.into()}));
        }
    }

    pub fn consume(&mut self, number: usize, line: &str) -> Result<Vec<Segment>, String> {
        self.lines = number;
        if number > self.max_lines {
            return Err(
                "G-code line budget exceeded; use an explicit larger bounded analysis budget"
                    .to_owned(),
            );
        }
        if line.chars().count() > 16_384 {
            return Err("G-code line exceeds 16 KiB".to_owned());
        }
        let (raw_code, note) = line.split_once(';').unwrap_or((line, ""));
        let note = note.trim();
        if let Some(role) = note
            .strip_prefix("FEATURE:")
            .or_else(|| note.strip_prefix("TYPE:"))
        {
            self.role = canonical_role(role.trim()).to_owned();
        }
        if note == "CHANGE_LAYER" || note == "LAYER_CHANGE" || LAYER_NUMBER.is_match(note) {
            self.layer += 1;
        }
        if ["LINE_WIDTH:", "WIDTH:"]
            .iter()
            .any(|prefix| note.starts_with(prefix))
        {
            self.width = note
                .split_once(':')
                .and_then(|(_, tail)| tail.trim().parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value > 0.0);
            if self.width.is_none() {
                self.issue(number, "Invalid bead width");
            }
        }
        if ["LAYER_HEIGHT:", "HEIGHT:"]
            .iter()
            .any(|prefix| note.starts_with(prefix))
        {
            self.height = note
                .split_once(':')
                .and_then(|(_, tail)| tail.trim().parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value > 0.0);
            if self.height.is_none() {
                self.issue(number, "Invalid bead height");
            }
        }
        let code = LINE_NUMBER.replace(raw_code.trim(), "");
        let code = code
            .split_once('*')
            .map_or(code.as_ref(), |(head, _)| head)
            .trim();
        if code.is_empty() {
            return Ok(Vec::new());
        }
        let command = COMMAND
            .captures(code)
            .and_then(|c| c.get(1))
            .map_or_else(|| code.split_whitespace().next().unwrap(), |m| m.as_str());
        if PASSIVE.contains(&command) {
            return Ok(Vec::new());
        }
        if OPAQUE.contains(&command) {
            *self.opaque.entry(command.to_owned()).or_insert(0) += 1;
            if command == "PRINT_START"
                && let Some(value) = EXTRUDER.captures(code).and_then(|c| c.get(1))
                && let Ok(tool) = value.as_str().parse()
            {
                self.tool = Some(tool);
            }
            self.xyz = [None; 3];
            return Ok(Vec::new());
        }
        if let Some(value) = command
            .strip_prefix('T')
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        {
            self.tool = value.parse().ok();
            self.last_e = None;
            return Ok(Vec::new());
        }
        let tail = code[command.len()..].trim();
        if matches!(command, "M624" | "M625") {
            let valid = if command == "M625" {
                tail.is_empty()
            } else if tail.len() == 12 {
                STANDARD.decode(tail).is_ok_and(|mask| {
                    mask.len() == 8
                        && mask.iter().any(|x| *x != 0)
                        && STANDARD.encode(&mask) == tail
                })
            } else {
                false
            };
            if !valid {
                self.issue(number, "Invalid QIDI object label");
                self.xyz = [None; 3];
            }
            return Ok(Vec::new());
        }
        let matches: Vec<_> = PARAMETER.captures_iter(tail).collect();
        let mut args = HashMap::new();
        for pair in &matches {
            let key = pair[1].chars().next().unwrap();
            let value = pair[2].parse::<f64>().unwrap_or(f64::NAN);
            args.insert(key, value);
        }
        if (command.starts_with('G') || command.starts_with('M'))
            && (!PARAMETER.replace_all(tail, "").trim().is_empty() || args.len() != matches.len())
        {
            self.issue(number, "Unsupported or repeated numeric parameter");
            self.xyz = [None; 3];
            return Ok(Vec::new());
        }
        if args.values().any(|n| !n.is_finite()) {
            self.issue(number, "Nonfinite parameter");
            return Ok(Vec::new());
        }
        match command {
            "G90" => {
                self.absolute = true;
                return Ok(Vec::new());
            }
            "G91" => {
                self.absolute = false;
                return Ok(Vec::new());
            }
            "M82" => {
                self.relative_e = false;
                return Ok(Vec::new());
            }
            "M83" => {
                self.relative_e = true;
                return Ok(Vec::new());
            }
            "M221" => {
                let value = args.get(&'S').copied().unwrap_or(100.0) / 100.0;
                if value <= 0.0 {
                    self.issue(number, "Extrusion factor must be positive");
                } else {
                    self.flow = value;
                }
                return Ok(Vec::new());
            }
            "G17" | "G18" | "G19" => {
                self.plane = command.to_owned();
                return Ok(Vec::new());
            }
            "G21" | "G4" => return Ok(Vec::new()),
            "G28" => {
                self.xyz = [None; 3];
                self.offset = [0.0; 3];
                return Ok(Vec::new());
            }
            "G92" => {
                if args.is_empty() {
                    for axis in "XYZE".chars() {
                        args.insert(axis, 0.0);
                    }
                }
                if let Some(value) = args.get(&'E') {
                    self.last_e = Some(*value);
                }
                for (i, axis) in "XYZ".chars().enumerate() {
                    if let Some(value) = args.get(&axis) {
                        if let Some(prior) = self.xyz[i] {
                            self.offset[i] = prior - value;
                        } else {
                            self.issue(number, "G92 axis offset lacks known prior position");
                        }
                    }
                }
                return Ok(Vec::new());
            }
            "G0" | "G1" | "G2" | "G3" => {}
            _ => {
                self.issue(number, format!("Unsupported command: {command}"));
                self.xyz = [None; 3];
                return Ok(Vec::new());
            }
        }
        if let Some(feed) = args.get(&'F') {
            self.feed_mm_min = (*feed > 0.0).then_some(*feed);
        }
        let start = self.xyz;
        for (i, axis) in "XYZ".chars().enumerate() {
            if let Some(value) = args.get(&axis) {
                self.xyz[i] = if self.absolute {
                    Some(value + self.offset[i])
                } else {
                    self.xyz[i].map(|prior| prior + value)
                };
            }
        }
        let mut extrusion = 0.0;
        if let Some(value) = args.get(&'E') {
            let relative_move = self.relative_e || !self.absolute;
            if relative_move {
                extrusion = *value;
            } else if let Some(last) = self.last_e {
                extrusion = value - last;
            } else if MODEL_ROLES.contains(&self.role.as_str()) {
                self.issue(
                    number,
                    "Absolute extrusion has no baseline after tool change; require G92 E",
                );
            }
            self.last_e = if relative_move {
                self.last_e.map(|last| last + value)
            } else {
                Some(*value)
            };
        }
        extrusion *= self.flow;
        let held = self.retracted.entry(self.tool).or_insert(0.0);
        if extrusion < 0.0 {
            *held -= extrusion;
        }
        let recovery = extrusion.max(0.0).min(*held);
        *held -= recovery;
        let deposited = (extrusion - recovery).max(0.0);
        if deposited <= 0.0 || !"XYZIJ".chars().any(|axis| args.contains_key(&axis)) {
            return Ok(Vec::new());
        }
        let Some(start) = start.into_iter().collect::<Option<Vec<_>>>() else {
            if MODEL_ROLES.contains(&self.role.as_str()) {
                self.issue(number, "Model extrusion starts at unknown position/tool");
            }
            return Ok(Vec::new());
        };
        let Some(end) = self.xyz.into_iter().collect::<Option<Vec<_>>>() else {
            if MODEL_ROLES.contains(&self.role.as_str()) {
                self.issue(number, "Model extrusion starts at unknown position/tool");
            }
            return Ok(Vec::new());
        };
        if self.tool.is_none() {
            if MODEL_ROLES.contains(&self.role.as_str()) {
                self.issue(number, "Model extrusion starts at unknown position/tool");
            }
            return Ok(Vec::new());
        }
        if !MODEL_ROLES.contains(&self.role.as_str()) && !OTHER_ROLES.contains(&self.role.as_str())
        {
            self.issue(
                number,
                format!("Unrecognized extrusion role: {}", self.role),
            );
        }
        let points = if command == "G2" || command == "G3" {
            if self.plane != "G17" {
                self.issue(number, "Only XY plane arcs are supported");
                return Ok(Vec::new());
            }
            match arc_points(
                &start,
                &end,
                &args,
                command == "G2",
                self.step,
                self.chord_error,
            ) {
                Ok(points) => points,
                Err(message) => {
                    self.issue(number, message);
                    return Ok(Vec::new());
                }
            }
        } else {
            vec![[start[0], start[1], start[2]], [end[0], end[1], end[2]]]
        };
        let lengths: Vec<f64> = points.windows(2).map(|p| distance(p[0], p[1])).collect();
        let total: f64 = lengths.iter().sum();
        if total <= 0.0 {
            return Ok(Vec::new());
        }
        let mut trim = if extrusion != 0.0 {
            total * recovery / extrusion
        } else {
            0.0
        };
        let mut segments = Vec::new();
        let remaining = (total
            - if extrusion != 0.0 {
                total * recovery / extrusion
            } else {
                0.0
            })
        .max(1e-12);
        for (pair, mut length) in points.windows(2).zip(lengths) {
            if trim >= length {
                trim -= length;
                continue;
            }
            let mut start = pair[0];
            if trim > 0.0 {
                for axis in 0..3 {
                    start[axis] += (pair[1][axis] - start[axis]) * trim / length;
                }
                length -= trim;
                trim = 0.0;
            }
            let end = pair[1];
            let end_z = end[2];
            *self.role_counts.entry(self.role.clone()).or_insert(0) += 1;
            segments.push(Segment {
                line: number,
                layer: self.layer,
                tool: self.tool.unwrap(),
                role: self.role.clone(),
                end_z,
                start,
                end,
                extrusion_mm: deposited * length / remaining,
                width_mm: self.width,
                height_mm: self.height,
                feed_mm_min: self.feed_mm_min,
            });
        }
        Ok(segments)
    }
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn arc_points(
    start: &[f64],
    end: &[f64],
    args: &HashMap<char, f64>,
    clockwise: bool,
    step: f64,
    chord_error: f64,
) -> Result<Vec<[f64; 3]>, String> {
    if args.contains_key(&'R') || !(args.contains_key(&'I') || args.contains_key(&'J')) {
        return Err("Only relative I/J XY arc centres are supported".to_owned());
    }
    let cx = start[0] + args.get(&'I').copied().unwrap_or(0.0);
    let cy = start[1] + args.get(&'J').copied().unwrap_or(0.0);
    let radius = (start[0] - cx).hypot(start[1] - cy);
    let other = (end[0] - cx).hypot(end[1] - cy);
    if radius <= 0.0 || (radius - other).abs() > chord_error {
        return Err("Arc radius mismatch exceeds declared chord tolerance".to_owned());
    }
    let a = (start[1] - cy).atan2(start[0] - cx);
    let b = (end[1] - cy).atan2(end[0] - cx);
    let mut sweep = (b - a).rem_euclid(2.0 * PI);
    if clockwise {
        sweep -= 2.0 * PI;
    } else if sweep < 1e-12 {
        sweep = 2.0 * PI;
    }
    let angle = 2.0 * (1.0 - chord_error / radius).max(-1.0).acos();
    let count = ((sweep.abs() / angle.max(1e-9)).ceil() as usize)
        .max((sweep.abs() * radius / step).ceil() as usize)
        .max(((end[2] - start[2]).abs() / step).ceil() as usize)
        .max(1);
    if count > 10_000 {
        return Err("Arc subdivision budget exceeded".to_owned());
    }
    let mut points = Vec::with_capacity(count + 1);
    points.push([start[0], start[1], start[2]]);
    for i in 1..count {
        let t = i as f64 / count as f64;
        let phi = a + sweep * t;
        points.push([
            cx + radius * phi.cos(),
            cy + radius * phi.sin(),
            start[2] + (end[2] - start[2]) * t,
        ]);
    }
    points.push([end[0], end[1], end[2]]);
    Ok(points)
}

pub fn is_model_role(role: &str) -> bool {
    MODEL_ROLES.contains(&role)
}

/// Only commands used by the supported slicer dialects may pass the approval
/// scan. Firmware implementation of the named Q2 macros remains external.
pub(crate) fn known_non_temperature_command(head: &str) -> bool {
    matches!(
        head,
        "G0" | "G00"
            | "G1"
            | "G01"
            | "G2"
            | "G3"
            | "G4"
            | "G17"
            | "G21"
            | "G28"
            | "G90"
            | "G91"
            | "G92"
            | "M82"
            | "M83"
            | "M84"
            | "M201"
            | "M203"
            | "M207"
            | "M208"
            | "M221"
            | "M572"
            | "M593"
            | "M117"
            | "M118"
            | "M486"
            | "SET_VELOCITY_LIMIT"
    ) || (PASSIVE.contains(&head) && head != "BOX_TEMP_SET")
        || OPAQUE.contains(&head)
        || head
            .strip_prefix('T')
            .is_some_and(|n| n.parse::<u8>().is_ok_and(|n| n < 16))
}
