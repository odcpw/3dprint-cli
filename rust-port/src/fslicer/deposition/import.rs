use super::*;
use crate::sim_engine::process::Parser;
use regex::Regex;
use std::{collections::BTreeMap, fs::File, io::Read, path::Path, sync::LazyLock};

static COMMAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([GMT]\d+(?:\.\d+)?)(?:\s|[A-Z]|$)").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([A-Z])\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+))").unwrap());
static NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"NAME=(?:"([^"]+)"|'([^']+)'|(\S+))"#).unwrap());

pub fn import_gcode(
    path: &Path,
    options: &ImportOptions,
) -> Result<ObservedCommandPlan, DepositionFailure> {
    super::limits(&options.limits)?;
    let file = File::open(path).map_err(|e| fail("missing_input", e.to_string()))?;
    if file
        .metadata()
        .map_err(|e| fail("read_failed", e.to_string()))?
        .len()
        > options.limits.max_input_bytes
    {
        return Err(fail(
            "budget_exceeded",
            "G-code exceeds its input byte budget.",
        ));
    }
    import_reader(file, options)
}

pub fn import_reader<R: Read>(
    reader: R,
    options: &ImportOptions,
) -> Result<ObservedCommandPlan, DepositionFailure> {
    super::limits(&options.limits)?;
    let bytes = bounded_read(reader, options.limits.max_input_bytes)?;
    let text =
        String::from_utf8(bytes).map_err(|_| fail("invalid_gcode", "G-code must be UTF-8."))?;
    ObservedCommandPlan::from_text(text, options.clone())
}

pub(super) fn check_options(options: &ImportOptions) -> Result<(), DepositionFailure> {
    super::limits(&options.limits)?;
    for (name, hash) in &options.profile_sha256 {
        if name.is_empty() || !is_hash(hash) {
            return Err(fail(
                "invalid_identity",
                "Profile identities need names and SHA-256 hashes.",
            ));
        }
    }
    for diameter in options.filament_diameter_mm.values() {
        if !positive(*diameter) || *diameter > 10.0 {
            return Err(fail(
                "invalid_diameter",
                "Filament diameters must be finite and in (0,10] mm.",
            ));
        }
    }
    let mut ids = BTreeMap::new();
    for (name, object) in &options.object_bindings {
        if name.is_empty()
            || object.id.is_empty()
            || object.instance_id.is_empty()
            || !is_hash(&object.geometry_sha256)
        {
            return Err(fail(
                "invalid_identity",
                "Object bindings need exact donor names, instance IDs and geometry hashes.",
            ));
        }
        if ids
            .insert(&object.id, object)
            .is_some_and(|old| old != object)
        {
            return Err(fail(
                "invalid_identity",
                "One object ID has conflicting declared identities.",
            ));
        }
    }
    Ok(())
}

fn numeric(tail: &str) -> Option<BTreeMap<String, f64>> {
    let mut result = BTreeMap::new();
    let mut end = 0;
    for cap in NUMBER.captures_iter(tail) {
        let whole = cap.get(0)?;
        if !tail[end..whole.start()].trim().is_empty() {
            return None;
        }
        let n = cap[2].parse::<f64>().ok().filter(|v| v.is_finite())?;
        if result.insert(cap[1].into(), n).is_some() {
            return None;
        }
        end = whole.end();
    }
    tail[end..].trim().is_empty().then_some(result)
}

fn object_name(tail: &str) -> Option<String> {
    let caps = NAME.captures(tail)?;
    Some(
        caps.get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3))?
            .as_str()
            .to_owned(),
    )
}

fn role(raw: &str) -> ExtrusionRole {
    match raw {
        "Bridge" | "Bridge infill" => ExtrusionRole::Bridge,
        "Support" | "Support material" | "Support transition" => ExtrusionRole::Support,
        "Support interface" | "Support material interface" => ExtrusionRole::SupportInterface,
        "Prime tower" | "Wipe tower" | "Skirt" | "Brim" | "Skirt/Brim" | "Custom" => {
            ExtrusionRole::Auxiliary
        }
        "Outer wall"
        | "Inner wall"
        | "Sparse infill"
        | "Internal solid infill"
        | "Top surface"
        | "Bottom surface"
        | "Overhang wall"
        | "Gap infill"
        | "Floating vertical shell"
        | "External perimeter"
        | "Perimeter"
        | "Internal infill"
        | "Solid infill"
        | "Top solid infill"
        | "Overhang perimeter"
        | "Gap fill" => ExtrusionRole::Model,
        _ => ExtrusionRole::Unknown,
    }
}

