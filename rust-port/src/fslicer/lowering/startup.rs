//! Conservative native probing metadata and the templated startup arguments.
//! The probing rectangles are not exact object contours, exclusion masks,
//! measured material footprints or clearance proofs. PRINT_START BED/HOTEND/
//! CHAMBER and the startup M140/M104/M141 targets are generated from the
//! declared filament profile plus a declared plate kind; the captured macro
//! text itself is emitted verbatim and its runtime effects stay advisory.
use super::*;
use crate::deposition::{Event, Limits, NativeManufacturingSource, ScheduleSource, ScheduledPlan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Which `*_plate_temp_initial_layer` key of the QIDI filament profile feeds
/// the PRINT_START BED argument. The captured machine profile's start template
/// (`profiles/qidi-q2/machine-q2-0.4.json` `machine_start_gcode`) writes
/// `BED=[bed_temperature_initial_layer_single]`, which the slicer resolves per
/// plate; the FS00 reference was sliced with `bed_type: Cool Plate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlateKind {
    Cool,
    Hot,
    Textured,
}
impl PlateKind {
    pub fn bed_pointer(self) -> &'static str {
        match self {
            Self::Cool => "/cool_plate_temp_initial_layer/0",
            Self::Hot => "/hot_plate_temp_initial_layer/0",
            Self::Textured => "/textured_plate_temp_initial_layer/0",
        }
    }
    /// The same plate's other-layer key (`*_plate_temp`), which the donor's
    /// layer-change template sets after the first layer.
    pub fn other_layers_bed_pointer(self) -> &'static str {
        match self {
            Self::Cool => "/cool_plate_temp/0",
            Self::Hot => "/hot_plate_temp/0",
            Self::Textured => "/textured_plate_temp/0",
        }
    }
}
/// Filament-profile pointers of the other two start arguments, from the same
/// captured start template: `HOTEND=[nozzle_temperature_initial_layer]`,
/// `CHAMBER=[chamber_temperatures]`.
pub const HOTEND_POINTER: &str = "/nozzle_temperature_initial_layer/0";
pub const CHAMBER_POINTER: &str = "/chamber_temperatures/0";
/// Other-layer nozzle target of the same filament profile.
pub const HOTEND_OTHER_LAYERS_POINTER: &str = "/nozzle_temperature/0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupArgumentSource {
    /// Generated from the declared filament profile and plate kind.
    DeclaredProfile,
    /// No plate kind declared: the captured reference arguments are carried
    /// and the package stays blocked by `plate_kind_undeclared`.
    CapturedReference,
}

/// The FS00 reference's own PRINT_START arguments, kept beside the declared
/// values so a difference is reported rather than carried silently.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturedStartArguments {
    pub reference_sha256: String,
    pub reference_line: usize,
    pub raw: String,
    pub bed_c: f64,
    pub hotend_c: f64,
    pub chamber_c: f64,
    pub extruder: u32,
}

/// Declared startup heater arguments, recorded in the execution plan and the
/// package. Declared values are slicer setpoints from a captured profile, not
/// calibration evidence, and the plate that ships remains an open question
/// (bead 3dp-ayt) that the explicit `plate_kind` input answers per request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupArguments {
    pub sha256: String,
    pub source: StartupArgumentSource,
    pub plate_kind: Option<PlateKind>,
    pub material_id: String,
    pub material_profile_sha256: String,
    /// Heater name -> filament profile JSON pointer (empty when captured).
    pub profile_pointers: BTreeMap<String, String>,
    pub bed_c: f64,
    pub hotend_c: f64,
    pub chamber_c: f64,
    pub extruder: u32,
    /// Other-layer bed/nozzle targets the declared profile names for every
    /// layer after the first (`*_plate_temp`, `nozzle_temperature`); equal to
    /// the start targets when captured.
    pub other_layers_bed_c: f64,
    pub other_layers_hotend_c: f64,
    pub captured_reference: CapturedStartArguments,
    /// Report rows: each declared argument that differs from the captured
    /// reference (U4 §3: captured BED=45 against hot_plate_temp 60).
    pub reference_differences: Vec<String>,
    /// BLOCKING rows (`temperature_layer_schedule`): an other-layer target
    /// that differs from the start target. Native lowering emits no
    /// layer-change heater command, so such a file would hold the start
    /// target on every layer, which is not the declared profile.
    pub layer_schedule_differences: Vec<String>,
    pub scope: String,
}
impl StartupArguments {
    /// The declared target for a heater named as FS02 names it.
    pub fn declared(&self, heater: &str) -> f64 {
        match heater {
            "bed" => self.bed_c,
            "nozzle" => self.hotend_c,
            _ => self.chamber_c,
        }
    }
}

