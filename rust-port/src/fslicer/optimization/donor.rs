//! Exact-byte process edits with conservative whole-plan causal admission.
use super::{OptimizationFailure, fail, hash};
use crate::deposition::{self, Event, EventKind, ObservedCommandPlan, Timing};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}
impl Range {
    fn admits(self, x: f64) -> bool {
        x.is_finite() && x >= self.min && x <= self.max
    }
    fn valid(self) -> bool {
        self.min.is_finite() && self.max.is_finite() && self.min <= self.max
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessEdit {
    Feed { line: usize, mm_s: f64 },
    Acceleration { line: usize, mm_s2: f64 },
    Fan { line: usize, fraction: f64 },
    NozzleTemperature { line: usize, celsius: f64 },
    DwellAfter { line: usize, seconds: f64 },
}
impl ProcessEdit {
    pub fn line(&self) -> usize {
        match self {
            Self::Feed { line, .. }
            | Self::Acceleration { line, .. }
            | Self::Fan { line, .. }
            | Self::NozzleTemperature { line, .. }
            | Self::DwellAfter { line, .. } => *line,
        }
    }
}
/// The same complete envelope and continuous clearance predicate as FS07.
/// All component geometry, qualification and declared uncertainty are hashed
/// with the policy; no free-standing digest can manufacture clearance evidence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DwellClearance {
    pub envelope: crate::native_schedule::Envelope,
    pub protected: Vec<crate::native_schedule::Obstacle>,
    pub resources: crate::manufacturing::ResourceBudget,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditPolicy {
    pub feed_mm_s: Range,
    pub acceleration_mm_s2: Range,
    pub fan_fraction: Range,
    pub nozzle_c: Range,
    pub dwell_s: Range,
    pub max_commanded_flow_mm3_s: f64,
    pub max_edits: usize,
    pub clearance: Option<DwellClearance>,
}
impl EditPolicy {
    pub fn validate(&self) -> Result<(), OptimizationFailure> {
        if ![
            self.feed_mm_s,
            self.acceleration_mm_s2,
            self.fan_fraction,
            self.nozzle_c,
            self.dwell_s,
        ]
        .iter()
        .all(|r| r.valid())
            || self.feed_mm_s.min <= 0.
            || self.acceleration_mm_s2.min <= 0.
            || self.fan_fraction.min < 0.
            || self.fan_fraction.max > 1.
            || self.nozzle_c.min < 0.
            || self.dwell_s.min < 0.
            || !self.max_commanded_flow_mm3_s.is_finite()
            || self.max_commanded_flow_mm3_s <= 0.
            || self.max_edits == 0
        {
            return Err(fail(
                "invalid_policy",
                "Finite ordered process bounds and positive budgets are required.",
            ));
        }
        if let Some(c) = &self.clearance {
            crate::planar::WorkBudget::new(&c.resources).map_err(|e| fail(&e.code, e.message))?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingsDelta {
    pub source_line: usize,
    pub control: String,
    pub before: f64,
    pub after: f64,
    pub unit: String,
    /// Unchanged donor command which ends this edit's modal influence.
    pub restored_at_line: Option<usize>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditedPlan {
    pub baseline_sha256: String,
    pub plan: ObservedCommandPlan,
    pub deltas: Vec<SettingsDelta>,
    pub nominal_sha256: String,
}

/// Check causal admission across the complete plan. No line-local exception can
/// launder uncertainty propagated by an earlier macro or unknown bead height.
pub fn causal_gate(p: &ObservedCommandPlan) -> Result<(), OptimizationFailure> {
    p.validate(&p.options.limits)?;
    for e in &p.events {
        if let EventKind::State {
            command,
            parameters,
            ..
        } = &e.kind
        {
            if (command == "M204" && (parameters.len() != 1 || !parameters.contains_key("S")))
                || (command == "M220" && parameters.get("S").copied() != Some(100.))
                || matches!(
                    command.as_str(),
                    "M205" | "SET_VELOCITY_LIMIT" | "SET_FAN_SPEED" | "SET_HEATER_TEMPERATURE"
                )
            {
                return Err(fail(
                    "unknown_modal_scope",
                    format!(
                        "{} needs an effective alias/firmware model; entire scope restricted.",
                        command
                    ),
                ));
            }
        }

        if e.execution_uncertain || matches!(e.kind, EventKind::Opaque { .. }) {
            return Err(fail(
                "unknown_causal_scope",
                format!(
                    "Unresolved execution at {}; entire donor plan is restricted.",
                    e.id
                ),
            ));
        }
        if e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
            && (e
                .profile
                .extrusion_height
                .as_ref()
                .is_none_or(|h| !h.value_mm.is_finite() || h.value_mm <= 0.)
                || e.profile
                    .width
                    .as_ref()
                    .is_none_or(|w| !w.value_mm.is_finite() || w.value_mm <= 0.))
        {
            return Err(fail(
                "unknown_bead_scope",
                format!(
                    "Missing local bead dimensions at {}; entire donor plan is restricted.",
                    e.id
                ),
            ));
        }
    }
    Ok(())
}

/// Identity of all geometric/volume/order/material facts, excluding line-derived
/// IDs and process controls. This includes travels and extruder-only pulses.
pub fn nominal_identity(p: &ObservedCommandPlan) -> Result<String, OptimizationFailure> {
    let rows: Vec<_> = p.events.iter().filter(|e| matches!(e.kind,EventKind::Motion|EventKind::Extruder{..}|EventKind::ToolChange{..}))
        .map(|e| serde_json::json!({"kind":e.kind,"tool":e.tool,"object":e.object_id,
            "donor_object":e.donor_object,"role":e.extrusion_role,"layer":e.layer,
            "stratum":e.stratum,"material":e.material_id,"volumes":e.volumes,"spans":e.spans,
            "width":e.profile.width.as_ref().map(|d|d.value_mm),
            "height":e.profile.extrusion_height.as_ref().map(|d|d.value_mm),
            "stratum_height":e.profile.stratum_height.as_ref().map(|d|d.value_mm),"geometry":e.geometry_status}))
        .collect();
    hash(&(rows, &p.options.object_bindings, &p.features, &p.coverage))
}

/// Only ordinary, explicit numeric command fields are editable. Transport checksums,
/// duplicate parameters, expressions and compact ambiguous forms are refused.
fn fields(raw: &str) -> Result<(String, BTreeMap<String, f64>, String), OptimizationFailure> {
    let (body, comment) = raw.split_once(';').unwrap_or((raw, ""));
    if body.contains('*') || body.trim_start().starts_with('N') {
        return Err(fail(
            "transport_edit",
            "Numbered/checksummed commands are not editable.",
        ));
    }
    let mut words = body.split_whitespace();
    let command = words.next().unwrap_or("").to_owned();
    let mut args = BTreeMap::new();
    for word in words {
        let (k, v) = word.split_at(word.char_indices().nth(1).map_or(word.len(), |(i, _)| i));
        let n = v.parse::<f64>().map_err(|_| {
            fail(
                "unsupported_edit",
                "Explicit spaced numeric parameters required.",
            )
        })?;
        if k.len() != 1 || !n.is_finite() || args.insert(k.to_owned(), n).is_some() {
            return Err(fail(
                "unsupported_edit",
                "Duplicate/nonfinite command parameter.",
            ));
        }
    }
    Ok((command, args, comment.into()))
}
fn restoration(
    p: &ObservedCommandPlan,
    line: usize,
    control: &str,
    channel: Option<f64>,
) -> Option<usize> {
    p.events
        .iter()
        .filter(|e| e.source_line.is_some_and(|n| n > line))
        .find_map(|e| {
            let (cmd, args, _) = fields(e.raw_command.as_deref()?).ok()?;
            let matches = match control {
                "feed" => {
                    matches!(cmd.as_str(), "G0" | "G1" | "G2" | "G3") && args.contains_key("F")
                }
                "acceleration" => cmd == "M204" && args.contains_key("S"),
                "fan" => {
                    matches!(cmd.as_str(), "M106" | "M107")
                        && args.get("P").copied().unwrap_or(0.) == channel.unwrap_or(0.)
                }
                "nozzle_temperature" => {
                    matches!(cmd.as_str(), "M104" | "M109")
                        && args.get("T").copied().or(e.tool.map(|v| v as f64)) == channel
                }
                _ => false,
            };
            matches.then_some(e.source_line).flatten()
        })
}
fn dwell_safe(
    p: &ObservedCommandPlan,
    e: &Event,
    policy: &EditPolicy,
) -> Result<(), OptimizationFailure> {
    let c = policy.clearance.as_ref().ok_or_else(|| {
        fail(
            "dwell_clearance_unknown",
            "Positive dwell requires declared full-head clearance.",
        )
    })?;
    let point = e
        .spans
        .last()
        .filter(|_| matches!(e.kind, EventKind::Motion))
        .map(|s| s.end.0)
        .ok_or_else(|| {
            fail(
                "dwell_position_unknown",
                "Dwell must follow an existing donor motion endpoint.",
            )
        })?;
    if e.volumes.deposited_command_mm3.is_none_or(|v| v != 0.) {
        return Err(fail(
            "dwell_extrusion_state",
            "Dwell endpoint must be nondepositing donor travel.",
        ));
    }
    let mut held = 0.;
    let mut temp = None;
    let mut pa = None;
    for prior in p
        .events
        .iter()
        .take_while(|x| x.source_line <= e.source_line)
    {
        match &prior.kind {
            EventKind::Extruder {
                filament_delta_mm: Some(v),
                ..
            } => {
                held = (held - v).max(0.);
            }
            EventKind::Motion => {
                // No motion with extrusion/recovery may intervene after retraction.
                if prior.volumes.commanded_mm3.is_some_and(|v| v != 0.) {
                    held = 0.;
                }
            }
            EventKind::Temperature {
                heater,
                tool,
                target_c,
                wait,
                ..
            } if heater == "nozzle" && *tool == e.tool => {
                if *wait {
                    return Err(fail(
                        "dwell_thermal_state",
                        "Unresolved heater wait prevents dwell insertion.",
                    ));
                }
                temp = Some(*target_c);
            }
            EventKind::State {
                command,
                parameters,
                ..
            } if command == "M900" => pa = parameters.get("K").copied(),
            EventKind::State {
                command,
                parameters,
                ..
            } if command == "SET_PRESSURE_ADVANCE" => pa = parameters.get("ADVANCE").copied(),
            EventKind::ToolChange { .. } => {
                held = 0.;
                temp = None;
                pa = None;
            }
            _ => {}
        }
    }
    if held <= 0. || pa.is_none() || temp.is_none_or(|t| !policy.nozzle_c.admits(t) || t <= 0.) {
        return Err(fail(
            "dwell_state_unknown",
            "Dwell needs explicit unrecovered retraction, pressure setting and bounded active heater target.",
        ));
    }
    // Adapt immutable parsed spans into the existing FS07 obstacle vocabulary.
    // Outward rounding keeps this mapping conservative even at large coordinates.
    // Include all donor deposition, not just preceding spans: future protected
    // surfaces cannot silently become an allowed parking point.
    let mut budget =
        crate::planar::WorkBudget::new(&c.resources).map_err(|e| fail(&e.code, e.message))?;
    let mut prior = Vec::new();
    for ev in &p.events {
        if !ev.volumes.deposited_command_mm3.is_some_and(|v| v > 0.) {
            continue;
        }
        let width = ev.profile.width.as_ref().unwrap().value_mm;
        let height = ev.profile.extrusion_height.as_ref().unwrap().value_mm;
        for (index, s) in ev.spans.iter().enumerate() {
            budget
                .charge(256, 1)
                .map_err(|e| fail(&e.code, e.message))?;
            prior.push(crate::native_schedule::Obstacle {
                id: format!("{}/span/{index}", ev.id),
                bounds: crate::native_schedule::BoxMm {
                    min: std::array::from_fn(|a| {
                        (s.start.0[a].min(s.end.0[a]) - if a == 2 { height } else { width / 2. })
                            .next_down()
                    }),
                    max: std::array::from_fn(|a| {
                        if a == 2 {
                            s.start.0[a].max(s.end.0[a])
                        } else {
                            (s.start.0[a].max(s.end.0[a]) + width / 2.).next_up()
                        }
                    }),
                },
                uncertainty_mm: [0.; 3],
            });
        }
    }
    let witnesses = crate::native_schedule::check_motion(
        &c.envelope,
        &prior,
        &c.protected,
        deposition::PointMm(point),
        deposition::PointMm(point),
        true,
        &mut budget,
    )
    .map_err(|e| fail(&e.code, e.message))?;
    if witnesses.is_empty() || witnesses.iter().any(|w| !w.clear) {
        return Err(fail(
            "dwell_clearance_failed",
            "FS07 stationary full-head check intersects model/protected/static geometry.",
        ));
    }
    Ok(())
}

pub fn apply(
    p: &ObservedCommandPlan,
    edits: &[ProcessEdit],
    policy: &EditPolicy,
) -> Result<EditedPlan, OptimizationFailure> {
    apply_inner(p, edits, policy, true)
}
/// Draft construction only. The source-bound adapter MUST attach the repeated
/// whole-plan causal gates; this product cannot enter strict donor search.
pub(crate) fn propose_unqualified(
    p: &ObservedCommandPlan,
    edits: &[ProcessEdit],
    policy: &EditPolicy,
) -> Result<EditedPlan, OptimizationFailure> {
    apply_inner(p, edits, policy, false)
}
fn apply_inner(
    p: &ObservedCommandPlan,
    edits: &[ProcessEdit],
    policy: &EditPolicy,
    require_causal_admission: bool,
) -> Result<EditedPlan, OptimizationFailure> {
    policy.validate()?;
    p.validate(&p.options.limits)?;
    if edits.len() > policy.max_edits {
        return Err(fail("edit_budget", "Too many process edits."));
    }
    if !edits.is_empty()
        && (require_causal_admission
            || edits
                .iter()
                .any(|e| matches!(e, ProcessEdit::DwellAfter { .. })))
    {
        causal_gate(p)?;
    }
    let before = nominal_identity(p)?;
    if edits.is_empty() {
        return Ok(EditedPlan {
            baseline_sha256: p.sha256.clone(),
            plan: p.clone(),
            deltas: vec![],
            nominal_sha256: before,
        });
    }
    let mut replacements = BTreeMap::new();
    let mut additions = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut deltas = vec![];
    let lines: Vec<_> = p.source_text.split_inclusive('\n').collect();
    for edit in edits {
        let n = edit.line();
        if n == 0 || n > lines.len() || !seen.insert(n) {
            return Err(fail(
                "invalid_edit",
                "One edit per existing source line is required.",
            ));
        }
        let event = p
            .events
            .iter()
            .find(|e| e.source_line == Some(n))
            .ok_or_else(|| fail("invalid_edit", "Edit line has no donor event."))?;
        if let ProcessEdit::DwellAfter { seconds, .. } = edit {
            if !policy.dwell_s.admits(*seconds) || *seconds <= 0. {
                return Err(fail(
                    "process_bound",
                    "Positive dwell outside declared bound.",
                ));
            }
            dwell_safe(p, event, policy)?;
            additions.insert(n, format!("G4 S{seconds}\n"));
            deltas.push(SettingsDelta {
                source_line: n,
                control: "dwell".into(),
                before: 0.,
                after: *seconds,
                unit: "s".into(),
                restored_at_line: None,
            });
            continue;
        }
        let (cmd, mut args, comment) = fields(lines[n - 1])?;
        let (control, key, value, unit, range, valid, channel) = match edit {
            ProcessEdit::Feed { mm_s, .. } => (
                "feed",
                "F",
                *mm_s * 60.,
                "mm/s",
                policy.feed_mm_s,
                matches!(cmd.as_str(), "G0" | "G1")
                    && args
                        .keys()
                        .all(|k| matches!(k.as_str(), "X" | "Y" | "Z" | "E" | "F")),
                None,
            ),
            ProcessEdit::Acceleration { mm_s2, .. } => (
                "acceleration",
                "S",
                *mm_s2,
                "mm/s2",
                policy.acceleration_mm_s2,
                cmd == "M204" && args.len() == 1,
                None,
            ),
            ProcessEdit::Fan { fraction, .. } => (
                "fan",
                "S",
                *fraction * 255.,
                "fraction",
                policy.fan_fraction,
                cmd == "M106" && args.keys().all(|k| k == "P" || k == "S"),
                Some(args.get("P").copied().unwrap_or(0.)),
            ),
            ProcessEdit::NozzleTemperature { celsius, .. } => (
                "nozzle_temperature",
                "S",
                *celsius,
                "C",
                policy.nozzle_c,
                cmd == "M104" && args.keys().all(|k| k == "S" || k == "T"),
                args.get("T").copied().or(event.tool.map(|v| v as f64)),
            ),
            ProcessEdit::DwellAfter { .. } => unreachable!(),
        };
        let scale = if key == "F" {
            60.
        } else if control == "fan" {
            255.
        } else {
            1.
        };
        let old = args.get(key).copied().ok_or_else(|| {
            fail(
                "unsupported_edit",
                "Control must have an explicit original value.",
            )
        })?;
        if !valid || !range.admits(value / scale) || !range.admits(old / scale) {
            return Err(fail(
                "process_bound",
                "Unsupported command or original/new control outside the declared bounds.",
            ));
        }
        let restore = restoration(p, n, control, channel).ok_or_else(|| {
            fail(
                "unbounded_modal_edit",
                "A later unchanged donor control must restore the final modal state.",
            )
        })?;
        if edits.iter().any(|x| x.line() == restore) {
            return Err(fail(
                "edited_restoration",
                "Restoring control cannot itself be edited.",
            ));
        }
        if value == old {
            continue;
        }
        args.insert(key.into(), value);
        let mut out = cmd;
        for (k, v) in args {
            out.push_str(&format!(" {k}{v}"));
        }
        if !comment.trim().is_empty() {
            out.push_str(" ;");
            out.push_str(comment.trim_end());
        }
        out.push('\n');
        replacements.insert(n, out);
        deltas.push(SettingsDelta {
            source_line: n,
            control: control.into(),
            before: old / scale,
            after: value / scale,
            unit: unit.into(),
            restored_at_line: Some(restore),
        });
    }
    let mut text = String::new();
    for (i, line) in lines.iter().enumerate() {
        text.push_str(
            replacements
                .get(&(i + 1))
                .map(String::as_str)
                .unwrap_or(line),
        );
        if let Some(insert) = additions.get(&(i + 1)) {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(insert);
        }
        if text.len() as u64 > p.options.limits.max_input_bytes {
            return Err(fail("byte_budget", "Edited bytes exceed import budget."));
        }
    }
    let plan = deposition::import_reader(text.as_bytes(), &p.options)?
        .with_features(p.features.clone())?;
    if require_causal_admission {
        causal_gate(&plan)?;
    }
    if nominal_identity(&plan)? != before {
        return Err(fail(
            "nominal_change",
            "Final-byte reparse changed geometry, ordering, volume or features.",
        ));
    }
    deltas.sort_by_key(|d| d.source_line);
    Ok(EditedPlan {
        baseline_sha256: p.sha256.clone(),
        plan,
        deltas,
        nominal_sha256: before,
    })
}

/// Repeated for baseline, screens and final confirmations; command flow is an
/// accounting constraint, not an assertion of physically delivered flow.
pub fn process_gate(
    p: &ObservedCommandPlan,
    policy: &EditPolicy,
) -> Result<(), OptimizationFailure> {
    policy.validate()?;
    causal_gate(p)?;
    process_bounds(p, policy)
}
/// Numeric command bounds, without claiming resolution of causal/shape scope.
/// Source-bound draft evaluation records this separately from causal admission.
pub(crate) fn process_bounds(
    p: &ObservedCommandPlan,
    policy: &EditPolicy,
) -> Result<(), OptimizationFailure> {
    policy.validate()?;
    p.validate(&p.options.limits)?;
    for e in &p.events {
        match &e.kind {
            EventKind::State {
                command,
                parameters,
                ..
            } if command == "M204" => {
                if parameters
                    .get("S")
                    .is_none_or(|v| !policy.acceleration_mm_s2.admits(*v))
                {
                    return Err(fail(
                        "acceleration_bound",
                        "Final acceleration outside policy.",
                    ));
                }
            }
            EventKind::Fan { fraction, .. } if !policy.fan_fraction.admits(*fraction) => {
                return Err(fail("fan_bound", "Final fan outside policy."));
            }
            EventKind::Temperature {
                heater, target_c, ..
            } if heater == "nozzle" && !policy.nozzle_c.admits(*target_c) => {
                return Err(fail(
                    "temperature_bound",
                    "Final nozzle target outside policy.",
                ));
            }
            _ => {}
        }

        if !e.spans.is_empty() {
            let feed = e
                .feed_mm_s
                .ok_or_else(|| fail("unknown_feed", "Motion feed is unknown."))?;
            if !policy.feed_mm_s.admits(feed) {
                return Err(fail(
                    "feed_bound",
                    format!("{} exceeds declared feed range.", e.id),
                ));
            }
            for s in &e.spans {
                if let Some(v) = s.volumes.deposited_command_mm3.filter(|v| *v > 0.) {
                    let length = s
                        .start
                        .0
                        .iter()
                        .zip(s.end.0)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum::<f64>()
                        .sqrt();
                    if length <= 0. || v * feed / length > policy.max_commanded_flow_mm3_s {
                        return Err(fail(
                            "flow_bound",
                            format!("{} exceeds declared commanded flow.", e.id),
                        ));
                    }
                }
            }
        }
        if let Timing::Dwell { seconds } = e.timing {
            if !policy.dwell_s.admits(seconds) {
                return Err(fail("dwell_bound", "Dwell outside policy."));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Feed,
    Acceleration,
    Fan,
    NozzleTemperature,
    Dwell,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Coordinate {
    pub line: usize,
    pub control: Control,
    pub samples: usize,
}
/// Deterministic coordinate search proposals over caller-declared bounds. Every
/// endpoint is included; invalid/unsafe generated candidates are retained later
/// by search(), rather than silently removing them from the denominator.
pub fn coordinate_candidates(
    policy: &EditPolicy,
    coordinates: &[Coordinate],
    max_candidates: usize,
) -> Result<Vec<Vec<ProcessEdit>>, OptimizationFailure> {
    policy.validate()?;
    let total = coordinates
        .iter()
        .try_fold(1usize, |n, c| n.checked_add(c.samples))
        .ok_or_else(|| fail("candidate_budget", "Coordinate sample count overflow."))?;
    if total > max_candidates || coordinates.iter().any(|c| c.samples < 2 || c.line == 0) {
        return Err(fail(
            "candidate_budget",
            "Coordinates need at least two samples and must fit the baseline-inclusive budget.",
        ));
    }
    let mut out = Vec::with_capacity(total - 1);
    for c in coordinates {
        let r = match c.control {
            Control::Feed => policy.feed_mm_s,
            Control::Acceleration => policy.acceleration_mm_s2,
            Control::Fan => policy.fan_fraction,
            Control::NozzleTemperature => policy.nozzle_c,
            Control::Dwell => policy.dwell_s,
        };
        for i in 0..c.samples {
            let fraction = i as f64 / (c.samples - 1) as f64;
            let v = if i == 0 {
                r.min
            } else if i + 1 == c.samples {
                r.max
            } else {
                r.min * (1. - fraction) + r.max * fraction
            };
            let edit = match c.control {
                Control::Feed => ProcessEdit::Feed {
                    line: c.line,
                    mm_s: v,
                },
                Control::Acceleration => ProcessEdit::Acceleration {
                    line: c.line,
                    mm_s2: v,
                },
                Control::Fan => ProcessEdit::Fan {
                    line: c.line,
                    fraction: v,
                },
                Control::NozzleTemperature => ProcessEdit::NozzleTemperature {
                    line: c.line,
                    celsius: v,
                },
                Control::Dwell => ProcessEdit::DwellAfter {
                    line: c.line,
                    seconds: v,
                },
            };
            out.push(vec![edit]);
        }
    }
    Ok(out)
}