struct Ledger {
    tool: Option<u32>,
    last_e: Option<f64>,
    absolute_xyz: bool,
    relative_e: bool,
    factor: f64,
    held: BTreeMap<Option<u32>, f64>,
    firmware_retracted: bool,
    xyz: [Option<f64>; 3],
    offsets: [f64; 3],
}
impl Default for Ledger {
    fn default() -> Self {
        Self {
            tool: None,
            last_e: None,
            absolute_xyz: true,
            relative_e: false,
            factor: 1.0,
            held: BTreeMap::new(),
            firmware_retracted: false,
            xyz: [None; 3],
            offsets: [0.0; 3],
        }
    }
}
impl Ledger {
    fn extrusion(
        &mut self,
        args: &BTreeMap<String, f64>,
    ) -> (Option<f64>, Option<f64>, Option<f64>) {
        let Some(&e) = args.get("E") else {
            return (Some(0.0), Some(0.0), Some(0.0));
        };
        let relative = self.relative_e || !self.absolute_xyz;
        let delta = if relative {
            Some(e)
        } else {
            self.last_e.map(|prior| e - prior)
        };
        self.last_e = if relative {
            self.last_e.map(|prior| prior + e)
        } else {
            Some(e)
        };
        let Some(delta) = delta.map(|d| d * self.factor) else {
            return (None, None, None);
        };
        let held = self.held.entry(self.tool).or_default();
        if delta < 0.0 {
            *held -= delta;
        }
        let recovered = delta.max(0.0).min(*held);
        *held -= recovered;
        (
            Some(delta),
            Some(recovered),
            Some((delta - recovered).max(0.0)),
        )
    }
}

fn dimension(
    note: &str,
    line: usize,
    profile: &mut LocalProfile,
) -> Result<bool, DepositionFailure> {
    for (key, kind) in [
        ("LINE_WIDTH", DimensionKind::DonorWidth),
        ("WIDTH", DimensionKind::DonorWidth),
        ("LAYER_HEIGHT", DimensionKind::StratumHeight),
        ("HEIGHT", DimensionKind::ExtrusionHeight),
    ] {
        if let Some(value) = note.strip_prefix(&format!("{key}:")) {
            let value = value
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| positive(*v))
                .ok_or_else(|| fail("invalid_profile", format!("Invalid {key} at line {line}.")))?;
            let annotation = DimensionAnnotation {
                value_mm: value,
                kind: kind.clone(),
                source_line: line,
                source_key: key.into(),
            };
            match kind {
                DimensionKind::DonorWidth => profile.width = Some(annotation),
                DimensionKind::ExtrusionHeight => profile.extrusion_height = Some(annotation),
                DimensionKind::StratumHeight => profile.stratum_height = Some(annotation),
                _ => {
                    return Err(fail(
                        "invalid_profile",
                        "Native profile kind in donor metadata.",
                    ));
                }
            }
            return Ok(true);
        }
    }
    Ok(false)
}

fn opaque(event: &mut Event, command: &str, tail: &str, reason: &str) {
    event.kind = EventKind::Opaque {
        command: command.into(),
        raw_arguments: tail.into(),
        reason: reason.into(),
    };
    event.timing = Timing::Barrier {
        reason: reason.into(),
        duration_s: None,
    };
    event.execution_uncertain = true;
}

