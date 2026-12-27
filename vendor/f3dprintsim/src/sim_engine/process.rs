//! Bounded G-code process stream: deposited moves, travels, extruder pulses and dwells.

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::LazyLock;

use crate::physics::motion::Profile;

static PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([A-Z])\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+))").unwrap());
static LAYER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^LAYER:\s*\d+$").unwrap());
static COMMAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([GMT]\d+(?:\.\d+)?)(?:\s|[A-Z]|$)").unwrap());
static LINE_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^N\d+\s*").unwrap());
static OBJECT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"NAME=(?:"([^"]+)"|(\S+))"#).unwrap());
static ADVANCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"ADVANCE\s*=\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+))").unwrap());
static SMOOTH_TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"SMOOTH_TIME\s*=\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+))").unwrap());
static EXTRUDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bEXTRUDER=(\d+)\b").unwrap());

const MODEL_ROLES: &[&str] = &[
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
const OTHER_ROLES: &[&str] = &[
    "Prime tower",
    "Support",
    "Support interface",
    "Support transition",
    "Skirt",
    "Brim",
    "Custom",
    "Skirt/Brim",
];
const PASSIVE: &[&str] = &[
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
const OPAQUE: &[&str] = &[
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

pub fn role_name(value: &str) -> &str {
    match value {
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
        other => other,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Extrude,
    Travel,
    Extruder,
    Dwell,
    /// Drain preceding queued motion; no additional dwell after it completes.
    Barrier,
    Macro,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProcessMove {
    pub kind: Kind,
    pub line: usize,
    pub start: Option<[f64; 3]>,
    pub end: Option<[f64; 3]>,
    pub tool: Option<u32>,
    pub role: String,
    pub layer: usize,
    pub width_mm: Option<f64>,
    pub height_mm: Option<f64>,
    pub comment_z: Option<f64>,
    pub extrusion_mm: f64,
    pub e_cmd_mm: f64,
    pub feed_mm_s: Option<f64>,
    pub accel_mm_s2: Option<f64>,
    pub fan: [f64; 2],
    pub nozzle_c: Option<f64>,
    pub bed_c: Option<f64>,
    pub chamber_c: Option<f64>,
    pub pressure_advance: Option<f64>,
    pub pressure_advance_smooth_time: Option<f64>,
    pub extrusion_factor: f64,
    pub object_name: String,
    pub layer_z: Option<f64>,
    pub retracted: bool,
    pub z_hop_mm: f64,
    pub lift: bool,
    pub wipe: bool,
    pub length_mm: f64,
    pub seconds: f64,
    pub macro_name: Option<String>,
}

#[derive(Clone, Debug)]
struct State {
    feed_mm_s: Option<f64>,
    accel_mm_s2: Option<f64>,
    fan: [f64; 2],
    nozzle_c: Option<f64>,
    bed_c: Option<f64>,
    chamber_c: Option<f64>,
    pressure_advance: Option<f64>,
    pressure_advance_smooth_time: Option<f64>,
    speed_factor: f64,
    extrusion_factor: f64,
    width_mm: Option<f64>,
    height_mm: Option<f64>,
    comment_z: Option<f64>,
    object_name: String,
}
impl Default for State {
    fn default() -> Self {
        Self {
            feed_mm_s: None,
            accel_mm_s2: None,
            fan: [0.0; 2],
            nozzle_c: None,
            bed_c: None,
            chamber_c: None,
            pressure_advance: None,
            pressure_advance_smooth_time: None,
            speed_factor: 1.0,
            extrusion_factor: 1.0,
            width_mm: None,
            height_mm: None,
            comment_z: None,
            object_name: "unlabelled".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExtrusionCoverage {
    pub commanded_mm: f64,
    pub placed_mm: f64,
    pub unplaced_mm: f64,
    pub arc_rejected_mm: f64,
}

#[derive(Debug)]
pub struct Parser {
    pub step_mm: f64,
    pub chord_error_mm: f64,
    pub max_lines: usize,
    xyz: [Option<f64>; 3],
    offset: [f64; 3],
    absolute: bool,
    relative_e: bool,
    last_e: Option<f64>,
    tool: Option<u32>,
    retracted: HashMap<Option<u32>, f64>,
    firmware: HashMap<Option<u32>, bool>,
    plane: String,
    role: String,
    width_mm: Option<f64>,
    height_mm: Option<f64>,
    layer_z: Option<f64>,
    deposit_z: Option<f64>,
    wipe: bool,
    state: State,
    pub layer: usize,
    pub lines: usize,
    pub issues: Vec<serde_json::Value>,
    pub issue_count: usize,
    pub opaque: HashMap<String, usize>,
    /// Explicit session assumptions only: these macros emit no motion or wait.
    pub no_op_macros: std::collections::HashSet<String>,
    pub ignored_macros: HashMap<String, usize>,
    pub role_counts: HashMap<String, usize>,
    pub retractions: usize,
    pub extrusion: ExtrusionCoverage,
}

impl Parser {
    pub fn new(step_mm: f64, chord_error_mm: f64, max_lines: usize) -> Result<Self, String> {
        if !step_mm.is_finite()
            || !(0.0..=1.0).contains(&step_mm)
            || step_mm == 0.0
            || !chord_error_mm.is_finite()
            || !(0.0..=0.1).contains(&chord_error_mm)
            || chord_error_mm == 0.0
        {
            return Err("Use step in (0,1] mm and chord error in (0,.1] mm".to_owned());
        }
        if !(1..=5_000_000).contains(&max_lines) {
            return Err("Line budget must be in [1,5000000]".to_owned());
        }
        Ok(Self {
            step_mm,
            chord_error_mm,
            max_lines,
            xyz: [None; 3],
            offset: [0.0; 3],
            absolute: true,
            relative_e: false,
            last_e: None,
            tool: None,
            retracted: HashMap::new(),
            firmware: HashMap::new(),
            plane: "G17".to_owned(),
            role: "unknown".to_owned(),
            width_mm: None,
            height_mm: None,
            layer_z: None,
            deposit_z: None,
            wipe: false,
            state: State::default(),
            layer: 0,
            lines: 0,
            issues: Vec::new(),
            issue_count: 0,
            opaque: HashMap::new(),
            no_op_macros: Default::default(),
            ignored_macros: HashMap::new(),
            role_counts: HashMap::new(),
            retractions: 0,
            extrusion: ExtrusionCoverage::default(),
        })
    }

    fn issue(&mut self, line: usize, reason: impl Into<String>) {
        self.issue_count += 1;
        if self.issues.len() < 32 {
            self.issues
                .push(serde_json::json!({"line":line,"reason":reason.into()}));
        }
    }

    fn move_base(&self, kind: Kind, line: usize) -> ProcessMove {
        ProcessMove {
            kind,
            line,
            start: None,
            end: None,
            tool: self.tool,
            role: self.role.clone(),
            layer: self.layer,
            width_mm: self.width_mm,
            height_mm: self.height_mm,
            comment_z: self.state.comment_z,
            extrusion_mm: 0.0,
            e_cmd_mm: 0.0,
            feed_mm_s: self.state.feed_mm_s,
            accel_mm_s2: self.state.accel_mm_s2,
            fan: self.state.fan,
            nozzle_c: self.state.nozzle_c,
            bed_c: self.state.bed_c,
            chamber_c: self.state.chamber_c,
            pressure_advance: self.state.pressure_advance,
            pressure_advance_smooth_time: self.state.pressure_advance_smooth_time,
            extrusion_factor: self.state.extrusion_factor,
            object_name: self.state.object_name.clone(),
            layer_z: self.layer_z.or(self.deposit_z),
            retracted: false,
            z_hop_mm: 0.0,
            lift: false,
            wipe: false,
            length_mm: 0.0,
            seconds: 0.0,
            macro_name: None,
        }
    }

    fn process_comment(&mut self, note: &str) {
        for (prefix, name) in [
            ("LINE_WIDTH:", 0),
            ("WIDTH:", 0),
            ("LAYER_HEIGHT:", 1),
            ("HEIGHT:", 1),
            ("Z_HEIGHT:", 2),
            ("Z:", 2),
        ] {
            if let Some(raw) = note.strip_prefix(prefix) {
                if let Ok(value) = raw.parse::<f64>()
                    && value.is_finite()
                    && value > 0.0
                {
                    match name {
                        0 => self.state.width_mm = Some(value),
                        1 => self.state.height_mm = Some(value),
                        _ => self.state.comment_z = Some(value),
                    }
                }
                return;
            }
        }
    }

    fn process_command(&mut self, command: &str, tail: &str, args: &NumericArgs) -> Option<f64> {
        if command == "EXCLUDE_OBJECT_START" {
            if let Some(capture) = OBJECT_NAME.captures(tail) {
                self.state.object_name = capture
                    .get(1)
                    .or_else(|| capture.get(2))
                    .unwrap()
                    .as_str()
                    .to_owned();
            }
            return None;
        }
        if command == "EXCLUDE_OBJECT_END" {
            self.state.object_name = "unlabelled".to_owned();
            return None;
        }
        if command == "M220" {
            if let Some(value) = args.get(&'S').filter(|v| **v > 0.0) {
                let old = self.state.speed_factor;
                self.state.speed_factor = value / 100.0;
                if let Some(feed) = &mut self.state.feed_mm_s {
                    *feed *= self.state.speed_factor / old;
                }
            }
            return None;
        }
        if command == "SET_PRESSURE_ADVANCE" {
            if let Some(capture) = ADVANCE.captures(tail) {
                self.state.pressure_advance = capture[1].parse().ok();
            }
            if let Some(capture) = SMOOTH_TIME.captures(tail) {
                self.state.pressure_advance_smooth_time = capture[1].parse().ok();
            }
            return None;
        }
        if command == "M900" {
            self.state.pressure_advance = args.get(&'K').copied();
            return None;
        }
        if !args.values().all(|v| v.is_finite()) {
            return None;
        }
        match command {
            "G0" | "G1" | "G2" | "G3" => {
                if let Some(feed) = args.get(&'F').filter(|value| **value > 0.0) {
                    self.state.feed_mm_s = Some(feed / 60.0 * self.state.speed_factor);
                }
            }
            "G4" => {
                return Some(
                    (args.get(&'P').copied().unwrap_or(0.0) / 1000.0
                        + args.get(&'S').copied().unwrap_or(0.0))
                    .max(0.0),
                );
            }
            "M104" | "M109" => {
                self.state.nozzle_c = args
                    .get(&'S')
                    .or_else(|| args.get(&'R'))
                    .copied()
                    .or(self.state.nozzle_c)
            }
            "M140" | "M190" => {
                self.state.bed_c = args
                    .get(&'S')
                    .or_else(|| args.get(&'R'))
                    .copied()
                    .or(self.state.bed_c)
            }
            "M141" | "M191" => {
                self.state.chamber_c = args
                    .get(&'S')
                    .or_else(|| args.get(&'R'))
                    .copied()
                    .or(self.state.chamber_c)
            }
            "M204" => {
                self.state.accel_mm_s2 = args
                    .get(&'S')
                    .or_else(|| args.get(&'P'))
                    .copied()
                    .filter(|v| *v > 0.0)
                    .or(self.state.accel_mm_s2)
            }
            "M106" | "M107" => {
                let index = args.get(&'P').copied().unwrap_or(0.0) as i32;
                let value = if command == "M107" {
                    0.0
                } else {
                    (args.get(&'S').copied().unwrap_or(255.0) / 255.0).clamp(0.0, 1.0)
                };
                if index == 0 {
                    self.state.fan[0] = value;
                } else if index == 2 {
                    self.state.fan[1] = value;
                }
            }
            _ => {}
        }
        None
    }

    pub fn consume(&mut self, line_number: usize, line: &str) -> Result<Vec<ProcessMove>, String> {
        self.lines = line_number;
        if line_number > self.max_lines {
            return Err("G-code line budget exceeded".to_owned());
        }
        if line.len() > 16_384 {
            return Err("G-code line exceeds 16 KiB".to_owned());
        }
        let (raw_code, raw_note) = line.split_once(';').unwrap_or((line, ""));
        let note = raw_note.trim();
        if let Some(role) = note
            .strip_prefix("FEATURE:")
            .or_else(|| note.strip_prefix("TYPE:"))
        {
            self.role = role_name(role.trim()).to_owned();
        }
        if note == "CHANGE_LAYER" || note == "LAYER_CHANGE" || LAYER.is_match(note) {
            self.layer += 1;
        }
        for (prefix, width) in [
            ("LINE_WIDTH:", true),
            ("WIDTH:", true),
            ("LAYER_HEIGHT:", false),
            ("HEIGHT:", false),
        ] {
            if let Some(value) = note.strip_prefix(prefix) {
                let parsed = value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0);
                if width {
                    self.width_mm = parsed;
                } else {
                    self.height_mm = parsed;
                }
                if parsed.is_none() {
                    self.issue(
                        line_number,
                        if width {
                            "Invalid bead width"
                        } else {
                            "Invalid bead height"
                        },
                    );
                }
                break;
            }
        }
        if let Some(raw) = note.strip_prefix("Z_HEIGHT:") {
            self.layer_z = raw.trim().parse().ok();
        }
        if note == "WIPE_START" {
            self.wipe = true;
        }
        if note == "WIPE_END" {
            self.wipe = false;
        }
        if !note.is_empty() {
            self.process_comment(note);
        }
        let stripped = LINE_NUMBER.replace(raw_code.trim(), "");
        let code = stripped.split('*').next().unwrap_or("").trim();
        if code.is_empty() {
            return Ok(Vec::new());
        }
        let command = COMMAND
            .captures(code)
            .map(|cap| cap[1].to_owned())
            .unwrap_or_else(|| code.split_whitespace().next().unwrap_or(code).to_owned());
        let tail = code[command.len()..].trim();
        let mut output = Vec::new();
        if self.no_op_macros.contains(&command) {
            *self.ignored_macros.entry(command).or_default() += 1;
            return Ok(output);
        }
        if command == "SET_PRESSURE_ADVANCE" && tail.contains("SMOOTH_TIME") {
            let value = SMOOTH_TIME
                .captures(tail)
                .and_then(|c| c[1].parse::<f64>().ok());
            if !value.is_some_and(|v| v.is_finite() && v > 0. && v <= 0.2) {
                self.issue(line_number, "SMOOTH_TIME must be in (0, 0.2] seconds");
                return Ok(output);
            }
        }
        let (args, complete) = numeric_args(tail);
        if let Some(seconds) = self.process_command(&command, tail, &args)
            && seconds > 0.0
        {
            let mut dwell = self.move_base(Kind::Dwell, line_number);
            dwell.seconds = seconds;
            output.push(dwell);
        }
        if command == "M400" {
            if !tail.is_empty() {
                self.issue(line_number, "M400 queue barrier has unsupported parameters");
                self.xyz = [None; 3];
                return Ok(output);
            }
            // The motion stepper drains its pending move to zero exit velocity.
            // This event adds no dwell after that drain; ignoring it would let
            // the following move carry velocity across a commanded full stop.
            output.push(self.move_base(Kind::Barrier, line_number));
            return Ok(output);
        }
        if matches!(
            command.as_str(),
            "M109" | "M190" | "M191" | "M0" | "M1" | "M25"
        ) {
            let mut wait = self.move_base(Kind::Macro, line_number);
            // Heater waits do not command motion. Preserve the known nozzle
            // location so a subsequent modeled dwell can evolve pressure there.
            // Unknown macros/operator interventions still invalidate location.
            if matches!(command.as_str(), "M109" | "M190" | "M191") {
                wait.start = known(self.xyz);
            }
            // A target is not an elapsed duration. Keep each wait distinct; the
            // direct adapter accepts exact-event-bound duration assumptions.
            wait.macro_name = Some(format!("unresolved-wait:{line_number}:{command}"));
            output.push(wait);
            return Ok(output);
        }
        if PASSIVE.contains(&command.as_str()) {
            return Ok(output);
        }
        if OPAQUE.contains(&command.as_str()) {
            if command == "PRINT_START"
                && let Some(tool) = EXTRUDER
                    .captures(tail)
                    .and_then(|value| value[1].parse::<u32>().ok())
            {
                self.tool = Some(tool);
            }
            *self.opaque.entry(command.clone()).or_default() += 1;
            self.xyz = [None; 3];
            let mut macro_move = self.move_base(Kind::Macro, line_number);
            macro_move.macro_name = Some(command);
            output.push(macro_move);
            return Ok(output);
        }
        if let Some(tool) = command
            .strip_prefix('T')
            .and_then(|raw| raw.parse::<u32>().ok())
        {
            self.tool = Some(tool);
            self.last_e = None;
            return Ok(output);
        }
        if command == "M624" || command == "M625" {
            let valid = if command == "M625" {
                tail.is_empty()
            } else if tail.len() == 12 {
                STANDARD.decode(tail).is_ok_and(|bytes| {
                    bytes.len() == 8
                        && bytes.iter().any(|b| *b != 0)
                        && STANDARD.encode(bytes) == tail
                })
            } else {
                false
            };
            if !valid {
                self.issue(line_number, "Invalid QIDI object label");
                self.xyz = [None; 3];
            }
            return Ok(output);
        }
        if (command.starts_with('G') || command.starts_with('M')) && !complete {
            self.issue(line_number, "Unsupported or repeated numeric parameter");
            self.xyz = [None; 3];
            return Ok(output);
        }
        if !args.values().all(|v| v.is_finite()) {
            self.issue(line_number, "Nonfinite parameter");
            return Ok(output);
        }
        match command.as_str() {
            "G90" => {
                self.absolute = true;
                return Ok(output);
            }
            "G91" => {
                self.absolute = false;
                return Ok(output);
            }
            "M82" => {
                self.relative_e = false;
                return Ok(output);
            }
            "M83" => {
                self.relative_e = true;
                return Ok(output);
            }
            "M221" => {
                let factor = args.get(&'S').copied().unwrap_or(100.0) / 100.0;
                if factor <= 0.0 {
                    self.issue(line_number, "Extrusion factor must be positive");
                } else {
                    self.state.extrusion_factor = factor;
                }
                return Ok(output);
            }
            "G17" | "G18" | "G19" => {
                self.plane = command;
                return Ok(output);
            }
            "G21" | "G4" => return Ok(output),
            "G28" => {
                self.xyz = [None; 3];
                self.offset = [0.0; 3];
                return Ok(output);
            }
            "G92" => {
                let g92 = if args.is_empty() {
                    NumericArgs::from([('X', 0.0), ('Y', 0.0), ('Z', 0.0), ('E', 0.0)])
                } else {
                    args
                };
                if let Some(e) = g92.get(&'E') {
                    self.last_e = Some(*e);
                }
                for (index, axis) in ['X', 'Y', 'Z'].into_iter().enumerate() {
                    if let Some(value) = g92.get(&axis) {
                        if let Some(position) = self.xyz[index] {
                            self.offset[index] = position - value;
                        } else {
                            self.issue(line_number, "G92 axis offset lacks known prior position");
                        }
                    }
                }
                return Ok(output);
            }
            "G10" | "G11" => {
                if command == "G10"
                    && !(self.retracted.get(&self.tool).copied().unwrap_or(0.0) > 1e-9
                        || self.firmware.get(&self.tool).copied().unwrap_or(false))
                {
                    self.retractions += 1;
                }
                self.firmware.insert(self.tool, command == "G10");
                return Ok(output);
            }
            "G0" | "G1" | "G2" | "G3" => {}
            _ => {
                self.issue(line_number, format!("Unsupported command: {command}"));
                self.xyz = [None; 3];
                let mut barrier = self.move_base(Kind::Macro, line_number);
                barrier.macro_name = Some(command);
                output.push(barrier);
                return Ok(output);
            }
        }
        let start = self.xyz;
        for (index, axis) in ['X', 'Y', 'Z'].into_iter().enumerate() {
            if let Some(value) = args.get(&axis) {
                self.xyz[index] = if self.absolute {
                    Some(value + self.offset[index])
                } else {
                    self.xyz[index].map(|position| position + value)
                };
            }
        }
        let mut extrusion = 0.0;
        if let Some(e) = args.get(&'E') {
            let relative = self.relative_e || !self.absolute;
            if relative {
                extrusion = *e;
            } else if let Some(last) = self.last_e {
                extrusion = e - last;
            } else if MODEL_ROLES.contains(&self.role.as_str()) {
                self.issue(
                    line_number,
                    "Absolute extrusion has no baseline after tool change; require G92 E",
                );
            }
            self.last_e = if relative {
                self.last_e.map(|last| last + e)
            } else {
                Some(*e)
            };
        }
        extrusion *= self.state.extrusion_factor;
        let before = self.retracted.get(&self.tool).copied().unwrap_or(0.0) > 1e-9
            || self.firmware.get(&self.tool).copied().unwrap_or(false);
        if extrusion < 0.0 {
            *self.retracted.entry(self.tool).or_default() -= extrusion;
        }
        let recovery = extrusion
            .max(0.0)
            .min(self.retracted.get(&self.tool).copied().unwrap_or(0.0));
        *self.retracted.entry(self.tool).or_default() -= recovery;
        let deposited = (extrusion - recovery).max(0.0);
        let motion = ['X', 'Y', 'Z', 'I', 'J']
            .iter()
            .any(|axis| args.contains_key(axis));
        if deposited <= 0.0 || !motion {
            if !before
                && (self.retracted.get(&self.tool).copied().unwrap_or(0.0) > 1e-9
                    || self.firmware.get(&self.tool).copied().unwrap_or(false))
            {
                self.retractions += 1;
            }
            if motion && let (Some(a), Some(b)) = (known(start), known(self.xyz)) {
                // Retracting/wiping and nonextruding arcs have the same
                // bounded geometry as depositing arcs, including full circles.
                // A chord changes timing and pressure before later deposition.
                let points = if matches!(command.as_str(), "G2" | "G3") {
                    if self.plane != "G17" {
                        self.issue(line_number, "Only XY plane arcs are supported");
                        return Ok(output);
                    }
                    match arc_points(
                        a,
                        b,
                        &args,
                        command == "G2",
                        self.step_mm,
                        self.chord_error_mm,
                    ) {
                        Ok(points) => points,
                        Err(error) => {
                            self.issue(line_number, error);
                            return Ok(output);
                        }
                    }
                } else {
                    vec![a, b]
                };
                let lengths: Vec<f64> = points
                    .windows(2)
                    .map(|pair| distance(pair[0], pair[1]))
                    .collect();
                let total: f64 = lengths.iter().sum();
                for (pair, length) in points.windows(2).zip(lengths) {
                    if length <= 0.0 {
                        continue;
                    }
                    let mut travel = self.move_base(Kind::Travel, line_number);
                    travel.start = Some(pair[0]);
                    travel.end = Some(pair[1]);
                    travel.length_mm = length;
                    travel.retracted = before || extrusion < 0.0;
                    travel.wipe = self.wipe || extrusion < 0.0;
                    travel.e_cmd_mm = extrusion * (length / total);
                    if let Some(z) = travel.layer_z {
                        travel.z_hop_mm = (pair[0][2].max(pair[1][2]) - z).max(0.0);
                        travel.lift = pair[0][2] <= z + 1e-6 && pair[1][2] > z;
                    }
                    output.push(travel);
                }
            } else if extrusion != 0.0 && !motion {
                let mut pulse = self.move_base(Kind::Extruder, line_number);
                pulse.start = known(self.xyz);
                pulse.e_cmd_mm = extrusion;
                output.push(pulse);
            }
            return Ok(output);
        }
        self.extrusion.commanded_mm += deposited;
        let (Some(a), Some(b), Some(_tool)) = (known(start), known(self.xyz), self.tool) else {
            if MODEL_ROLES.contains(&self.role.as_str()) {
                self.issue(
                    line_number,
                    "Model extrusion starts at unknown position/tool",
                );
            }
            self.extrusion.unplaced_mm += deposited;
            return Ok(output);
        };
        if !MODEL_ROLES.contains(&self.role.as_str()) && !OTHER_ROLES.contains(&self.role.as_str())
        {
            self.issue(
                line_number,
                format!("Unrecognized extrusion role: {}", self.role),
            );
        }
        let points = if command == "G2" || command == "G3" {
            if self.plane != "G17" {
                self.issue(line_number, "Only XY plane arcs are supported");
                self.extrusion.arc_rejected_mm += deposited;
                return Ok(output);
            }
            match arc_points(
                a,
                b,
                &args,
                command == "G2",
                self.step_mm,
                self.chord_error_mm,
            ) {
                Ok(points) => points,
                Err(error) => {
                    self.issue(line_number, error);
                    self.extrusion.arc_rejected_mm += deposited;
                    return Ok(output);
                }
            }
        } else {
            vec![a, b]
        };
        let lengths: Vec<f64> = points
            .windows(2)
            .map(|pair| distance(pair[0], pair[1]))
            .collect();
        let total: f64 = lengths.iter().sum();
        if total <= 0.0 {
            self.extrusion.unplaced_mm += deposited;
            return Ok(output);
        }
        self.extrusion.placed_mm += deposited;
        let mut trim = if extrusion != 0.0 {
            total * recovery / extrusion
        } else {
            0.0
        };
        let remaining = (total - trim).max(1e-12);
        for (pair, length) in points.windows(2).zip(lengths) {
            let mut start = pair[0];
            let end = pair[1];
            let mut piece_len = length;
            if trim >= piece_len {
                let mut segment = self.move_base(Kind::Extrude, line_number);
                segment.start = Some(start);
                segment.end = Some(end);
                segment.e_cmd_mm = extrusion * piece_len / total;
                output.push(segment);
                trim -= piece_len;
                continue;
            }
            if trim > 0.0 {
                let cut =
                    std::array::from_fn(|i| start[i] + (end[i] - start[i]) * trim / piece_len);
                let mut segment = self.move_base(Kind::Extrude, line_number);
                segment.start = Some(start);
                segment.end = Some(cut);
                segment.e_cmd_mm = extrusion * trim / total;
                output.push(segment);
                start = cut;
                piece_len -= trim;
                trim = 0.0;
            }
            *self.role_counts.entry(self.role.clone()).or_default() += 1;
            let mut segment = self.move_base(Kind::Extrude, line_number);
            segment.start = Some(start);
            segment.end = Some(end);
            segment.extrusion_mm = deposited * piece_len / remaining;
            segment.e_cmd_mm = extrusion * piece_len / total;
            segment.length_mm = piece_len;
            self.deposit_z = Some(end[2]);
            output.push(segment);
        }
        Ok(output)
    }
}

fn known(input: [Option<f64>; 3]) -> Option<[f64; 3]> {
    Some([input[0]?, input[1]?, input[2]?])
}

// G-code numeric parameters have exactly 26 possible keys. Keep the existing
// grammar and overwrite semantics while avoiding a heap allocation per line.
#[derive(Default)]
pub struct NumericArgs {
    values: [f64; 26],
    present: u32,
}
impl NumericArgs {
    fn get(&self, key: &char) -> Option<&f64> {
        let index = *key as usize - 'A' as usize;
        (self.present & (1 << index) != 0).then(|| &self.values[index])
    }
    fn contains_key(&self, key: &char) -> bool {
        self.get(key).is_some()
    }
    fn is_empty(&self) -> bool {
        self.present == 0
    }
    fn insert(&mut self, key: char, value: f64) -> Option<f64> {
        let old = self.get(&key).copied();
        let index = key as usize - 'A' as usize;
        self.values[index] = value;
        self.present |= 1 << index;
        old
    }
    fn values(&self) -> impl Iterator<Item = &f64> {
        self.values
            .iter()
            .enumerate()
            .filter_map(|(i, v)| (self.present & (1 << i) != 0).then_some(v))
    }
}
// Shared FS02 arc intake has already validated single uppercase parameter keys.
impl FromIterator<(char, f64)> for NumericArgs {
    fn from_iter<T: IntoIterator<Item = (char, f64)>>(items: T) -> Self {
        let mut result = Self::default();
        for (key, value) in items {
            result.insert(key, value);
        }
        result
    }
}
impl<const N: usize> From<[(char, f64); N]> for NumericArgs {
    fn from(items: [(char, f64); N]) -> Self {
        let mut result = Self::default();
        for (key, value) in items {
            result.insert(key, value);
        }
        result
    }
}

fn numeric_args(tail: &str) -> (NumericArgs, bool) {
    let mut args = NumericArgs::default();
    let mut complete = true;
    let mut end = 0;
    for capture in PARAM.captures_iter(tail) {
        let matched = capture.get(0).unwrap();
        complete &= tail[end..matched.start()].trim().is_empty();
        end = matched.end();
        let key = capture[1].as_bytes()[0] as char;
        match capture[2].parse::<f64>() {
            Ok(value) => complete &= args.insert(key, value).is_none(),
            Err(_) => complete = false,
        }
    }
    complete &= tail[end..].trim().is_empty();
    (args, complete)
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

pub fn arc_points(
    start: [f64; 3],
    end: [f64; 3],
    args: &NumericArgs,
    clockwise: bool,
    step: f64,
    chord_error: f64,
) -> Result<Vec<[f64; 3]>, String> {
    if args.contains_key(&'R') || !(args.contains_key(&'I') || args.contains_key(&'J')) {
        return Err("Only relative I/J XY arc centres are supported".to_owned());
    }
    let centre = [
        start[0] + args.get(&'I').copied().unwrap_or(0.0),
        start[1] + args.get(&'J').copied().unwrap_or(0.0),
    ];
    let radius = (start[0] - centre[0]).hypot(start[1] - centre[1]);
    let other = (end[0] - centre[0]).hypot(end[1] - centre[1]);
    if radius <= 0.0 || (radius - other).abs() > chord_error {
        return Err("Arc radius mismatch exceeds declared chord tolerance".to_owned());
    }
    let a = (start[1] - centre[1]).atan2(start[0] - centre[0]);
    let b = (end[1] - centre[1]).atan2(end[0] - centre[0]);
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
    let mut result = Vec::with_capacity(count + 1);
    result.push(start);
    for index in 1..count {
        let t = index as f64 / count as f64;
        let phi = a + sweep * t;
        result.push([
            centre[0] + radius * phi.cos(),
            centre[1] + radius * phi.sin(),
            start[2] + (end[2] - start[2]) * t,
        ]);
    }
    result.push(end);
    Ok(result)
}

#[derive(Clone, Debug)]
pub struct MotionMachine {
    pub square_corner_velocity_mm_s: f64,
    pub default_accel_mm_s2: f64,
    pub max_accel_mm_s2: Option<f64>,
    pub max_velocity_mm_s: Option<f64>,
    pub minimum_cruise_ratio: f64,
    pub macro_seconds: HashMap<String, f64>,
}

#[derive(Clone, Debug)]
pub struct TimedMove {
    pub move_data: ProcessMove,
    pub started_s: f64,
    pub duration_s: f64,
    pub profile: Option<Profile>,
    pub direction: [f64; 3],
}

#[derive(Clone, Copy)]
struct MoveDescription {
    direction: [f64; 3],
    speed: f64,
    accel: f64,
    length: f64,
}

fn junction_v2(previous: MoveDescription, current: MoveDescription, scv: f64) -> f64 {
    let mut cosine = -previous
        .direction
        .iter()
        .zip(current.direction)
        .map(|(a, b)| a * b)
        .sum::<f64>();
    let limit = previous.speed.powi(2).min(current.speed.powi(2));
    if cosine < -0.999999 {
        return limit;
    }
    cosine = cosine.min(0.999999);
    let sine_half = (0.5 * (1.0 - cosine)).sqrt();
    let ratio_jd = sine_half / (1.0 - sine_half);
    let tan_half = sine_half / (0.5 * (1.0 + cosine)).sqrt();
    let accel = previous.accel.min(current.accel);
    let deviation = scv * scv * (2.0_f64.sqrt() - 1.0) / accel;
    limit
        .min(ratio_jd * deviation * accel)
        .min(0.5 * current.length * tan_half * current.accel)
        .min(0.5 * previous.length * tan_half * previous.accel)
}

/// Pre-I9(a) single-move timing: the minimum-cruise-ratio cap in single-move form and the
/// exit-raising profile. Bit-for-bit the old arithmetic; only `Lookahead::OnePassLegacy`
/// runs it.
fn flush_one_pass(
    pending: (ProcessMove, MoveDescription, f64),
    exit: f64,
    clock: &mut f64,
    ratio: f64,
) -> (TimedMove, f64) {
    let (move_data, description, entry) = pending;
    let mut cruise = description.speed;
    if ratio > 0.0 {
        let cap2 = (entry * entry + exit * exit) / 2.0
            + description.length * description.accel * (1.0 - ratio);
        cruise = cruise
            .min(cap2.sqrt())
            .max(entry.min(exit).min(cruise))
            .max(1e-3);
    }
    let profile =
        Profile::one_pass_legacy(description.length, entry, cruise, exit, description.accel);
    let began = *clock;
    *clock += profile.duration_s;
    let last = profile.phases.last().map_or(0.0, |phase| phase.exit_mm_s);
    (
        TimedMove {
            move_data,
            started_s: began,
            duration_s: profile.duration_s,
            profile: Some(profile),
            direction: description.direction,
        },
        last,
    )
}

/// Which motion planner `TimedStepper` runs.
///
/// Every `MotionMachine` in the crate is a struct literal at its call site, so the switch is a
/// per-process environment variable (`Lookahead::ENV`) read by `TimedStepper::new`; explicit
/// construction goes through `TimedStepper::with_lookahead`. The one-pass planner stays for
/// one release after I9(a) (PLAN-AMENDMENTS §6) so I9(c)'s layer-time threshold can be
/// checked under both models, then it and `Profile::one_pass_legacy` go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lookahead {
    /// Buffered two-pass planner: a forward pass bounds each junction by the corner model and
    /// by what the previous move can accelerate to, a reverse pass bounds it by what every
    /// later move can decelerate to before the next full stop. Flushed at barriers, dwells,
    /// extruder-only moves and unknown macros, which are genuine queue drains.
    #[default]
    TwoPass,
    /// The pre-I9(a) stepper: one pending move, no reverse pass, exit velocity raised when a
    /// move is too short to brake (DIAGNOSIS §2.5 D4).
    OnePassLegacy,
}

impl Lookahead {
    pub const ENV: &str = "FSLICER_MOTION_LOOKAHEAD";

    /// `one-pass`, `one-pass-legacy` or `legacy` selects the pre-I9(a) stepper; unset or any
    /// other value is the two-pass planner.
    pub fn from_env() -> Self {
        match std::env::var(Self::ENV).as_deref().map(str::trim) {
            Ok("one-pass") | Ok("one-pass-legacy") | Ok("legacy") => Self::OnePassLegacy,
            _ => Self::TwoPass,
        }
    }
}

/// A queued move's forward-pass limits, all as speed² (mm²/s²): the cap on its start speed
/// from the corner model and from what the previous move can accelerate to, and the speed²
/// it can itself gain over its length. The minimum-cruise-ratio track is the same recurrence
/// with the gain scaled by `1 − ratio`, so a run of short moves is not planned to accelerate
/// straight into a deceleration.
///
/// Recurrences re-implemented in original Rust from Klipper `klippy/toolhead.py` (lines
/// 47-59 and 66-99); no source was copied and no function correspondence is claimed. See
/// research/fslicer/takeover-20260929/RESEARCH.md §6.5.
#[derive(Clone, Copy)]
struct Limits {
    description: MoveDescription,
    max_cruise_v2: f64,
    delta_v2: f64,
    mcr_delta_v2: f64,
    max_start_v2: f64,
    max_mcr_start_v2: f64,
}

fn forward_limits(
    previous: Option<&Limits>,
    description: MoveDescription,
    machine: &MotionMachine,
) -> Limits {
    let delta_v2 = 2.0 * description.length * description.accel;
    let ratio = machine.minimum_cruise_ratio.clamp(0.0, 1.0);
    let mcr_delta_v2 = delta_v2 * (1.0 - ratio);
    let (max_start_v2, max_mcr_start_v2) = previous.map_or((0.0, 0.0), |p| {
        let corner = junction_v2(
            p.description,
            description,
            machine.square_corner_velocity_mm_s,
        )
        .max(0.0);
        let max_start_v2 = corner.min(p.max_start_v2 + p.delta_v2);
        (
            max_start_v2,
            max_start_v2.min(p.max_mcr_start_v2 + p.mcr_delta_v2),
        )
    });
    Limits {
        description,
        max_cruise_v2: description.speed * description.speed,
        delta_v2,
        mcr_delta_v2,
        max_start_v2,
        max_mcr_start_v2,
    }
}

/// One move's planned junction speeds² after the reverse pass.
#[derive(Clone, Copy, Default)]
struct Junctions {
    start_v2: f64,
    cruise_v2: f64,
    end_v2: f64,
    /// Both tracks are held by this move's own junction cap, not by the assumed stop at the
    /// end of the buffer, so no later move can raise this start.
    junction_bound: bool,
    /// The reverse pass fixed a new peak cruise here, so with `junction_bound` at the next
    /// move nothing before this one depends on anything after it.
    peak_set: bool,
}

/// Reverse pass assuming a full stop after the last queued move. Each start is the smaller of
/// its forward cap and what the rest of the queue can brake from; the cruise is the smaller
/// of the triangle peak between its start and its reachable start, the commanded speed and
/// the minimum-cruise-ratio peak. A move that cannot accelerate at all on the ratio track (a
/// pure deceleration) takes its cruise from the nearest earlier move that can, capped by its
/// own start, so a decelerating run is monotone.
///
/// Pass re-implemented in original Rust from Klipper `klippy/toolhead.py` (lines 100-114
/// and 135-200); no source was copied and no function correspondence is claimed. See
/// research/fslicer/takeover-20260929/RESEARCH.md §6.5.
fn reverse_plan(limits: &[Limits]) -> Vec<Junctions> {
    let mut plan = vec![Junctions::default(); limits.len()];
    let mut delayed: Vec<usize> = Vec::new();
    let (mut next_start_v2, mut next_mcr_v2, mut peak_v2) = (0.0, 0.0, f64::INFINITY);
    for i in (0..limits.len()).rev() {
        let m = &limits[i];
        let reachable_v2 = next_start_v2 + m.delta_v2;
        let start_v2 = m.max_start_v2.min(reachable_v2);
        let reachable_mcr_v2 = next_mcr_v2 + m.mcr_delta_v2;
        let mcr_v2 = m.max_mcr_start_v2.min(reachable_mcr_v2);
        let triangle_v2 = ((start_v2 + reachable_v2) * 0.5).min(m.max_cruise_v2);
        let accelerates = mcr_v2 < reachable_mcr_v2;
        let mut peak_set = false;
        if accelerates {
            if mcr_v2 + m.mcr_delta_v2 > next_mcr_v2 || !delayed.is_empty() {
                peak_v2 = (mcr_v2 + reachable_mcr_v2) * 0.5;
                peak_set = true;
                let mut cap = peak_v2;
                for &k in delayed.iter().rev() {
                    cap = cap.min(plan[k].start_v2);
                    plan[k].cruise_v2 = cap;
                }
                delayed.clear();
            }
            plan[i].cruise_v2 = triangle_v2.min(peak_v2);
        } else {
            plan[i].cruise_v2 = triangle_v2;
            delayed.push(i);
        }
        plan[i].start_v2 = start_v2;
        plan[i].end_v2 = next_start_v2;
        plan[i].junction_bound = start_v2 >= m.max_start_v2 && accelerates;
        plan[i].peak_set = peak_set;
        next_start_v2 = start_v2;
        next_mcr_v2 = mcr_v2;
    }
    plan
}

fn timed_move(
    move_data: ProcessMove,
    limits: &Limits,
    junctions: &Junctions,
    clock: &mut f64,
) -> TimedMove {
    let cruise_v2 = junctions.cruise_v2.max(0.0);
    let cruise = cruise_v2.sqrt().max(1e-3);
    let entry = junctions.start_v2.min(cruise_v2).max(0.0).sqrt();
    let exit = junctions.end_v2.min(cruise_v2).max(0.0).sqrt();
    let profile = Profile::new(
        limits.description.length,
        entry,
        cruise,
        exit,
        limits.description.accel,
    );
    let began = *clock;
    *clock += profile.duration_s;
    TimedMove {
        move_data,
        started_s: began,
        duration_s: profile.duration_s,
        profile: Some(profile),
        direction: limits.description.direction,
    }
}

/// An interval whose duration is unknown. `known_time_before_s` is a prefix
/// lower bound; subsequent times are conditional on omitted intervals, not wall
/// clock predictions. Queue draining still occurs at the interval boundary.
#[derive(Clone, Debug, Serialize)]
pub struct TimingGap {
    pub line: usize,
    pub name: String,
    pub known_time_before_s: f64,
}

/// How many queued moves accumulate between settled-prefix emissions. A settled prefix is
/// exact (see `Junctions::junction_bound`), so this only bounds latency and work, not
/// accuracy.
const LOOKAHEAD_PLAN_EVERY: usize = 512;
/// Queue length at which the buffer is drained as if a stop followed. Only a continuous
/// deceleration of this many moves (no junction ever binding) reaches it; the drain then
/// over-estimates by one phantom stop, counted in `TimedStepper::window_overflows`.
const LOOKAHEAD_HARD_CAP: usize = 1 << 16;

/// Junction-speed planner shared by both input routes; see `Lookahead` for the two models.
pub struct TimedStepper {
    machine: MotionMachine,
    lookahead: Lookahead,
    clock: f64,
    /// Two-pass: moves whose junction speeds are still open, with their forward limits.
    queue: Vec<(ProcessMove, Limits)>,
    plan_every: usize,
    plan_at: usize,
    window_overflows: usize,
    /// One-pass legacy: the single pending move and its entry speed.
    pending: Option<(ProcessMove, MoveDescription, f64)>,
    timing_gaps: Vec<TimingGap>,
}

impl TimedStepper {
    /// Two-pass unless `Lookahead::ENV` selects the legacy stepper.
    pub fn new(machine: &MotionMachine) -> Self {
        Self::with_lookahead(machine, Lookahead::from_env())
    }

    pub fn with_lookahead(machine: &MotionMachine, lookahead: Lookahead) -> Self {
        Self {
            machine: machine.clone(),
            lookahead,
            clock: 0.0,
            queue: Vec::new(),
            plan_every: LOOKAHEAD_PLAN_EVERY,
            plan_at: LOOKAHEAD_PLAN_EVERY,
            window_overflows: 0,
            pending: None,
            timing_gaps: Vec::new(),
        }
    }

    /// Emit settled prefixes every `every` queued moves instead of every
    /// `LOOKAHEAD_PLAN_EVERY`; the result is independent of this value (tests prove it).
    pub fn with_plan_interval(mut self, every: usize) -> Self {
        self.plan_every = every.max(1);
        self.plan_at = self.plan_every;
        self
    }

    pub fn lookahead(&self) -> Lookahead {
        self.lookahead
    }

    pub fn timing_gaps(&self) -> &[TimingGap] {
        &self.timing_gaps
    }

    /// Times the two-pass buffer hit `LOOKAHEAD_HARD_CAP` and was drained with a phantom stop.
    pub fn window_overflows(&self) -> usize {
        self.window_overflows
    }

    pub fn push(&mut self, mut item: ProcessMove) -> Vec<TimedMove> {
        let mut out = Vec::new();
        if item.kind == Kind::Macro {
            let seconds = item
                .macro_name
                .as_ref()
                .filter(|name| !name.starts_with("event:") && !name.starts_with("unresolved-wait:"))
                .and_then(|name| self.machine.macro_seconds.get(name))
                .copied()
                .filter(|s| s.is_finite() && *s >= 0.);
            if let Some(seconds) = seconds {
                item.kind = Kind::Dwell;
                item.seconds = seconds;
            } else {
                self.drain(&mut out);
                self.timing_gaps.push(TimingGap {
                    line: item.line,
                    name: item
                        .macro_name
                        .clone()
                        .unwrap_or_else(|| "unknown macro".into()),
                    known_time_before_s: self.clock,
                });
                // A structural boundary, not a zero-second thermal wait. The
                // gap is retained separately and invalidates full-time scope.
                item.kind = Kind::Barrier;
            }
        }
        if matches!(item.kind, Kind::Dwell | Kind::Extruder | Kind::Barrier) {
            self.drain(&mut out);
            let duration = if item.kind == Kind::Barrier {
                0.0
            } else if item.kind == Kind::Dwell {
                item.seconds
            } else {
                item.e_cmd_mm.abs() / item.feed_mm_s.unwrap_or(30.0)
            };
            out.push(TimedMove {
                move_data: item,
                started_s: self.clock,
                duration_s: duration,
                profile: None,
                direction: [0.0; 3],
            });
            self.clock += duration;
            return out;
        }
        let (Some(a), Some(b)) = (item.start, item.end) else {
            return out;
        };
        let length = distance(a, b);
        if length <= 0.0 {
            return out;
        }
        let direction = std::array::from_fn(|axis| (b[axis] - a[axis]) / length);
        let description = MoveDescription {
            direction,
            speed: item
                .feed_mm_s
                .unwrap_or(50.0)
                .min(self.machine.max_velocity_mm_s.unwrap_or(f64::INFINITY)),
            accel: item
                .accel_mm_s2
                .unwrap_or(self.machine.default_accel_mm_s2)
                .min(self.machine.max_accel_mm_s2.unwrap_or(f64::INFINITY)),
            length,
        };
        match self.lookahead {
            Lookahead::TwoPass => self.enqueue(item, description, &mut out),
            Lookahead::OnePassLegacy => {
                let mut entry = 0.0;
                if let Some(before) = self.pending.take() {
                    let exit = junction_v2(
                        before.1,
                        description,
                        self.machine.square_corner_velocity_mm_s,
                    )
                    .max(0.0)
                    .sqrt();
                    let (timed, last) = flush_one_pass(
                        before,
                        exit,
                        &mut self.clock,
                        self.machine.minimum_cruise_ratio,
                    );
                    out.push(timed);
                    entry = last;
                }
                self.pending = Some((item, description, entry));
            }
        }
        out
    }

    fn enqueue(
        &mut self,
        item: ProcessMove,
        description: MoveDescription,
        out: &mut Vec<TimedMove>,
    ) {
        let previous = self.queue.last().map(|(_, limits)| limits);
        let limits = forward_limits(previous, description, &self.machine);
        self.queue.push((item, limits));
        if self.queue.len() >= LOOKAHEAD_HARD_CAP {
            self.window_overflows += 1;
            self.drain(out);
        } else if self.queue.len() >= self.plan_at {
            self.emit_settled(out);
        }
    }

    /// Plan the queue as if a stop followed it and emit the longest prefix whose timing no
    /// later move can change: up to the last move whose start is held by its own junction
    /// cap on both tracks and whose predecessor fixed a fresh peak cruise. The retained tail
    /// keeps its forward limits, so re-planning it with more moves reproduces exactly the
    /// values a single plan over the whole stream would give.
    fn emit_settled(&mut self, out: &mut Vec<TimedMove>) {
        let limits: Vec<Limits> = self.queue.iter().map(|(_, limits)| *limits).collect();
        let plan = reverse_plan(&limits);
        let settled = (1..plan.len())
            .rev()
            .find(|&s| plan[s].junction_bound && plan[s - 1].peak_set);
        if let Some(count) = settled {
            self.emit(&plan[..count], out);
        }
        self.plan_at = self.queue.len() + self.plan_every;
    }

    fn emit(&mut self, plan: &[Junctions], out: &mut Vec<TimedMove>) {
        for ((item, limits), junctions) in self.queue.drain(..plan.len()).zip(plan) {
            out.push(timed_move(item, &limits, junctions, &mut self.clock));
        }
    }

    /// A genuine full stop: plan and emit everything that is queued.
    fn drain(&mut self, out: &mut Vec<TimedMove>) {
        match self.lookahead {
            Lookahead::TwoPass => {
                if self.queue.is_empty() {
                    return;
                }
                let limits: Vec<Limits> = self.queue.iter().map(|(_, limits)| *limits).collect();
                let plan = reverse_plan(&limits);
                self.emit(&plan, out);
                self.plan_at = self.plan_every;
            }
            Lookahead::OnePassLegacy => {
                if let Some(before) = self.pending.take() {
                    let (timed, _) = flush_one_pass(
                        before,
                        0.0,
                        &mut self.clock,
                        self.machine.minimum_cruise_ratio,
                    );
                    out.push(timed);
                }
            }
        }
    }

    /// End of the stream: a full stop. Returns every move still queued, in order.
    pub fn finish(&mut self) -> Vec<TimedMove> {
        let mut out = Vec::new();
        self.drain(&mut out);
        out
    }

    pub fn clock(&self) -> f64 {
        self.clock
    }
}

pub fn timed(
    moves: impl IntoIterator<Item = ProcessMove>,
    machine: &MotionMachine,
) -> Vec<TimedMove> {
    timed_with(moves, machine, Lookahead::from_env())
}

pub fn timed_with(
    moves: impl IntoIterator<Item = ProcessMove>,
    machine: &MotionMachine,
    lookahead: Lookahead,
) -> Vec<TimedMove> {
    let mut stepper = TimedStepper::with_lookahead(machine, lookahead);
    let mut out = Vec::new();
    for item in moves {
        out.extend(stepper.push(item));
    }
    out.extend(stepper.finish());
    out
}
