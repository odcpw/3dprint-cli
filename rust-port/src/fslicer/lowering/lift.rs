//! Independently implemented terminal-spiral rule from the archived QIDI release
//! source. Nominal chords describe our command interpretation, not firmware
//! segmentation, timing, homing, clearance or installed-build equivalence.
use super::*;
use crate::deposition::{
    Event, EventKind, ExtrusionRole, GeometryStatus, LocalProfile, MotionSpan, PointMm, Timing,
    Volumes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    f64::consts::{PI, TAU},
};

/// Numerical display/analysis approximation only, not a manufacturing tolerance.
pub(super) const CHORD_ERROR_MM: f64 = 0.001;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalLift {
    pub frame_event: String,
    pub final_deposition_event: String,
    pub start_mm: PointMm,
    pub nominal_z_mm: f64,
    /// Established by deposition at nominal Z followed only by planar wipe and
    /// stationary retraction. This is command state, not a homing assertion.
    pub already_lifted_mm: f64,
    pub configured_hop_mm: f64,
    pub end_mm: PointMm,
    pub radius_unrounded_mm: f64,
    pub radius_mm: f64,
    pub requested_feed_mm_s: f64,
    pub chord_error_bound_mm: f64,
    pub nominal_subdivisions: usize,
    pub source: Value,
}

pub(super) struct Rule {
    pub hop: f64,
    pub above: f64,
    pub below: f64,
    pub feed: f64,
    pub source: Value,
}

pub(super) fn rule(
    p: &OperatingPolicy,
    m: &MachineProfile,
    l: &Limits,
) -> Result<Rule, LoweringFailure> {
    if p.machine.profile.sha256
        != "ca0a7633d4c8a606e94f769751996d9c0e788ab4945124ba15a77bfec77f8f37"
        || p.process.profile.sha256
            != "6eb86dbfe027b1bfbb78f2227ad308748ced6850fcf3fb6f1fd69ab67a5fe7db"
        || p.material.profile.sha256
            != "5ffce880a0febc4c6628a848f7fd580a28f76727adeb302119607215e3c91bc9"
        || p.snapshot_sha256 != m.snapshot_sha256
    {
        return Err(fail(
            "unsupported_terminal_lift",
            "Terminal spiral requires the exact retained Q2 machine/process/material profiles.",
        ));
    }
    let effective = super::park::effective(l)?;
    let v = &effective["values"];
    let number = |pointer: &str| {
        v.pointer(pointer)
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|n| n.is_finite())
            .ok_or_else(|| {
                fail(
                    "terminal_lift_profile",
                    format!("Missing finite retained {pointer}."),
                )
            })
    };
    let hop = number("/z_hop/0")?;
    let above = number("/retract_lift_above/0")?;
    let below = number("/retract_lift_below/0")?;
    let z_feed = number("/travel_speed_z/0")?;
    let feed = if z_feed == 0. {
        number("/travel_speed/0")?
    } else {
        z_feed
    };
    if hop != 0.4
        || above != 0.
        || below != 255.
        || z_feed != 0.
        || feed != 500.
        || v.pointer("/z_hop_types/0").and_then(Value::as_str) != Some("Auto Lift")
        || v.pointer("/filament_z_hop/0").and_then(Value::as_str) != Some("nil")
        || v.pointer("/filament_z_hop_types/0").and_then(Value::as_str) != Some("nil")
        || v["use_relative_e_distances"] != "1"
        || v["use_firmware_retraction"] != "0"
    {
        return Err(fail(
            "terminal_lift_profile",
            "Retained terminal lift inputs differ; no override/default is invented.",
        ));
    }
    Ok(Rule {
        hop,
        above,
        below,
        feed,
        source: json!({
            "rule":"qidi_terminal_spiral_command/v1","selection":"Explicit terminal SpiralLift, not the ordinary Auto Lift branch",
            "machine":p.machine,"process":p.process,"material":p.material,
            "snapshot_sha256":m.snapshot_sha256,"effective_settings_sha256":machine::Q2_REFERENCE_PROFILE_SHA256,
            "reference_sha256":m.reference_sha256,"reference_lines":[5407,5408],
            "fields":{"/z_hop/0":hop,"/retract_lift_above/0":above,"/retract_lift_below/0":below,
                "/travel_speed_z/0":z_feed,"/travel_speed/0":feed,"/filament_z_hop/0":"nil","/filament_z_hop_types/0":"nil"},
            "release_commit":"c58fdc56629005395a672cb4e8713018a087df1b",
            "source_sha256":{"GCode.cpp":"0aa5dfdebd296f40e31263db63dc7dd1ba12e7654610d4077d259116eb32de4d",
                "GCodeWriter.cpp":"92e2d17867966f82b273d6d32d4403658e36b16355bc7e9c4730815ba10ebd1f",
                "GCodeWriter.hpp":"4f624142d859265c29aaafd193f496770e10914b4e1d4cd76b9f0e39138dec3d",
                "PrintConfig.cpp":"6c2e02b80d25e06e7863a0a87e55ea97d4dbb9d5d18a16c8be136a3475ea477d"},
        "scope":"Source-derived command rule only within the inclusive lift interval. Outside that interval the source omits the lift, while this native adapter refuses PathBackedWipe preparation. No copied donor code, installed-build equivalence or firmware execution qualification."
        }),
    })
}