/// One event per nonempty command and per semantic annotation. Pure header comments
/// remain in source_text but are not physical events. The motion parser supplies
/// nominal paths; this adapter preserves the otherwise discarded ordered state.
pub(super) fn parse(text: &str, options: &ImportOptions) -> Result<Vec<Event>, DepositionFailure> {
    check_options(options)?;
    if text.len() as u64 > options.limits.max_input_bytes {
        return Err(fail(
            "budget_exceeded",
            "G-code exceeds its input byte budget.",
        ));
    }
    let source_hash = evidence::digest_bytes(text.as_bytes());
    let mut parser = Parser::new(
        options.arc_step_mm,
        options.arc_chord_error_mm,
        options.limits.max_lines,
    )
    .map_err(|e| fail("invalid_budget", e))?;
    let mut ledger = Ledger::default();
    let mut profile = LocalProfile::default();
    let mut donor_role = None;
    let mut donor_object = None;
    let mut execution_uncertain = false;
    let mut events = Vec::new();
    let mut total_spans = 0;
    let mut plane = "G17".to_owned();
    for (offset, line) in text.lines().enumerate() {
        let line_number = offset + 1;
        if line_number > options.limits.max_lines || line.len() > options.limits.max_line_bytes {
            return Err(fail(
                "budget_exceeded",
                format!("G-code line/length budget exceeded at line {line_number}."),
            ));
        }
        let (raw, note) = line.split_once(';').unwrap_or((line, ""));
        let note = note.trim();
        let mut semantic = dimension(note, line_number, &mut profile)?;
        if let Some(value) = note
            .strip_prefix("FEATURE:")
            .or_else(|| note.strip_prefix("TYPE:"))
        {
            donor_role = Some(value.trim().to_owned());
            semantic = true;
        }
        if note == "LAYER_CHANGE"
            || note == "CHANGE_LAYER"
            || note.starts_with("LAYER:")
            || note.starts_with("Z:")
            || note.starts_with("Z_HEIGHT:")
            || note == "WIPE_START"
            || note == "WIPE_END"
        {
            semantic = true;
        }
        let mut code = raw.trim();
        // Line numbering/checksums remain in the immutable bytes. Their transport
        // integrity is not firmware acknowledgement; numeric semantics use the body.
        if let Some(numbered) = code.strip_prefix('N') {
            let count = numbered.bytes().take_while(|b| b.is_ascii_digit()).count();
            if count > 0 {
                code = numbered[count..].trim_start();
            }
        }
        code = code.split_once('*').map_or(code, |(body, _)| body).trim();
        let command = COMMAND.captures(code).and_then(|c| c.get(1)).map_or_else(
            || code.split_whitespace().next().unwrap_or("").to_owned(),
            |m| m.as_str().to_owned(),
        );
        let tail = code.get(command.len()..).unwrap_or("").trim();
        if command.is_empty() && !semantic {
            continue;
        }
        if events.len() >= options.limits.max_events {
            return Err(fail("budget_exceeded", "Event budget exceeded."));
        }
        let mut event = Event {
            id: format!("{}:{line_number}", &source_hash[..16]),
            source_line: Some(line_number),
            raw_command: (!code.is_empty()).then(|| raw.trim().to_owned()),
            kind: EventKind::Annotation {
                key: note.split(':').next().unwrap_or(note).into(),
                value: note.into(),
            },
            timing: Timing::OrderedState,
            tool: ledger.tool,
            object_id: None,
            donor_object: None,
            donor_role: donor_role.clone(),
            extrusion_role: donor_role
                .as_deref()
                .map(role)
                .unwrap_or(ExtrusionRole::Unknown),
            layer: parser.layer,
            stratum: None,
            material_id: None,
            profile: profile.clone(),
            feed_mm_s: None,
            volumes: Volumes::default(),
            spans: Vec::new(),
            geometry_status: GeometryStatus::NotApplicable,
            execution_uncertain,
            diagnostics: Vec::new(),
        };
        let args = numeric(tail);
        let mut feed_parser = true;
        let mut motion = false;
        let mut delta = None;
        let mut deposited = None;
        let mut arc_endpoints = None;
        if command.is_empty() {
            // Feed semantic comments so the existing parser retains role/layer state.
        } else if command == "EXCLUDE_OBJECT_DEFINE" {
            if object_name(tail).is_none() {
                return Err(fail(
                    "invalid_object",
                    format!("Missing object name at line {line_number}."),
                ));
            }
            event.kind = EventKind::State {
                command: command.clone(),
                parameters: BTreeMap::new(),
                raw_arguments: tail.into(),
            };
        } else if command == "EXCLUDE_OBJECT_START" || command == "EXCLUDE_OBJECT_END" {
            let name = object_name(tail);
            if command.ends_with("START") {
                donor_object = Some(name.ok_or_else(|| {
                    fail(
                        "invalid_object",
                        format!("Missing object name at line {line_number}."),
                    )
                })?);
            } else {
                if name.is_some() && donor_object.is_some() && name != donor_object {
                    return Err(fail(
                        "invalid_object",
                        format!("Object end differs from active object at line {line_number}."),
                    ));
                }
                donor_object = None;
            }
            event.kind = EventKind::State {
                command: command.clone(),
                parameters: BTreeMap::new(),
                raw_arguments: tail.into(),
            };
        } else if let Some(tool) = command
            .strip_prefix('T')
            .and_then(|v| v.parse::<u32>().ok())
        {
            if !tail.is_empty() {
                return Err(fail(
                    "invalid_command",
                    format!("Tool selection has unexpected arguments at line {line_number}."),
                ));
            }
            event.kind = EventKind::ToolChange {
                from: ledger.tool,
                to: tool,
            };
            event.timing = Timing::Barrier {
                reason: "tool transition duration not established".into(),
                duration_s: None,
            };
            ledger.tool = Some(tool);
            ledger.last_e = None;
        } else if matches!(command.as_str(), "G0" | "G1" | "G2" | "G3") {
            if matches!(command.as_str(), "G2" | "G3") && !ledger.absolute_xyz {
                return Err(fail(
                    "unsupported_arc",
                    format!(
                        "Relative-XYZ arcs are outside the supported Klipper nominal dialect at line {line_number}."
                    ),
                ));
            }
            let args = args.as_ref().ok_or_else(|| {
                fail(
                    "invalid_command",
                    format!("Malformed motion at line {line_number}."),
                )
            })?;
            if args
                .keys()
                .any(|key| !["X", "Y", "Z", "E", "F", "I", "J", "R", "P"].contains(&key.as_str()))
            {
                return Err(fail(
                    "unsupported_motion",
                    format!("Unsupported motion axis/parameter at line {line_number}."),
                ));
            }
            if args.contains_key("P")
                && (!matches!(command.as_str(), "G2" | "G3") || args["P"] != 1.0)
            {
                return Err(fail(
                    "unsupported_arc",
                    format!("Only single-turn P1 arcs are supported at line {line_number}."),
                ));
            }
            if matches!(command.as_str(), "G2" | "G3")
                && (plane != "G17"
                    || args.contains_key("R")
                    || (!args.contains_key("I") && !args.contains_key("J"))
                    || !positive(
                        args.get("I")
                            .copied()
                            .unwrap_or(0.0)
                            .hypot(args.get("J").copied().unwrap_or(0.0)),
                    ))
            {
                return Err(fail(
                    "unsupported_arc",
                    format!(
                        "Arc at line {line_number} requires a nonzero incremental I/J centre in the XY plane; R and other planes are unsupported."
                    ),
                ));
            }
            if args.get("F").is_some_and(|v| !positive(*v)) {
                return Err(fail(
                    "invalid_feed",
                    format!("Nonpositive feed at line {line_number}."),
                ));
            }
            motion = ["X", "Y", "Z", "I", "J", "R"]
                .iter()
                .any(|key| args.contains_key(*key));
            let before = known(ledger.xyz);
            for (axis, name) in ["X", "Y", "Z"].iter().enumerate() {
                if let Some(value) = args.get(*name) {
                    ledger.xyz[axis] = if ledger.absolute_xyz {
                        Some(value + ledger.offsets[axis])
                    } else {
                        ledger.xyz[axis].map(|v| v + value)
                    };
                }
            }
            arc_endpoints = before.zip(known(ledger.xyz));
            if matches!(command.as_str(), "G2" | "G3")
                && let Some((a, b)) = arc_endpoints
            {
                let center = [
                    a[0] + args.get("I").copied().unwrap_or(0.0),
                    a[1] + args.get("J").copied().unwrap_or(0.0),
                ];
                let r = (a[0] - center[0]).hypot(a[1] - center[1]);
                let r2 = (b[0] - center[0]).hypot(b[1] - center[1]);
                if !positive(r) || !finite(r2) || (r - r2).abs() > options.arc_chord_error_mm {
                    return Err(fail(
                        "unsupported_arc",
                        format!("Arc endpoint radii disagree at line {line_number}."),
                    ));
                }
            }
            if ledger.xyz.iter().flatten().any(|v| !v.is_finite()) {
                return Err(fail(
                    "numeric_overflow",
                    format!("Coordinate arithmetic overflow at line {line_number}."),
                ));
            }
            let (commanded, recovered, placed) = ledger.extrusion(args);
            if [commanded, recovered, placed]
                .into_iter()
                .flatten()
                .any(|v| !v.is_finite())
            {
                return Err(fail(
                    "numeric_overflow",
                    format!("Extrusion arithmetic overflow at line {line_number}."),
                ));
            }
            delta = commanded;
            deposited = placed;
            event.kind = if motion {
                EventKind::Motion
            } else if args.contains_key("E") {
                EventKind::Extruder {
                    filament_delta_mm: delta,
                    recovered_mm: recovered,
                }
            } else {
                EventKind::State {
                    command: command.clone(),
                    parameters: args.clone(),
                    raw_arguments: tail.into(),
                }
            };
            if motion || args.contains_key("E") {
                event.timing = Timing::Motion { duration_s: None };
            }
        } else if command == "M624" || command == "M625" {
            // Parser validates QIDI labels. Object identity still comes only from
            // explicit EXCLUDE_OBJECT names and the caller's exact bindings.
            event.kind = EventKind::State {
                command: command.clone(),
                parameters: BTreeMap::new(),
                raw_arguments: tail.into(),
            };
        } else if matches!(
            command.as_str(),
            "SET_PRESSURE_ADVANCE" | "SET_PRINT_STATS_INFO"
        ) {
            let mut parameters = BTreeMap::new();
            let mut names = std::collections::BTreeSet::new();
            for word in tail.split_whitespace() {
                let (key, value) = word.split_once('=').ok_or_else(|| {
                    fail(
                        "invalid_command",
                        format!("Malformed named control at line {line_number}."),
                    )
                })?;
                if !names.insert(key) {
                    return Err(fail(
                        "invalid_command",
                        format!("Repeated named control at line {line_number}."),
                    ));
                }
                if (command == "SET_PRESSURE_ADVANCE" && matches!(key, "ADVANCE" | "SMOOTH_TIME"))
                    || (command == "SET_PRINT_STATS_INFO"
                        && matches!(key, "CURRENT_LAYER" | "TOTAL_LAYER"))
                {
                    let number = value
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .ok_or_else(|| {
                            fail(
                                "invalid_command",
                                format!("Invalid {key} at line {line_number}."),
                            )
                        })?;
                    parameters.insert(key.to_owned(), number);
                } else if key != "EXTRUDER" || command != "SET_PRESSURE_ADVANCE" || value.is_empty()
                {
                    return Err(fail(
                        "unsupported_control",
                        format!("Unknown named control {key} at line {line_number}."),
                    ));
                }
            }
            event.kind = EventKind::State {
                command: command.clone(),
                parameters,
                raw_arguments: tail.into(),
            };
        } else if let Some(args) = &args {
            event.kind = EventKind::State {
                command: command.clone(),
                parameters: args.clone(),
                raw_arguments: tail.into(),
            };
            match command.as_str() {
                "G20" => {
                    return Err(fail(
                        "unit_mismatch",
                        format!("Inch units at line {line_number}; convert the source explicitly."),
                    ));
                }
                "G21" => {}
                "G90" => ledger.absolute_xyz = true,
                "G91" => ledger.absolute_xyz = false,
                "M82" => ledger.relative_e = false,
                "M83" => ledger.relative_e = true,
                "G17" | "G18" | "G19" => plane = command.clone(),
                "G92" => {
                    if args.is_empty() {
                        ledger.last_e = Some(0.0);
                    } else if let Some(e) = args.get("E") {
                        ledger.last_e = Some(*e);
                    }
                    for (axis, name) in ["X", "Y", "Z"].iter().enumerate() {
                        if let Some(value) = args
                            .get(*name)
                            .copied()
                            .or_else(|| args.is_empty().then_some(0.0))
                        {
                            if let Some(prior) = ledger.xyz[axis] {
                                ledger.offsets[axis] = prior - value;
                            }
                        }
                    }
                }
                "G28" => {
                    ledger.xyz = [None; 3];
                    ledger.offsets = [0.0; 3];
                    event.timing = Timing::Barrier {
                        reason: "homing duration and home location unknown".into(),
                        duration_s: None,
                    };
                }
                "G10" | "G11" => {
                    ledger.firmware_retracted = command == "G10";
                    event.kind = EventKind::Extruder {
                        filament_delta_mm: None,
                        recovered_mm: None,
                    };
                    event.timing = Timing::Barrier {
                        reason: "firmware retract configuration unknown".into(),
                        duration_s: None,
                    };
                    event.execution_uncertain = true;
                }
                "M221" => {
                    let factor = args.get("S").copied().unwrap_or(100.0) / 100.0;
                    if !positive(factor) {
                        return Err(fail(
                            "invalid_flow",
                            format!("Invalid extrusion factor at line {line_number}."),
                        ));
                    }
                    ledger.factor = factor;
                }
                "M104" | "M109" | "M140" | "M190" | "M141" | "M191" => {
                    let target = args
                        .get("S")
                        .or_else(|| args.get("R"))
                        .copied()
                        .ok_or_else(|| {
                            fail(
                                "invalid_temperature",
                                format!("Missing thermal target at line {line_number}."),
                            )
                        })?;
                    if target < 0.0 {
                        return Err(fail(
                            "invalid_temperature",
                            format!("Negative thermal target at line {line_number}."),
                        ));
                    }
                    let wait = matches!(command.as_str(), "M109" | "M190" | "M191");
                    let heater = match command.as_str() {
                        "M104" | "M109" => "nozzle",
                        "M140" | "M190" => "bed",
                        _ => "chamber",
                    };
                    let tool = if heater == "nozzle" {
                        match args.get("T") {
                            Some(v) => Some(u32_value(*v).ok_or_else(|| {
                                fail(
                                    "invalid_tool",
                                    format!("Invalid explicit heater tool at line {line_number}."),
                                )
                            })?),
                            None => ledger.tool,
                        }
                    } else {
                        None
                    };
                    event.kind = EventKind::Temperature {
                        heater: heater.into(),
                        tool,
                        target_c: target,
                        wait,
                        cooling: args.contains_key("R"),
                    };
                    if wait {
                        event.timing = Timing::Barrier {
                            reason:
                                "thermal target wait; duration depends on unobserved temperature"
                                    .into(),
                            duration_s: None,
                        };
                    }
                }
                "M106" | "M107" => {
                    let channel =
                        u32_value(args.get("P").copied().unwrap_or(0.0)).ok_or_else(|| {
                            fail(
                                "invalid_fan",
                                format!("Invalid fan channel at line {line_number}."),
                            )
                        })?;
                    let speed = if command == "M107" {
                        0.0
                    } else {
                        args.get("S").copied().unwrap_or(255.0)
                    };
                    if !(0.0..=255.0).contains(&speed) {
                        return Err(fail(
                            "invalid_fan",
                            format!("Fan value outside [0,255] at line {line_number}."),
                        ));
                    }
                    event.kind = EventKind::Fan {
                        channel,
                        fraction: speed / 255.0,
                    };
                }
                "G4" => {
                    if args.keys().any(|k| k != "P" && k != "S")
                        || args.len() > 1
                        || args.values().any(|v| *v < 0.0)
                    {
                        return Err(fail(
                            "invalid_dwell",
                            format!(
                                "Use exactly one nonnegative P or S dwell at line {line_number}."
                            ),
                        ));
                    }
                    let seconds = args
                        .get("S")
                        .copied()
                        .unwrap_or_else(|| args.get("P").copied().unwrap_or(0.0) / 1000.0);
                    event.kind = EventKind::Wait {
                        condition: "dwell".into(),
                    };
                    event.timing = Timing::Dwell { seconds };
                }
                "M400" => {
                    event.kind = EventKind::Wait {
                        condition: "planner_queue_empty".into(),
                    };
                    event.timing = Timing::Barrier {
                        reason: "drain preceding queued motion; duration is not zero".into(),
                        duration_s: None,
                    };
                }
                "M0" | "M1" | "M25" => {
                    event.kind = EventKind::Wait {
                        condition: "operator_resume".into(),
                    };
                    event.timing = Timing::Barrier {
                        reason: "operator pause; duration unknown".into(),
                        duration_s: None,
                    };
                    feed_parser = false;
                }
                "M73" | "M204" | "M205" | "M220" | "M900" => {}
                _ => opaque(
                    &mut event,
                    &command,
                    tail,
                    "unsupported command or opaque firmware macro",
                ),
            }
        } else {
            opaque(
                &mut event,
                &command,
                tail,
                "unsupported command or opaque firmware macro",
            );
        }
        if matches!(event.kind, EventKind::Opaque { .. }) {
            ledger.xyz = [None; 3];
        }
        let previous_issues = parser.issue_count;
        let moves = if feed_parser {
            parser
                .consume(line_number, line)
                .map_err(|e| fail("invalid_command", format!("Line {line_number}: {e}")))?
        } else {
            Vec::new()
        };
        if parser.issue_count > previous_issues {
            event.diagnostics.extend(
                parser
                    .issues
                    .iter()
                    .filter(|v| v["line"].as_u64() == Some(line_number as u64))
                    .filter_map(|v| v["reason"].as_str().map(String::from)),
            );
            if event.diagnostics.is_empty() {
                event
                    .diagnostics
                    .push("Nominal parser reported unsupported semantics on this line.".into());
            }
        }
        event.layer = parser.layer;
        event.tool = ledger.tool;
        event.donor_object = donor_object.clone();
        event.object_id = donor_object
            .as_ref()
            .and_then(|name| options.object_bindings.get(name))
            .map(|o| o.id.clone());
        let area = ledger
            .tool
            .and_then(|t| options.filament_diameter_mm.get(&t))
            .map(|d| std::f64::consts::PI * d * d / 4.0);
        if delta.is_some() {
            event.volumes.commanded_mm3 = delta.zip(area).map(|(d, a)| d * a);
            event.volumes.deposited_command_mm3 = deposited.zip(area).and_then(|(d, a)| {
                if motion || d == 0.0 {
                    Some(d * a)
                } else {
                    None
                }
            });
            if !motion && deposited.is_some_and(|d| d > 0.0) {
                event.geometry_status = GeometryStatus::Unresolved;
                event.diagnostics.push("Positive stationary E excess remains unplaced: command/recovery retained, deposition volume/shape unknown; it is not a known zero deposit.".into());
            }
            if delta != Some(0.0) && area.is_none() {
                event.diagnostics.push(
                    "Commanded volume unknown: bind the explicit tool's filament diameter.".into(),
                );
            }
        } else if matches!(event.kind, EventKind::Motion | EventKind::Extruder { .. }) {
            event.diagnostics.push("Extrusion delta unknown: establish the absolute E baseline after selecting the tool.".into());
        }
        for item in moves {
            event.feed_mm_s = item.feed_mm_s.or(event.feed_mm_s);
            if let (Some(a), Some(b)) = (item.start, item.end) {
                if a == b && !matches!(command.as_str(), "G2" | "G3") {
                    continue;
                }
                let mut span = MotionSpan {
                    start: PointMm(a),
                    end: PointMm(b),
                    volumes: Volumes::default(),
                    memberships: Vec::new(),
                };
                // Unknown absolute E is not the legacy parser's default zero.
                span.volumes.commanded_mm3 = delta.and(area).map(|a| item.e_cmd_mm * a);
                span.volumes.deposited_command_mm3 =
                    deposited.and(area).map(|a| item.extrusion_mm * a);
                // Parser already subdivides both deposition and travel arcs.
                // Reapplying the original I/J to each subspan invents new centres.
                event.spans.push(span);
            }
        }
        if matches!(command.as_str(), "G2" | "G3")
            && deposited == Some(0.0)
            && event.spans.is_empty()
            && let Some((a, b)) = arc_endpoints
        {
            let points = travel_arc(
                a,
                b,
                args.as_ref().unwrap(),
                command == "G2",
                &plane,
                options,
            )?;
            let lengths: Vec<_> = points
                .windows(2)
                .map(|p| geometry::distance(PointMm(p[0]), PointMm(p[1])))
                .collect();
            let total: f64 = lengths.iter().sum();
            for (p, length) in points.windows(2).zip(lengths) {
                event.spans.push(MotionSpan {
                    start: PointMm(p[0]),
                    end: PointMm(p[1]),
                    memberships: Vec::new(),
                    volumes: Volumes {
                        commanded_mm3: delta.zip(area).map(|(d, a)| d * a * length / total),
                        deposited_command_mm3: Some(0.0),
                        ..Volumes::default()
                    },
                });
            }
        }
        if matches!(command.as_str(), "G2" | "G3") && event.spans.is_empty() {
            event.diagnostics.push("Arc syntax is supported, but its starting frame/tool is unknown; raw command retained without invented curve coordinates.".into());
            event.execution_uncertain = true;
        }
        if motion && event.spans.is_empty() {
            event.diagnostics.push(
                "Motion geometry unresolved (unknown starting axes/tool or zero displacement)."
                    .into(),
            );
        }
        if motion {
            event.geometry_status = if event.spans.is_empty() {
                GeometryStatus::Unresolved
            } else {
                GeometryStatus::Known
            };
        }
        if ledger.firmware_retracted && deposited.is_some_and(|d| d > 0.0) {
            event.diagnostics.push("Firmware retract state unresolved; nominal E accounting cannot establish delivered volume.".into());
            event.execution_uncertain = true;
        }
        if [
            event.volumes.commanded_mm3,
            event.volumes.deposited_command_mm3,
        ]
        .into_iter()
        .flatten()
        .any(|v| !v.is_finite())
            || event.spans.iter().any(|s| {
                !geometry::valid_point(s.start)
                    || !geometry::valid_point(s.end)
                    || !geometry::distance(s.start, s.end).is_finite()
                    || [s.volumes.commanded_mm3, s.volumes.deposited_command_mm3]
                        .into_iter()
                        .flatten()
                        .any(|v| !v.is_finite())
            })
        {
            return Err(fail(
                "numeric_overflow",
                format!("Geometry/volume arithmetic overflow at line {line_number}."),
            ));
        }
        execution_uncertain |= event.execution_uncertain;
        total_spans += event.spans.len();
        if total_spans > options.limits.max_spans {
            return Err(fail("budget_exceeded", "Motion span budget exceeded."));
        }
        events.push(event);
    }
    if events.is_empty() {
        return Err(fail(
            "invalid_gcode",
            "Input contains no commands or semantic annotations.",
        ));
    }
    Ok(events)
}