const STARTUP_SCOPE: &str = "PRINT_START BED/HOTEND/CHAMBER and the startup M140/M104/M141 targets are generated from the declared filament profile and plate kind; the captured macro text is emitted verbatim. Declared values are captured slicer setpoints, not calibration or loaded-spool evidence; every emitted heater target and start argument must equal these values (blocking byte audit), and the captured-reference difference is reported, never carried silently.";

/// Integral temperatures print as integers (`M140 S45`), matching the captured
/// reference bytes; a non-integral declared value keeps its full form.
pub fn temperature_text(value: f64) -> String {
    if value.is_finite() && value.fract() == 0. && value.abs() < 1e9 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// Parse `PRINT_START KEY=VALUE ...` arguments as finite numbers.
pub(super) fn parse_print_start(raw: &str) -> Result<BTreeMap<String, f64>, LoweringFailure> {
    let mut words = raw.split_whitespace();
    if words.next() != Some("PRINT_START") {
        return Err(fail(
            "print_start_argument_mismatch",
            format!("Not a PRINT_START call: {raw}"),
        ));
    }
    let mut args = BTreeMap::new();
    for word in words {
        let (key, value) = word.split_once('=').ok_or_else(|| {
            fail(
                "print_start_argument_mismatch",
                format!("Malformed PRINT_START argument {word}"),
            )
        })?;
        let value = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| {
                fail(
                    "print_start_argument_mismatch",
                    format!("Non-numeric PRINT_START argument {word}"),
                )
            })?;
        if key.is_empty() || args.insert(key.to_string(), value).is_some() {
            return Err(fail(
                "print_start_argument_mismatch",
                format!("Empty or repeated PRINT_START argument {word}"),
            ));
        }
    }
    Ok(args)
}

/// One explicit heater target command as the file states it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ThermalCommand {
    pub command: String,
    pub heater: &'static str,
    pub wait: bool,
    pub target_c: f64,
}
/// Recognize M104/M109/M140/M190/M141/M191 with exactly one `S` target. Any
/// other argument form on these commands is refused rather than interpreted.
pub(super) fn thermal_command(raw: &str) -> Result<Option<ThermalCommand>, LoweringFailure> {
    let mut words = raw.split_whitespace();
    let Some(command) = words.next() else {
        return Ok(None);
    };
    let (heater, wait) = match command {
        "M104" => ("nozzle", false),
        "M109" => ("nozzle", true),
        "M140" => ("bed", false),
        "M190" => ("bed", true),
        "M141" => ("chamber", false),
        "M191" => ("chamber", true),
        _ => return Ok(None),
    };
    let rest: Vec<_> = words.collect();
    let [word] = rest.as_slice() else {
        return Err(fail(
            "temperature_mismatch",
            format!("{command} must carry exactly one S target: {raw}"),
        ));
    };
    let target_c = word
        .strip_prefix('S')
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            fail(
                "temperature_mismatch",
                format!("Malformed heater target: {raw}"),
            )
        })?;
    Ok(Some(ThermalCommand {
        command: command.into(),
        heater,
        wait,
        target_c,
    }))
}

pub(super) fn captured_reference(
    m: &MachineProfile,
) -> Result<CapturedStartArguments, LoweringFailure> {
    let (line, raw) = m
        .startup()
        .into_iter()
        .find(|(_, s)| s == "PRINT_START" || s.starts_with("PRINT_START "))
        .ok_or_else(|| {
            fail(
                "machine_mismatch",
                "Captured reference startup has no PRINT_START call.",
            )
        })?;
    let args = parse_print_start(&raw)?;
    let required = |key: &str| {
        args.get(key).copied().ok_or_else(|| {
            fail(
                "machine_mismatch",
                format!("Captured reference PRINT_START lacks {key}."),
            )
        })
    };
    let extruder = args.get("EXTRUDER").copied().unwrap_or(0.);
    if extruder != 0. {
        return Err(fail(
            "machine_mismatch",
            "Captured reference PRINT_START is not a T0 start.",
        ));
    }
    Ok(CapturedStartArguments {
        reference_sha256: m.reference_sha256.clone(),
        reference_line: line,
        raw,
        bed_c: required("BED")?,
        hotend_c: required("HOTEND")?,
        chamber_c: args.get("CHAMBER").copied().unwrap_or(0.),
        extruder: 0,
    })
}