fn rounded(n: f64, digits: usize) -> Result<f64, LoweringFailure> {
    if !n.is_finite() {
        return Err(fail(
            "terminal_lift_frame",
            "Nonfinite terminal coordinate.",
        ));
    }
    format!("{n:.digits$}")
        .parse()
        .map_err(|_| fail("terminal_lift_frame", "Invalid rounded coordinate."))
}
fn zero() -> Volumes {
    Volumes {
        desired_mm3: Some(0.),
        commanded_mm3: Some(0.),
        deposited_command_mm3: Some(0.),
        simulated_delivered_mm3: None,
    }
}

pub(super) fn generate(
    events: &[Event],
    origins: &[CommandOrigin],
    p: &OperatingPolicy,
    m: &MachineProfile,
    l: &Limits,
) -> Result<(TerminalLift, Vec<(Event, CommandOrigin)>), LoweringFailure> {
    let r = rule(p, m, l)?;
    if events.len().checked_add(2).is_none_or(|n| n > l.max_events) {
        return Err(fail(
            "budget_exceeded",
            "Terminal lift exceeds remaining event budget.",
        ));
    }
    let last = origins
        .iter()
        .rposition(|o| o.phase == Phase::Deposition)
        .ok_or_else(|| {
            fail(
                "terminal_lift_frame",
                "Missing final native deposition frame.",
            )
        })?;
    let deposition = &events[last];
    let nominal = deposition
        .spans
        .last()
        .ok_or_else(|| fail("terminal_lift_frame", "Final deposition has no geometry."))?
        .end;
    if deposition.geometry_status != GeometryStatus::Known
        || !nominal.0.iter().all(|n| n.is_finite())
    {
        return Err(fail(
            "terminal_lift_frame",
            "Final native frame is unresolved or nonfinite.",
        ));
    }
    let mut point = nominal;
    let mut frame = last;
    let mut retracted = false;
    for i in last + 1..events.len() {
        let e = &events[i];
        if i == last + 1
            && origins[i].phase == Phase::ObjectBoundary
            && e.object_id == deposition.object_id
            && e.spans.is_empty()
            && e.volumes.commanded_mm3 == Some(0.)
            && e.raw_command
                .as_deref()
                .is_some_and(|raw| raw.starts_with("EXCLUDE_OBJECT_END NAME="))
        {
            // Ordered zero-motion END precedes terminal wipe; it cannot change
            // the established native frame or the outstanding extrusion.
            continue;
        }
        if origins[i].phase == Phase::Wipe
            && !retracted
            && e.geometry_status == GeometryStatus::Known
            && e.object_id == deposition.object_id
            && e.spans.len() == 1
            && (0..3).all(|a| near(e.spans[0].start.0[a], point.0[a], 1e-10))
            && e.spans[0].end.0[2] == nominal.0[2]
        {
            point = e.spans[0].end;
            frame = i;
        } else if origins[i].phase == Phase::Retract
            && i + 1 == events.len()
            && e.spans.is_empty()
            && e.volumes.commanded_mm3.is_some_and(|v| v < 0.)
        {
            retracted = true;
        } else {
            return Err(fail(
                "terminal_lift_frame",
                "Terminal frame must be final planar native wipe followed by stationary remainder; prior lifted state cannot be guessed.",
            ));
        }
    }
    if !retracted {
        return Err(fail(
            "terminal_lift_frame",
            "Terminal spiral requires a preceding stationary retraction.",
        ));
    }
    if point.0[2] < r.above || point.0[2] > r.below {
        return Err(fail(
            "unsupported_terminal_lift",
            "Final Z is outside the retained inclusive lift interval. The source emits no lift there; this native adapter currently refuses PathBackedWipe preparation outside that scope.",
        ));
    }
    let start = PointMm([
        rounded(point.0[0], 6)?,
        rounded(point.0[1], 6)?,
        rounded(point.0[2], 6)?,
    ]);
    let nominal_z = rounded(nominal.0[2], 6)?;
    let already = start.0[2] - nominal_z;
    if already != 0. {
        return Err(fail(
            "terminal_lift_frame",
            "Native terminal already-lifted state is not established as zero.",
        ));
    }
    let h = r.hop - already;
    let raw_radius = h / (TAU * (3. * PI / 180.).atan());
    let radius = rounded(raw_radius, 3)?;
    let end = PointMm([start.0[0], start.0[1], rounded(start.0[2] + h, 3)?]);
    let bounds = m.motion_bounds();
    let minimum = [start.0[0], start.0[1] - radius, start.0[2]];
    let maximum = [start.0[0] + 2. * radius, start.0[1] + radius, end.0[2]];
    if radius <= 0.
        || end.0[2] <= start.0[2]
        || (0..3).any(|a| {
            !minimum[a].is_finite()
                || !maximum[a].is_finite()
                || minimum[a] < bounds.min.0[a]
                || maximum[a] > bounds.max.0[a]
        })
    {
        return Err(fail(
            "out_of_bounds",
            "Full terminal circle, not just its endpoint, exceeds captured motion bounds.",
        ));
    }
    let pieces = (PI / (1. - CHORD_ERROR_MM / radius).acos()).ceil();
    if !pieces.is_finite() || pieces < 4. || pieces > l.max_spans as f64 {
        return Err(fail(
            "budget_exceeded",
            "Terminal nominal chord subdivision exceeds span budget.",
        ));
    }
    let pieces = (pieces as usize)
        .checked_add(3)
        .map(|n| n / 4 * 4)
        .ok_or_else(|| fail("budget_exceeded", "Terminal subdivision overflow."))?;
    let used = events
        .iter()
        .try_fold(0usize, |sum, e| sum.checked_add(e.spans.len()))
        .ok_or_else(|| fail("budget_exceeded", "Execution span count overflow."))?;
    if used.checked_add(pieces).is_none_or(|n| n > l.max_spans) {
        return Err(fail(
            "budget_exceeded",
            "Terminal lift exceeds remaining span budget.",
        ));
    }
    let command = format!(
        "G3 Z{:.3} I{radius:.3} J0.000 P1 F{:.3}",
        end.0[2],
        r.feed * 60.
    );
    if command.len() > l.max_line_bytes || command.len() as u64 + 4 > l.max_input_bytes {
        return Err(fail(
            "budget_exceeded",
            "Terminal arc command exceeds byte budget.",
        ));
    }
    let mut e = events[frame].clone();
    e.id.clear();
    e.source_line = None;
    e.object_id = deposition.object_id.clone();
    e.extrusion_role = ExtrusionRole::Auxiliary;
    e.donor_role = None;
    e.profile = LocalProfile::default();
    e.volumes = zero();
    e.spans.clear();
    e.feed_mm_s = None;
    e.execution_uncertain = true;
    e.diagnostics=vec!["Terminal nominal command frame is conditional on unresolved startup. Arc/P handling, segmentation, timing, feed enforcement and FS07 swept-head clearance remain unqualified; chords are not firmware segments.".into()];
    e.kind = EventKind::State {
        command: "G17".into(),
        parameters: BTreeMap::new(),
        raw_arguments: String::new(),
    };
    e.raw_command = Some("G17".into());
    e.timing = Timing::OrderedState;
    e.geometry_status = GeometryStatus::NotApplicable;
    let mut o = origins[frame].clone();
    o.phase = Phase::Lift;
    o.reference_line = Some(5407);
    let plane = (e.clone(), o.clone());
    e.kind = EventKind::Motion;
    e.timing = Timing::Motion { duration_s: None };
    e.geometry_status = GeometryStatus::Known;
    e.raw_command = Some(command);
    e.feed_mm_s = Some(r.feed);
    let mut previous = start;
    for n in 1..=pieces {
        let t = n as f64 / pieces as f64;
        let next = if n == pieces {
            end
        } else {
            PointMm([
                start.0[0] + radius * (1. - (TAU * t).cos()),
                start.0[1] - radius * (TAU * t).sin(),
                start.0[2] + (end.0[2] - start.0[2]) * t,
            ])
        };
        e.spans.push(MotionSpan {
            start: previous,
            end: next,
            volumes: zero(),
            memberships: Vec::new(),
        });
        previous = next;
    }
    o.reference_line = Some(5408);
    Ok((
        TerminalLift {
            frame_event: events[frame].id.clone(),
            final_deposition_event: deposition.id.clone(),
            start_mm: start,
            nominal_z_mm: nominal_z,
            already_lifted_mm: already,
            configured_hop_mm: r.hop,
            end_mm: end,
            radius_unrounded_mm: raw_radius,
            radius_mm: radius,
            requested_feed_mm_s: r.feed,
            chord_error_bound_mm: CHORD_ERROR_MM,
            nominal_subdivisions: pieces,
            source: r.source,
        },
        vec![plane, (e, o)],
    ))
}
