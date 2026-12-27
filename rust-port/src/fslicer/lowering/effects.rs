//! Narrow semantic lowering of captured macro bodies. Binary extensions and
//! runtime branches are barriers; they cannot inherit generic Klipper semantics.
use super::fail;
use super::*;
use crate::deposition::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceCommand {
    pub section: String,
    pub line: usize,
    pub template: String,
    pub command: String,
    pub conditions: Vec<String>,
    pub effect_start: usize,
    pub effect_end: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedMachineAction {
    pub command: String,
    pub snapshot_sha256: String,
    pub source_sections: BTreeMap<String, String>,
    pub effects: Vec<Event>,
    pub source_commands: Vec<SourceCommand>,
    pub runtime_assumptions: Vec<RuntimeAssumption>,
    pub unresolved: Vec<String>,
}
fn event(command: &str, l: &Limits) -> Result<Event, LoweringFailure> {
    let observation = import_reader(
        format!("{command}\n").as_bytes(),
        &ImportOptions {
            limits: l.clone(),
            ..ImportOptions::default()
        },
    )?;
    observation
        .events
        .into_iter()
        .next()
        .map(|mut e| {
            // This parser input is a synthetic primitive, not a G-code file.
            // Captured macro locations belong to SourceCommand's section/line.
            e.source_line = None;
            e
        })
        .ok_or_else(|| fail("invalid_command", "Empty macro effect."))
}
fn parameters(raw: &str) -> Result<(&str, BTreeMap<String, f64>), LoweringFailure> {
    let mut words = raw.split_whitespace();
    let cmd = words
        .next()
        .ok_or_else(|| fail("invalid_command", "Empty macro invocation."))?;
    let mut p = BTreeMap::new();
    for word in words {
        let (k, v) = word
            .split_once('=')
            .or_else(|| word.split_at_checked(1))
            .filter(|(k, v)| !k.is_empty() && !v.is_empty())
            .ok_or_else(|| {
                fail(
                    "invalid_command",
                    format!("Malformed macro argument {word}"),
                )
            })?;
        let v = v.parse::<f64>().map_err(|_| {
            fail(
                "invalid_command",
                format!("Invalid numerical macro argument {word}"),
            )
        })?;
        if !v.is_finite() || p.insert(k.to_string(), v).is_some() {
            return Err(fail(
                "invalid_command",
                "Duplicate or nonfinite macro argument.",
            ));
        }
    }
    Ok((cmd, p))
}

type CapturedCommand = (usize, String, String, Vec<String>);
/// Specialize only the literal grammar in the bound PRINT_START body. Runtime
/// `if` guards are carried with their effects, never asserted true from a past
/// snapshot. The only loop is the captured finite runout initialization loop.
fn captured_start_program(
    body: &str,
    substitutions: &[(&str, String)],
) -> Result<Vec<CapturedCommand>, LoweringFailure> {
    let lines: Vec<_> = body.lines().collect();
    let mut out = Vec::new();
    let mut guards = Vec::<String>::new();
    let mut i = 0;
    let render = |text: &str, index: Option<usize>| {
        let mut value = text.to_string();
        for (key, replacement) in substitutions {
            value = value.replace(key, replacement);
        }
        if let Some(index) = index {
            value = value.replace("{i}", &index.to_string());
        }
        value
    };
    while i < lines.len() {
        let line = lines[i].trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("{% set ") {
            i += 1;
            continue;
        }
        if let Some(condition) = line
            .strip_prefix("{% if ")
            .and_then(|s| s.strip_suffix(" %}"))
        {
            guards.push(condition.to_string());
            i += 1;
            continue;
        }
        if line == "{% endif %}" {
            guards
                .pop()
                .ok_or_else(|| fail("macro_source_mismatch", "Unmatched captured conditional."))?;
            i += 1;
            continue;
        }
        if line == "{% for i in range(16) %}" {
            let end = (i + 1..lines.len())
                .find(|&n| lines[n].trim() == "{% endfor %}")
                .ok_or_else(|| {
                    fail(
                        "macro_source_mismatch",
                        "Unterminated captured runout loop.",
                    )
                })?;
            for index in 0..16 {
                for n in i + 1..end {
                    let template = lines[n].trim();
                    if template.starts_with("{%") {
                        return Err(fail(
                            "unsupported_macro_template",
                            "Nested template in bounded runout loop.",
                        ));
                    }
                    if !template.is_empty() {
                        out.push((
                            n + 1,
                            template.into(),
                            render(template, Some(index)),
                            guards.clone(),
                        ));
                    }
                }
            }
            i = end + 1;
            continue;
        }
        if line.starts_with("{%") {
            return Err(fail(
                "unsupported_macro_template",
                format!("Unaccounted PRINT_START directive at line {}", i + 1),
            ));
        }
        out.push((i + 1, line.into(), render(line, None), guards.clone()));
        i += 1;
    }
    if !guards.is_empty() || out.len() > 512 {
        return Err(fail(
            "macro_source_mismatch",
            "Captured conditional or action count invalid.",
        ));
    }
    if out
        .iter()
        .any(|(_, _, c, _)| c.contains('{') || c.contains('}'))
    {
        return Err(fail(
            "unsupported_macro_template",
            "Captured command still has an unresolved expression.",
        ));
    }
    Ok(out)
}
fn barrier(raw: &str, reason: &str, l: &Limits) -> Result<Event, LoweringFailure> {
    let mut e = event("M400", l)?;
    let (command, args) = raw.split_once(' ').unwrap_or((raw, ""));
    e.raw_command = Some(raw.into());
    e.kind = EventKind::Opaque {
        command: command.into(),
        raw_arguments: args.into(),
        reason: reason.into(),
    };
    e.timing = Timing::Barrier {
        reason: reason.into(),
        duration_s: None,
    };
    e.execution_uncertain = true;
    e.geometry_status = GeometryStatus::Unresolved;
    e.diagnostics = vec![reason.into()];
    Ok(e)
}
pub fn resolve_machine_command(
    machine: &MachineProfile,
    raw: &str,
    l: &Limits,
) -> Result<ResolvedMachineAction, LoweringFailure> {
    machine.validate(l)?;
    let mut result = ResolvedMachineAction {
        command: raw.into(),
        snapshot_sha256: machine.snapshot_sha256.clone(),
        source_sections: BTreeMap::new(),
        effects: Vec::new(),
        source_commands: Vec::new(),
        runtime_assumptions: Vec::new(),
        unresolved: Vec::new(),
    };
    expand(machine, raw, l, 0, &mut result)?;
    for (i, e) in result.effects.iter_mut().enumerate() {
        e.id = format!("macro-effect-{i:06}");
    }
    Ok(result)
}
fn expand(
    m: &MachineProfile,
    raw: &str,
    l: &Limits,
    depth: usize,
    r: &mut ResolvedMachineAction,
) -> Result<(), LoweringFailure> {
    if depth > 16 || r.effects.len() >= l.max_events {
        return Err(fail(
            "budget_exceeded",
            "Machine macro expansion budget exceeded.",
        ));
    }
    let cmd = raw.split_whitespace().next().unwrap_or("");
    if matches!(
        cmd,
        "PRINT_START"
            | "PRINT_END"
            | "T0"
            | "UNLOAD_FILAMENT"
            | "G29"
            | "BEEP"
            | "set_zoffset"
            | "save_zoffset"
    ) && r.runtime_assumptions.is_empty()
    {
        r.runtime_assumptions = runtime::assumptions(m);
        r.unresolved.push("Captured runtime inputs are explicit offline assumptions and must be re-verified live before dispatch; they do not resolve unknown firmware effects.".into());
    }
    let key = format!("gcode_macro {cmd}");
    if let Some(body) = m.capture["config"][&key]["gcode"].as_str() {
        r.source_sections
            .insert(key, evidence::digest_bytes(body.as_bytes()));
    }
    let mut children: Vec<String> = Vec::new();
    match cmd {
        "BEEP" => super::beep::append(m, raw, l, r)?,
        "set_zoffset" => super::offset::append(m, raw, l, r)?,
        "G31" => {
            // This captured G31 is a literal macro-variable assignment. It is
            // not a homing/probing command and has no implicit move or wait.
            if raw.split_whitespace().count() != 1 {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Captured G31 takes no arguments.",
                ));
            }
            let body = m.capture["config"]["gcode_macro G31"]["gcode"]
                .as_str()
                .unwrap();
            let commands: Vec<_> = body
                .lines()
                .enumerate()
                .filter(|(_, line)| !line.trim().is_empty())
                .collect();
            if commands.len() != 1
                || commands[0].1.trim() != "SET_GCODE_VARIABLE MACRO=G29 VARIABLE=k VALUE=1"
            {
                return Err(fail(
                    "macro_source_mismatch",
                    "Captured G31 assignment changed.",
                ));
            }
            let command = commands[0].1.trim();
            let begin = r.effects.len();
            let mut e = event("M400", l)?;
            e.raw_command = Some(command.into());
            e.kind = EventKind::State {
                command: "SET_GCODE_VARIABLE".into(),
                parameters: BTreeMap::from([("VALUE".into(), 1.)]),
                raw_arguments: "MACRO=G29 VARIABLE=k VALUE=1".into(),
            };
            e.timing = Timing::OrderedState;
            r.effects.push(e);
            r.source_commands.push(SourceCommand {
                section: "gcode_macro G31".into(),
                line: commands[0].0 + 1,
                template: command.into(),
                command: command.into(),
                conditions: Vec::new(),
                effect_start: begin,
                effect_end: r.effects.len(),
            });
        }
        "SAVE_VARIABLE" => {
            // Named string/None values are retained verbatim, as well as numeric
            // values. This is an explicit persistence state write. Vendor status
            // commands remain opaque until their binary effects are established.
            let arguments = raw.split_once(' ').map(|(_, s)| s).unwrap_or("");
            let numeric = arguments
                .split_whitespace()
                .filter_map(|s| s.split_once('='))
                .filter_map(|(k, v)| {
                    v.parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .map(|v| (k.into(), v))
                })
                .collect();
            let mut e = event("M400", l)?;
            e.raw_command = Some(raw.into());
            e.kind = EventKind::State {
                command: cmd.into(),
                parameters: numeric,
                raw_arguments: arguments.into(),
            };
            e.timing = Timing::OrderedState;
            r.effects.push(e);
        }
        "BED_MESH_CLEAR" => {
            // Klipper's built-in command clears the active mesh and its Z
            // compensation. It does not probe, move, or establish what mesh
            // was active before this command. A captured macro override could
            // have different effects and must not inherit this interpretation.
            if raw.split_whitespace().count() != 1 {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Captured BED_MESH_CLEAR takes no arguments.",
                ));
            }
            let config = m.capture["config"]
                .as_object()
                .ok_or_else(|| fail("machine_mismatch", "Captured machine config is missing."))?;
            if config.keys().any(|section| {
                let mut words = section.split_ascii_whitespace();
                matches!(words.next(), Some(kind) if kind.eq_ignore_ascii_case("gcode_macro"))
                    && matches!(words.next(), Some(name) if name.eq_ignore_ascii_case("BED_MESH_CLEAR"))
                    && words.next().is_none()
            }) {
                return Err(fail(
                    "macro_source_mismatch",
                    "Captured BED_MESH_CLEAR has a macro override.",
                ));
            }
            let mesh = config
                .get("bed_mesh")
                .filter(|value| value.is_object())
                .ok_or_else(|| fail("machine_mismatch", "Captured bed_mesh config is missing."))?;
            r.source_sections
                .insert("bed_mesh".into(), super::hash(mesh)?);
            let mut e = event("M400", l)?;
            e.raw_command = Some(raw.into());
            e.kind = EventKind::State {
                command: "BED_MESH_CLEAR".into(),
                parameters: BTreeMap::new(),
                raw_arguments: String::new(),
            };
            e.timing = Timing::OrderedState;
            e.execution_uncertain = true;
            e.diagnostics.push(
                "Klipper bed_mesh clear semantics are inferred from the captured config; installed Q2 firmware remains unverified."
                    .into(),
            );
            r.effects.push(e);
            r.unresolved.push(
                "BED_MESH_CLEAR installed firmware behavior is unverified; the ordered clear does not establish the prior mesh or any physical Z correction."
                    .into(),
            );
        }
        "M106" | "M107" => {
            let (_, p) = parameters(raw)?;
            if p.keys().any(|k| !matches!(k.as_str(), "P" | "S")) {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Unsupported fan argument.",
                ));
            }
            let channel = *p.get("P").unwrap_or(&0.);
            let s = if cmd == "M107" {
                0.
            } else {
                *p.get("S").unwrap_or(&255.)
            };
            if ![0., 2., 3., 4.].contains(&channel) || !(0. ..=255.).contains(&s) {
                return Err(fail(
                    "unsupported_fan",
                    "Captured Q2 supports explicit fan channels 0,2,3,4 and S0..255.",
                ));
            }
            let mut e = event("M106 S0", l)?;
            e.raw_command = Some(raw.into());
            e.kind = EventKind::Fan {
                channel: channel as u32,
                fraction: if channel == 4. {
                    if s as i64 > 0 { 1. } else { 0. }
                } else {
                    s / 255.
                },
            };
            r.effects.push(e);
        }
        "M140" | "M190" => {
            let (_, p) = parameters(raw)?;
            let target = p
                .get("S")
                .copied()
                .ok_or_else(|| fail("missing_argument", "Captured bed command requires S."))?;
            if p.len() != 1 {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Captured bed command requires explicit S only.",
                ));
            }
            let bed = &m.capture["config"]["heater_bed"];
            let maximum = bed["max_temp"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .ok_or_else(|| fail("machine_mismatch", "Captured bed maximum is missing."))?;
            // Keep a conservative command scope: the captured max_temp is a
            // measured-temperature shutdown limit, not a proven target margin.
            if target < 0. || target >= maximum {
                return Err(fail(
                    "machine_limit",
                    "Bed target must be nonnegative and below captured max_temp; no overshoot margin is established.",
                ));
            }
            r.source_sections
                .insert("heater_bed".into(), super::hash(bed)?);
            // The FS02 primitive retains an unknown-duration wait for a
            // positive M190 target. M190 S0 retains its existing FS02 barrier.
            r.effects.push(event(raw, l)?);
        }
        "TEMPERATURE_WAIT" => {
            // Klipper's TEMPERATURE_WAIT MAXIMUM waits for a sensor reading at
            // or below the threshold. This is an offline interpretation of the
            // captured QIDI body, not installed-firmware qualification. Refuse
            // any override and other sensors/ranges until separately checked.
            let config = m.capture["config"]
                .as_object()
                .ok_or_else(|| fail("machine_mismatch", "Captured machine config is missing."))?;
            if config.keys().any(|section| {
                let mut words = section.split_ascii_whitespace();
                matches!(words.next(), Some(kind) if kind.eq_ignore_ascii_case("gcode_macro"))
                    && matches!(words.next(), Some(name) if name.eq_ignore_ascii_case("TEMPERATURE_WAIT"))
                    && words.next().is_none()
            }) {
                return Err(fail(
                    "macro_source_mismatch",
                    "Captured TEMPERATURE_WAIT has a macro override.",
                ));
            }
            let mut sensor = None;
            let mut maximum = None;
            for word in raw.split_whitespace().skip(1) {
                let (name, value) = word.split_once('=').ok_or_else(|| {
                    fail("invalid_command", "Malformed TEMPERATURE_WAIT argument.")
                })?;
                if value.is_empty() {
                    return Err(fail("invalid_command", "Empty TEMPERATURE_WAIT argument."));
                }
                match name {
                    "SENSOR" if sensor.is_none() => sensor = Some(value),
                    "MAXIMUM" if maximum.is_none() => {
                        let parsed = value.parse::<f64>().map_err(|_| {
                            fail("invalid_command", "Invalid TEMPERATURE_WAIT maximum.")
                        })?;
                        if !parsed.is_finite() {
                            return Err(fail(
                                "invalid_command",
                                "Nonfinite TEMPERATURE_WAIT maximum.",
                            ));
                        }
                        maximum = Some(parsed);
                    }
                    _ => {
                        return Err(fail(
                            "unsupported_macro_argument",
                            "Captured TEMPERATURE_WAIT requires one SENSOR and one MAXIMUM only.",
                        ));
                    }
                }
            }
            let sensor = sensor
                .ok_or_else(|| fail("missing_argument", "TEMPERATURE_WAIT requires SENSOR."))?;
            let maximum = maximum
                .ok_or_else(|| fail("missing_argument", "TEMPERATURE_WAIT requires MAXIMUM."))?;
            if sensor != "extruder" {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Only the captured extruder sensor is supported.",
                ));
            }
            let extruder = &m.capture["config"]["extruder"];
            let bound = |name: &str| {
                extruder[name]
                    .as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| fail("machine_mismatch", "Captured extruder bound is missing."))
            };
            let minimum = bound("min_temp")?;
            let limit = bound("max_temp")?;
            if minimum >= limit {
                return Err(fail(
                    "machine_mismatch",
                    "Captured extruder range is invalid.",
                ));
            }
            if maximum < minimum || maximum >= limit {
                return Err(fail(
                    "machine_limit",
                    "Extruder wait threshold is outside the captured sensor range.",
                ));
            }
            r.source_sections
                .insert("extruder".into(), super::hash(extruder)?);
            let mut e = event("M400", l)?;
            e.raw_command = Some(raw.into());
            e.kind = EventKind::Wait {
                condition: format!("extruder <= {maximum} Celsius"),
            };
            e.timing = Timing::Barrier {
                reason: "captured extruder maximum-temperature wait; duration depends on measured temperature".into(),
                duration_s: None,
            };
            r.effects.push(e);
        }
        "M109" | "M141" | "M191" | "M204" => {
            let (_, p) = parameters(raw)?;
            if p.keys().any(|k| k != "S") {
                return Err(fail(
                    "unsupported_macro_argument",
                    "This captured macro expansion requires explicit S only.",
                ));
            }
            let s = *p
                .get("S")
                .ok_or_else(|| fail("missing_argument", "Captured macro requires S."))?;
            if cmd == "M204" {
                if s <= 0. || s > m.max_acceleration_mm_s2() {
                    return Err(fail(
                        "machine_limit",
                        "Acceleration outside captured bounds.",
                    ));
                }
                for (name, value) in [("ACCEL", s), ("ACCEL_TO_DECEL", s / 2.)] {
                    let mut e = event("M400", l)?;
                    e.raw_command = Some(format!("SET_VELOCITY_LIMIT {name}={value}"));
                    e.kind = EventKind::State {
                        command: "SET_VELOCITY_LIMIT".into(),
                        parameters: BTreeMap::from([(name.into(), value)]),
                        raw_arguments: format!("{name}={value}"),
                    };
                    e.timing = Timing::OrderedState;
                    r.effects.push(e);
                }
            } else if cmd == "M109" {
                if !(0. ..=375.).contains(&s) {
                    return Err(fail(
                        "machine_limit",
                        "Nozzle target outside captured bounds.",
                    ));
                }
                r.effects.push(event(&format!("M104 S{s}"), l)?);
                if s != 0. {
                    let mut e = event("M400", l)?;
                    e.raw_command = Some(format!(
                        "TEMPERATURE_WAIT SENSOR=extruder MINIMUM={s} MAXIMUM={}",
                        s + 1.
                    ));
                    e.kind = EventKind::Wait {
                        condition: format!("extruder in [{s},{}] Celsius", s + 1.),
                    };
                    e.timing=Timing::Barrier{reason:"captured Q2 M109 waits for inclusive target..target+1 temperature range".into(),duration_s:None};
                    r.effects.push(e);
                }
            } else {
                if s < 0. || s > 65. {
                    return Err(fail(
                        "machine_limit",
                        "Chamber target exceeds captured safe operating scope; no silent clamping.",
                    ));
                }
                let mut e = event(&format!("M141 S{s}"), l)?;
                e.raw_command = Some(format!("SET_HEATER_TEMPERATURE HEATER=chamber TARGET={s}"));
                e.kind = EventKind::Temperature {
                    heater: "chamber".into(),
                    tool: None,
                    target_c: s,
                    wait: false,
                    cooling: false,
                };
                r.effects.push(e);
                if cmd == "M191" && s != 0. {
                    let mut e = event("M400", l)?;
                    e.raw_command = Some(format!(
                        "TEMPERATURE_WAIT SENSOR=\"heater_generic chamber\" MINIMUM={}",
                        s - 2.
                    ));
                    e.kind = EventKind::Wait {
                        condition: format!("chamber >= {} Celsius", s - 2.),
                    };
                    e.timing = Timing::Barrier {
                        reason: "captured chamber minimum wait; no fixed duration".into(),
                        duration_s: None,
                    };
                    r.effects.push(e);
                }
            }
        }
        "AUTOTUNE_SHAPERS" => {
            // This exact capture has an empty macro body. No calibration is
            // fabricated from the misleading command name.
            let mut e = event("M400", l)?;
            e.kind = EventKind::Annotation {
                key: "captured_empty_macro".into(),
                value: "AUTOTUNE_SHAPERS".into(),
            };
            e.raw_command = Some(raw.into());
            e.timing = Timing::OrderedState;
            r.effects.push(e);
        }
        "DISABLE_ALL_SENSOR" | "ENABLE_ALL_SENSOR" => {
            let enabled = if cmd == "ENABLE_ALL_SENSOR" { 1. } else { 0. };
            let mut e = event("M400", l)?;
            e.raw_command = Some(format!(
                "SET_FILAMENT_SENSOR SENSOR=filament_switch_sensor ENABLE={enabled}"
            ));
            e.kind = EventKind::State {
                command: "SET_FILAMENT_SENSOR".into(),
                parameters: BTreeMap::from([("ENABLE".into(), enabled)]),
                raw_arguments: format!("SENSOR=filament_switch_sensor ENABLE={enabled}"),
            };
            e.timing = Timing::OrderedState;
            r.effects.push(e);
        }
        "CLEAR_NOZZLE" => {
            let (_, p) = parameters(raw)?;
            let hotend = *p.get("HOTEND").unwrap_or(&250.);
            if p.keys().any(|k| k != "HOTEND") || !(135. ..=375.).contains(&hotend) {
                return Err(fail(
                    "unsupported_macro_argument",
                    "CLEAR_NOZZLE requires a supported HOTEND temperature.",
                ));
            }
            // The static wipe/purge body is the captured source itself. Only its
            // two scalar parameters are specialized; runtime MOVE_TO_TRASH stays
            // unresolved instead of inventing the initial homed position.
            let body = m.capture["config"]["gcode_macro CLEAR_NOZZLE"]["gcode"]
                .as_str()
                .unwrap();
            for line in body
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with("{%"))
            {
                children.push(
                    line.replace("{hotendtemp}", &hotend.to_string())
                        .replace("{hotendtemp-30}", &(hotend - 30.).to_string()),
                );
            }
        }
        "PRINT_START" => {
            let (_, p) = parameters(raw)?;
            if p.keys()
                .any(|k| !matches!(k.as_str(), "BED" | "HOTEND" | "CHAMBER" | "EXTRUDER"))
            {
                return Err(fail(
                    "unsupported_macro_argument",
                    "Unsupported PRINT_START argument.",
                ));
            }
            let b = *p
                .get("BED")
                .ok_or_else(|| fail("missing_argument", "PRINT_START needs BED."))?;
            let h = *p
                .get("HOTEND")
                .ok_or_else(|| fail("missing_argument", "PRINT_START needs HOTEND."))?;
            let c = *p.get("CHAMBER").unwrap_or(&0.);
            let t = *p.get("EXTRUDER").unwrap_or(&0.);
            // The arguments are templated from the declared filament profile
            // and plate kind (startup.rs); this expansion no longer pins them
            // to the reference's 45/220/0. The captured body applies Jinja
            // `int` to each value, so only integral arguments expand without
            // ambiguity. Heater bounds are enforced by the captured body's own
            // M140/M190/M109/M141 expansions below; emitted == declared is the
            // byte audit's blocking check, not this expansion's.
            if [b, h, c].iter().any(|v| v.fract() != 0.) {
                return Err(fail(
                    "unsupported_macro_argument",
                    "PRINT_START BED/HOTEND/CHAMBER must be integral; the captured macro applies Jinja int.",
                ));
            }
            if t != 0. {
                return Err(fail(
                    "unsupported_macro_argument",
                    "This adapter supports T0 only; PRINT_START EXTRUDER must be 0.",
                ));
            }
            let body = m.capture["config"]["gcode_macro PRINT_START"]["gcode"]
                .as_str()
                .unwrap();
            let substitutions = [
                ("{bedtemp}", b.to_string()),
                ("{hotendtemp}", h.to_string()),
                ("{chambertemp}", c.to_string()),
                ("{extruder}", t.to_string()),
                (
                    "{Polar_cooler}",
                    r.runtime_assumptions
                        .iter()
                        .find(|a| {
                            a.pointer == "/status/save_variables/variables/enable_polar_cooler"
                        })
                        .ok_or_else(|| {
                            fail(
                                "missing_runtime_assumption",
                                "Polar cooler substitution lacks its historical input.",
                            )
                        })?
                        .captured_value
                        .to_string(),
                ),
            ];
            let program = captured_start_program(body, &substitutions)?;
            for (line, template, command, guards) in program {
                let begin = r.effects.len();
                expand(m, &command, l, depth + 1, r)?;
                let end = r.effects.len();
                for effect in &mut r.effects[begin..end] {
                    if template.contains("{Polar_cooler}") {
                        effect.execution_uncertain = true;
                        effect.diagnostics.push(format!("Conditional on historical /status/save_variables/variables/enable_polar_cooler from snapshot {}; must be re-verified live before dispatch.", m.snapshot_sha256));
                    }
                    if !guards.is_empty() {
                        effect.execution_uncertain = true;
                        effect.diagnostics.push(format!(
                            "Conditional captured PRINT_START action: {}",
                            guards.join(" && ")
                        ));
                    }
                }
                r.source_commands.push(SourceCommand {
                    section: "gcode_macro PRINT_START".into(),
                    line,
                    template,
                    command,
                    conditions: guards,
                    effect_start: begin,
                    effect_end: end,
                });
            }
            r.unresolved.push("PRINT_START actions expanded from captured source; Box presence/enabled and other runtime guards remain conditional. This is not an executable replacement macro.".into());
        }
        "PRINT_END" => {
            let body = m.capture["config"]["gcode_macro PRINT_END"]["gcode"]
                .as_str()
                .unwrap();
            for line in body
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with("{%"))
            {
                children.push(line.to_string());
            }
            r.unresolved.push("PRINT_END has runtime idle-timeout/offset/Box branches; expanded effects preserve the captured commands but do not establish their runtime state.".into());
        }
        _ => {
            // Use FS02 only for understood primitive nominal commands. A macro
            // must never inherit a same-named generic command's missing effects.
            let overridden = m.capture["config"]
                .get(format!("gcode_macro {cmd}"))
                .is_some()
                || matches!(cmd, "G28" | "Z_TILT_ADJUST" | "BED_MESH_CALIBRATE");
            if overridden || raw.contains('{') {
                let reason = format!("Unresolved captured runtime macro/geometry effects: {raw}");
                r.effects.push(barrier(raw, &reason, l)?);
                r.unresolved.push(reason);
            } else {
                let e = event(raw, l)?;
                if matches!(e.kind, EventKind::Opaque { .. }) {
                    r.unresolved
                        .push(format!("Missing installed extension semantics: {raw}"));
                }
                r.effects.push(e);
            }
        }
    }
    for child in children {
        expand(m, &child, l, depth + 1, r)?;
    }
    Ok(())
}