/// The captured-reference variant: no plate kind, reference values carried.
pub(super) fn captured_arguments(
    m: &MachineProfile,
    material_id: &str,
    material_profile_sha256: &str,
) -> Result<StartupArguments, LoweringFailure> {
    let captured = captured_reference(m)?;
    let mut a = StartupArguments {
        sha256: String::new(),
        source: StartupArgumentSource::CapturedReference,
        plate_kind: None,
        material_id: material_id.into(),
        material_profile_sha256: material_profile_sha256.into(),
        profile_pointers: BTreeMap::new(),
        bed_c: captured.bed_c,
        hotend_c: captured.hotend_c,
        chamber_c: captured.chamber_c,
        extruder: captured.extruder,
        other_layers_bed_c: captured.bed_c,
        other_layers_hotend_c: captured.hotend_c,
        captured_reference: captured,
        reference_differences: Vec::new(),
        layer_schedule_differences: Vec::new(),
        scope: STARTUP_SCOPE.into(),
    };
    a.sha256 = hash(&a)?;
    Ok(a)
}

/// Resolve the startup arguments from the frozen material profile and the
/// declared plate kind. Reads the exact profile bytes bound by the request
/// (same hash discipline as the operating and park policies); with no plate
/// kind nothing is read and the captured reference values are carried.
pub(super) fn resolve_arguments(
    source: &NativeManufacturingSource,
    plate_kind: Option<PlateKind>,
    m: &MachineProfile,
    l: &Limits,
) -> Result<StartupArguments, LoweringFailure> {
    let material = source.profiles()?.material;
    let mut a = captured_arguments(m, &material.id, &material.profile.sha256)?;
    let Some(kind) = plate_kind else {
        return Ok(a);
    };
    let max = l
        .max_document_bytes
        .min(l.max_input_bytes)
        .min(source.resources().max_input_bytes);
    let bytes = read_bytes(&material.profile.path, max)?;
    if evidence::digest_bytes(&bytes) != material.profile.sha256 {
        return Err(fail(
            "stale_hash",
            format!(
                "Material profile {} changed.",
                material.profile.path.display()
            ),
        ));
    }
    let doc: Value =
        serde_json::from_slice(&bytes).map_err(|e| fail("startup_profile", e.to_string()))?;
    let read = |pointer: &str| -> Result<f64, LoweringFailure> {
        let value = doc.pointer(pointer).ok_or_else(|| {
            fail(
                "startup_profile",
                format!("Material profile lacks {pointer}."),
            )
        })?;
        value
            .as_str()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .or_else(|| value.as_f64())
            .filter(|v| v.is_finite() && v.fract() == 0. && *v >= 0.)
            .ok_or_else(|| {
                fail(
                    "startup_profile",
                    format!("{pointer} must be a nonnegative integral temperature."),
                )
            })
    };
    let limit = |section: &str, key: &str| -> Result<f64, LoweringFailure> {
        m.capture["config"][section][key]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .ok_or_else(|| {
                fail(
                    "machine_mismatch",
                    format!("Captured {section} {key} is missing."),
                )
            })
    };
    let bed = read(kind.bed_pointer())?;
    let hotend = read(HOTEND_POINTER)?;
    let chamber = read(CHAMBER_POINTER)?;
    let other_bed = read(kind.other_layers_bed_pointer())?;
    let other_hotend = read(HOTEND_OTHER_LAYERS_POINTER)?;
    // The same captured bounds the macro expansion applies (effects.rs M140,
    // M109 and M141 branches): bed below heater_bed max_temp, nozzle at most
    // the extruder max_temp, chamber within the captured 0..65 scope.
    if bed.max(other_bed) >= limit("heater_bed", "max_temp")?
        || hotend.max(other_hotend) > limit("extruder", "max_temp")?
        || chamber > 65.
    {
        return Err(fail(
            "machine_limit",
            format!(
                "Declared start targets bed {bed} / hotend {hotend} / chamber {chamber} exceed the captured Q2 heater scope."
            ),
        ));
    }
    let c = &a.captured_reference;
    let mut differences = Vec::new();
    for (key, declared, captured, pointer) in [
        ("BED", bed, c.bed_c, kind.bed_pointer()),
        ("HOTEND", hotend, c.hotend_c, HOTEND_POINTER),
        ("CHAMBER", chamber, c.chamber_c, CHAMBER_POINTER),
    ] {
        if declared != captured {
            differences.push(format!(
                "print_start_arguments/{key}: declared {} from {pointer} of material {} ({}) differs from the captured FS00 reference {} at reference line {}; the declared value is emitted and audited, the reference value is reported.",
                temperature_text(declared),
                material.id,
                material.profile.sha256,
                temperature_text(captured),
                c.reference_line
            ));
        }
    }
    let mut layer_schedule = Vec::new();
    for (heater, start, start_pointer, other, other_pointer) in [
        (
            "bed",
            bed,
            kind.bed_pointer(),
            other_bed,
            kind.other_layers_bed_pointer(),
        ),
        (
            "nozzle",
            hotend,
            HOTEND_POINTER,
            other_hotend,
            HOTEND_OTHER_LAYERS_POINTER,
        ),
    ] {
        if other != start {
            layer_schedule.push(format!(
                "declared {heater} target {} from {other_pointer} for layers after the first differs from the start target {} from {start_pointer} of material {} ({}); native lowering emits no layer-change heater command, so the file would hold {} on every layer.",
                temperature_text(other),
                temperature_text(start),
                material.id,
                material.profile.sha256,
                temperature_text(start)
            ));
        }
    }
    a.source = StartupArgumentSource::DeclaredProfile;
    a.plate_kind = Some(kind);
    a.profile_pointers = BTreeMap::from([
        ("bed".to_string(), kind.bed_pointer().to_string()),
        ("nozzle".to_string(), HOTEND_POINTER.to_string()),
        ("chamber".to_string(), CHAMBER_POINTER.to_string()),
        (
            "bed_other_layers".to_string(),
            kind.other_layers_bed_pointer().to_string(),
        ),
        (
            "nozzle_other_layers".to_string(),
            HOTEND_OTHER_LAYERS_POINTER.to_string(),
        ),
    ]);
    a.bed_c = bed;
    a.hotend_c = hotend;
    a.chamber_c = chamber;
    a.other_layers_bed_c = other_bed;
    a.other_layers_hotend_c = other_hotend;
    a.reference_differences = differences;
    a.layer_schedule_differences = layer_schedule;
    a.sha256 = String::new();
    a.sha256 = hash(&a)?;
    Ok(a)
}