fn u32_value(v: f64) -> Option<u32> {
    (v >= 0.0 && v <= u32::MAX as f64 && v.fract() == 0.0).then_some(v as u32)
}
fn known(p: [Option<f64>; 3]) -> Option<[f64; 3]> {
    Some([p[0]?, p[1]?, p[2]?])
}

/// The existing process parser correctly segments deposited XY I/J arcs. Its
/// travel branch only returns the endpoints; use the same declared error/step
/// contract here for travel, without representing the chord as the commanded arc.
fn travel_arc(
    a: [f64; 3],
    b: [f64; 3],
    args: &BTreeMap<String, f64>,
    clockwise: bool,
    plane: &str,
    options: &ImportOptions,
) -> Result<Vec<[f64; 3]>, DepositionFailure> {
    if plane != "G17"
        || args.contains_key("R")
        || (!args.contains_key("I") && !args.contains_key("J"))
    {
        return Err(fail(
            "unsupported_arc",
            "Only incremental-centre I/J arcs in XY are supported.",
        ));
    }
    let numeric_args = args
        .iter()
        .map(|(key, value)| {
            // numeric() admits only single ASCII parameter letters.
            (key.as_bytes()[0] as char, *value)
        })
        .collect();
    crate::sim_engine::process::arc_points(
        a,
        b,
        &numeric_args,
        clockwise,
        options.arc_step_mm,
        options.arc_chord_error_mm,
    )
    .map_err(|reason| {
        fail(
            if reason == "Arc subdivision budget exceeded" {
                "budget_exceeded"
            } else {
                "invalid_arc"
            },
            reason,
        )
    })
}