#[cfg(test)]
mod temperature_wait_defense_tests {
    use super::*;

    fn machine() -> MachineProfile {
        MachineProfile {
            schema: String::new(),
            snapshot_sha256: String::new(),
            capture: serde_json::json!({
                "config": {
                    "extruder": {"min_temp": "0", "max_temp": "375"},
                    "bed_mesh": {"mesh_min": "10,10", "mesh_max": "260,260"}
                }
            }),
            reference_sha256: String::new(),
            reference_profile_sha256: String::new(),
            reference_gcode: String::new(),
        }
    }

    fn raw_error(machine: &MachineProfile, raw: &str) -> String {
        let mut result = ResolvedMachineAction {
            command: raw.into(),
            snapshot_sha256: String::new(),
            source_sections: BTreeMap::new(),
            effects: Vec::new(),
            source_commands: Vec::new(),
            runtime_assumptions: Vec::new(),
            unresolved: Vec::new(),
        };
        expand(machine, raw, &Limits::default(), 0, &mut result)
            .unwrap_err()
            .code
    }

    #[test]
    fn changed_macro_or_sensor_range_is_refused_inside_the_parser() {
        let raw = "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=190";
        for name in [
            "gcode_macro temperature_wait",
            "gcode_macro Temperature_Wait",
        ] {
            let mut changed = machine();
            changed.capture["config"][name] = serde_json::json!({"gcode":"M400"});
            assert_eq!(raw_error(&changed, raw), "macro_source_mismatch");
        }
        let mut changed = machine();
        changed.capture["config"]["extruder"]["min_temp"] = serde_json::json!("375");
        assert_eq!(raw_error(&changed, raw), "machine_mismatch");
        assert_eq!(
            raw_error(&machine(), "TEMPERATURE_WAIT SENSOR=extruder MAXIMUM=375"),
            "machine_limit"
        );
    }

    #[test]
    fn bed_mesh_clear_rejects_override_or_missing_bound_module_inside_parser() {
        let mut changed = machine();
        changed.capture["config"]["gcode_macro Bed_Mesh_Clear"] =
            serde_json::json!({"gcode": "G1 Z0"});
        assert_eq!(
            raw_error(&changed, "BED_MESH_CLEAR"),
            "macro_source_mismatch"
        );
        let mut changed = machine();
        changed.capture["config"]
            .as_object_mut()
            .unwrap()
            .remove("bed_mesh");
        assert_eq!(raw_error(&changed, "BED_MESH_CLEAR"), "machine_mismatch");
    }
}