/// Render one captured startup line with the declared arguments: PRINT_START
/// BED/HOTEND/CHAMBER/EXTRUDER values and the single S target of an explicit
/// heater command. Every other line, and every other argument, is verbatim.
pub(super) fn template_line(raw: &str, a: &StartupArguments) -> Result<String, LoweringFailure> {
    if raw == "PRINT_START" || raw.starts_with("PRINT_START ") {
        let mut words = raw.split_whitespace();
        let mut out = vec![words.next().unwrap().to_string()];
        for word in words {
            let (key, _) = word.split_once('=').ok_or_else(|| {
                fail(
                    "machine_mismatch",
                    format!("Malformed captured PRINT_START argument {word}"),
                )
            })?;
            let value = match key {
                "BED" => temperature_text(a.bed_c),
                "HOTEND" => temperature_text(a.hotend_c),
                "CHAMBER" => temperature_text(a.chamber_c),
                "EXTRUDER" => a.extruder.to_string(),
                _ => {
                    out.push(word.to_string());
                    continue;
                }
            };
            out.push(format!("{key}={value}"));
        }
        return Ok(out.join(" "));
    }
    if let Some(t) = thermal_command(raw)? {
        return Ok(format!(
            "{} S{}",
            t.command,
            temperature_text(a.declared(t.heater))
        ));
    }
    Ok(raw.to_string())
}

/// Independent line-by-line check of the emitted fixed startup against the
/// captured reference: heater-bearing lines must carry the declared targets
/// and arguments, everything else must be byte-identical.
pub(super) fn startup_lines_conform(
    fixed: &[String],
    reference: &[String],
    a: &StartupArguments,
) -> Result<(), LoweringFailure> {
    if fixed.len() != reference.len() {
        return Err(fail(
            "native_startup",
            "Native startup command count differs from the fixed reference actions.",
        ));
    }
    for (f, r) in fixed.iter().zip(reference) {
        if r == "PRINT_START" || r.starts_with("PRINT_START ") {
            let emitted = parse_print_start(f)?;
            let captured = parse_print_start(r)?;
            if emitted.keys().ne(captured.keys()) {
                return Err(fail(
                    "print_start_argument_mismatch",
                    "PRINT_START argument set differs from the captured reference.",
                ));
            }
            for (key, value) in &emitted {
                let expected = match key.as_str() {
                    "BED" => a.bed_c,
                    "HOTEND" => a.hotend_c,
                    "CHAMBER" => a.chamber_c,
                    "EXTRUDER" => f64::from(a.extruder),
                    _ => captured[key],
                };
                if *value != expected {
                    return Err(fail(
                        "print_start_argument_mismatch",
                        format!("PRINT_START {key}={value} differs from the declared {expected}."),
                    ));
                }
            }
        } else if let Some(rt) = thermal_command(r)? {
            let ft = thermal_command(f)?.ok_or_else(|| {
                fail(
                    "temperature_mismatch",
                    format!("Startup heater command {r} was replaced by {f}."),
                )
            })?;
            let expected = a.declared(ft.heater);
            if ft.command != rt.command
                || ft.heater != rt.heater
                || ft.wait != rt.wait
                || ft.target_c != expected
            {
                return Err(fail(
                    "temperature_mismatch",
                    format!(
                        "Startup {f} differs from the declared {} target {expected}.",
                        rt.heater
                    ),
                ));
            }
        } else if f != r {
            return Err(fail(
                "native_startup",
                format!("Fixed startup action {f} differs from the reference {r}."),
            ));
        }
    }
    Ok(())
}

pub(super) fn name(id: &str) -> String {
    format!("fslicer_{}", evidence::digest_bytes(id.as_bytes()))
}
pub(super) fn layer_count(s: &ScheduledPlan) -> Result<usize, LoweringFailure> {
    let mut last = None;
    let mut count = 0;
    for e in &s.events {
        let z = e.stratum.as_ref().unwrap().top_z_mm;
        if last.is_some_and(|old| z < old) {
            return Err(fail(
                "operating_layer_order",
                "Native layer metadata requires ascending deposition-plane groups.",
            ));
        }
        if last != Some(z) {
            count += 1;
            last = Some(z);
        }
    }
    Ok(count)
}
pub(super) fn commands(
    s: &ScheduledPlan,
    m: &MachineProfile,
    arguments: &StartupArguments,
) -> Result<Vec<(Option<usize>, String, Option<String>)>, LoweringFailure> {
    let mut objects = BTreeMap::<String, ([f64; 2], [f64; 2], f64)>::new();
    for e in &s.events {
        let id = e.object_id.as_ref().unwrap();
        let entry =
            objects
                .entry(id.clone())
                .or_insert(([f64::INFINITY; 2], [f64::NEG_INFINITY; 2], 0.));
        entry.2 = entry.2.max(e.profile.width.as_ref().unwrap().value_mm / 2.);
        for span in &e.spans {
            for p in [span.start, span.end] {
                let p = super::prepare::emitted_point(p);
                for axis in 0..2 {
                    entry.0[axis] = entry.0[axis].min(p.0[axis]);
                    entry.1[axis] = entry.1[axis].max(p.0[axis]);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (id, (lo, hi, radius)) in objects {
        // Outward rounding preserves conservative coverage in the emitted JSON.
        let lo = lo.map(|v| ((v - radius) * 1e6).floor() / 1e6);
        let hi = hi.map(|v| ((v + radius) * 1e6).ceil() / 1e6);
        let polygon = json!([lo, [hi[0], lo[1]], hi, [lo[0], hi[1]], lo]);
        out.push((
            None,
            format!(
                "EXCLUDE_OBJECT_DEFINE NAME={} CENTER={},{} POLYGON={polygon}",
                name(&id),
                (lo[0] + hi[0]) / 2.,
                (lo[1] + hi[1]) / 2.
            ),
            Some(id),
        ));
    }
    let count = layer_count(s)?;
    for (line, raw) in m.startup() {
        if raw.starts_with("EXCLUDE_OBJECT_DEFINE ") || raw.starts_with("M73 ") {
            continue;
        }
        let raw = if raw.starts_with("SET_PRINT_STATS_INFO TOTAL_LAYER=") {
            format!("SET_PRINT_STATS_INFO TOTAL_LAYER={count}")
        } else {
            template_line(&raw, arguments)?
        };
        out.push((Some(line), raw, None));
    }
    Ok(out)
}

// Reopen actual definitions and deposition coordinates independently. No call
// to the startup constructor, emitter, or its footprint aggregation occurs here.
pub(super) fn audit(
    plan: &ExecutionPlan,
    observed: &[Event],
    _l: &Limits,
) -> Result<Value, LoweringFailure> {
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    let scheduled: BTreeMap<_, _> = plan
        .schedule
        .events
        .iter()
        .map(|e| (e.id.as_str(), e))
        .collect();
    let mut definitions = BTreeMap::<String, ([f64; 2], [f64; 2])>::new();
    let mut start_seen = false;
    let mut totals = Vec::new();
    let mut currents = Vec::new();
    let mut group = 0usize;
    let mut last_z = None;
    let mut printed = BTreeMap::<String, ([f64; 2], [f64; 2], f64)>::new();
    let mut fixed = Vec::new();
    for (e, o) in observed.iter().zip(&plan.origins) {
        let raw = e.raw_command.as_deref().unwrap_or("");
        if raw.starts_with("M73 ") {
            return Err(fail(
                "native_progress",
                "Copied or invented M73 progress is not supported.",
            ));
        }
        if raw.starts_with("PRINT_START ") {
            start_seen = true;
        }
        if let Some(args) = raw.strip_prefix("EXCLUDE_OBJECT_DEFINE ") {
            if start_seen || o.phase != Phase::Startup {
                return Err(fail(
                    "object_definition_order",
                    "Native object definitions must precede PRINT_START.",
                ));
            }
            let fields = args
                .split_whitespace()
                .map(|s| {
                    s.split_once('=')
                        .ok_or_else(|| fail("object_definition", "Malformed definition argument."))
                })
                .collect::<Result<BTreeMap<_, _>, _>>()?;
            if fields.len() != 3
                || args.split_whitespace().count() != 3
                || !fields.contains_key("NAME")
                || !fields.contains_key("CENTER")
                || !fields.contains_key("POLYGON")
            {
                return Err(fail(
                    "object_definition",
                    "Definition needs name, center and polygon.",
                ));
            }
            let polygon: Vec<[f64; 2]> = serde_json::from_str(fields["POLYGON"])
                .map_err(|_| fail("object_definition", "Malformed polygon."))?;
            let center: Vec<f64> = fields["CENTER"]
                .split(',')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .map_err(|_| fail("object_definition", "Malformed center."))?;
            if polygon.len() != 5 || polygon[0] != polygon[4] || center.len() != 2 {
                return Err(fail(
                    "object_definition",
                    "Expected a closed conservative rectangle.",
                ));
            }
            let lo = polygon[0];
            let hi = polygon[2];
            if polygon[1] != [hi[0], lo[1]]
                || polygon[3] != [lo[0], hi[1]]
                || (0..2).any(|a| {
                    !lo[a].is_finite()
                        || !hi[a].is_finite()
                        || hi[a] <= lo[a]
                        || !near(center[a], (lo[a] + hi[a]) / 2., 1e-10)
                })
            {
                return Err(fail("object_definition", "Invalid rectangle or center."));
            }
            if definitions
                .insert(fields["NAME"].into(), (lo, hi))
                .is_some()
            {
                return Err(fail("object_definition", "Duplicate definition."));
            }
            continue;
        }
        if let Some(v) = raw.strip_prefix("SET_PRINT_STATS_INFO TOTAL_LAYER=") {
            if o.phase != Phase::Startup {
                return Err(fail(
                    "layer_metadata",
                    "Total layer count is not in startup.",
                ));
            }
            totals.push(
                v.parse::<usize>()
                    .map_err(|_| fail("layer_metadata", "Invalid total layer count."))?,
            );
            continue;
        }
        if let Some(v) = raw.strip_prefix("SET_PRINT_STATS_INFO CURRENT_LAYER=") {
            if o.phase != Phase::Layer {
                return Err(fail("layer_metadata", "Current layer has wrong phase."));
            }
            currents.push(
                v.parse::<usize>()
                    .map_err(|_| fail("layer_metadata", "Invalid current layer."))?,
            );
            continue;
        }
        if o.phase == Phase::Startup {
            fixed.push(raw.to_string());
        }
        if o.phase != Phase::Deposition {
            continue;
        }
        let z = e.stratum.as_ref().unwrap().top_z_mm;
        if last_z != Some(z) {
            group += 1;
            last_z = Some(z);
        }
        if currents.len() != group || currents.last() != Some(&group) || e.layer != group {
            return Err(fail(
                "layer_metadata",
                "Layer metadata does not precede its actual native deposition group.",
            ));
        }
        // Look up the intended scheduled subspan independently of the emitted
        // profile and footprint constructor. A path-level default is not an
        // authority for a future local profile split.
        let source = o
            .native_path
            .as_deref()
            .and_then(|id| scheduled.get(id))
            .ok_or_else(|| fail("object_footprint", "Deposition has no scheduled path."))?;
        let width = source
            .profile
            .width
            .as_ref()
            .ok_or_else(|| fail("object_footprint", "Scheduled subspan has no local width."))?;
        if o.native_span.and_then(|i| source.spans.get(i)).is_none()
            || e.object_id != source.object_id
            || e.profile.width.as_ref() != Some(width)
        {
            return Err(fail(
                "object_footprint",
                "Deposition object, span or local width differs from its scheduled source.",
            ));
        }
        let entry = printed
            .entry(source.object_id.as_ref().unwrap().clone())
            .or_insert(([f64::INFINITY; 2], [f64::NEG_INFINITY; 2], 0.));
        entry.2 = entry.2.max(width.value_mm / 2.);
        for p in [e.spans[0].start, e.spans[0].end] {
            for a in 0..2 {
                entry.0[a] = entry.0[a].min(p.0[a]);
                entry.1[a] = entry.1[a].max(p.0[a]);
            }
        }
    }
    let reference: Vec<_> = plan
        .machine
        .startup()
        .into_iter()
        .map(|(_, r)| r)
        .filter(|r| {
            !r.starts_with("EXCLUDE_OBJECT_DEFINE ")
                && !r.starts_with("SET_PRINT_STATS_INFO TOTAL_LAYER=")
                && !r.starts_with("M73 ")
        })
        .collect();
    // Heater-bearing startup lines carry the declared arguments; the rest of
    // the fixed reference actions must be exact. Checked line by line before
    // the aggregate comparison so a thermal difference is named as such.
    startup_lines_conform(&fixed, &reference, &plan.startup_arguments)?;
    if !start_seen
        || totals != vec![group]
        || currents.len() != group
        || definitions.len() != printed.len()
    {
        return Err(fail(
            "native_startup",
            "Native startup/layer evidence differs from fixed reference actions or printed object set.",
        ));
    }
    let mut rows = Vec::new();
    for (id, (lo, hi, radius)) in printed {
        let (actual_lo, actual_hi) = definitions
            .get(&name(&id))
            .ok_or_else(|| fail("object_definition", "Scheduled native object is undefined."))?;
        for a in 0..2 {
            if actual_lo[a] > lo[a] - radius + 1e-12
                || actual_hi[a] < hi[a] + radius - 1e-12
                || (actual_lo[a] - (lo[a] - radius)).abs() > 1.01e-6
                || (actual_hi[a] - (hi[a] + radius)).abs() > 1.01e-6
            {
                return Err(fail(
                    "object_footprint",
                    "Native definition omits material or has stale/unrelated bounds.",
                ));
            }
        }
        let identity = intent.objects.iter().find(|o| o.id == id).unwrap();
        rows.push(json!({"object":identity,"firmware_name":name(&id),"minimum_xy_mm":actual_lo,"maximum_xy_mm":actual_hi,"maximum_scheduled_local_width_mm":radius * 2.}));
    }
    Ok(
        json!({"state":"source_rule_conformant","objects":rows,"total_layers":group,"footprint_scope":"Conservative scheduled-material XY bounding rectangles for captured KAMP extrema; not exact object shapes or exclusion masks","progress":"Donor M73 display metadata omitted; no native time/progress estimate invented","reference_definition_lines":[16,17],"snapshot_sha256":plan.machine.snapshot_sha256,
            "startup_arguments":plan.startup_arguments,"thermal_lines":"PRINT_START arguments and the startup heater targets checked against the declared values; other fixed actions exact"}),
    )
}
