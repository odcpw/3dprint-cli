//! Independent re-opening of emitted G17/G3. Uses no emitter or FS02 parser for
//! the curve: the circle extrema and points are computed directly from words.
use super::*;
use crate::deposition::{EventKind, PointMm, Timing};
use serde_json::{Value, json};
use std::f64::consts::PI;

pub(super) fn reopen(
    plan: &ExecutionPlan,
    start: PointMm,
    plane_index: usize,
    index: usize,
    plane: &str,
    raw: &str,
    limits: &crate::deposition::Limits,
) -> Result<(PointMm, Value), LoweringFailure> {
    let declared = plan
        .terminal_lift
        .as_ref()
        .ok_or_else(|| fail("terminal_lift_order", "Unexpected terminal lift."))?;
    let e = &plan.events[index];
    let (g17, plane_args) = super::audit::parse(plane)?;
    let (g3, args) = super::audit::parse(raw)?;
    let reject = |ok: bool, code: &str, message: &str| -> Result<(), LoweringFailure> {
        if ok { Ok(()) } else { Err(fail(code, message)) }
    };
    reject(
        index == plane_index + 1
            && plan.origins[plane_index].phase == Phase::Lift
            && plan.origins[plane_index].reference_line == Some(5407)
            && plan.origins[index].reference_line == Some(5408)
            && plane_index > 0
            && plan.origins[plane_index - 1].phase == Phase::Retract,
        "terminal_lift_order",
        "Terminal lift must be G17 then arc after the stationary remainder.",
    )?;
    reject(
        g17 == "G17" && plane_args.is_empty(),
        "terminal_lift_plane",
        "Expected an explicit unmodified XY plane command.",
    )?;
    reject(
        g3 == "G3"
            && args.len() == 5
            && ['Z', 'I', 'J', 'P', 'F']
                .iter()
                .all(|k| args.contains_key(k)),
        "terminal_lift_command",
        "Expected explicit terminal G3 Z/I/J/P/F without XY, E or extra words.",
    )?;
    let nominal = plan
        .events
        .iter()
        .find(|e| e.id == declared.final_deposition_event)
        .and_then(|e| e.spans.last())
        .ok_or_else(|| fail("terminal_lift_frame", "Final nominal deposition is absent."))?
        .end
        .0[2];
    let nominal = format!("{nominal:.6}")
        .parse::<f64>()
        .map_err(|_| fail("terminal_lift_frame", "Invalid nominal Z."))?;
    let policy = plan
        .options
        .operating_policy
        .as_ref()
        .ok_or_else(|| fail("terminal_lift_profile", "No bound operating policy."))?;
    // Only profile decoding is shared; the command and curve arithmetic below
    // is independent of lift::generate and of its declared endpoints/spans.
    let rule = super::lift::rule(policy, &plan.machine, limits)?;
    reject(
        start.0.iter().all(|n| n.is_finite())
            && start.0[2] == nominal
            && declared.already_lifted_mm == 0.
            && declared.nominal_z_mm == nominal,
        "terminal_lift_frame",
        "Prior lift/frame is not the nominal post-wipe native state.",
    )?;
    let h = rule.hop - (start.0[2] - nominal);
    let radius = h / (2. * PI * (3_f64.to_radians()).atan());
    let wanted_r = format!("{radius:.3}").parse::<f64>().unwrap();
    let wanted_z = format!("{:.3}", start.0[2] + h).parse::<f64>().unwrap();
    let wanted_f = format!("{:.3}", rule.feed * 60.).parse::<f64>().unwrap();
    reject(
        args[&'I'] == wanted_r && args[&'J'] == 0.,
        "terminal_lift_center",
        "Terminal spiral center differs from the source formula.",
    )?;
    reject(
        args[&'P'] == 1.,
        "terminal_lift_turns",
        "Only the declared P1 command is represented; firmware P semantics remain unknown.",
    )?;
    reject(
        args[&'F'] == wanted_f,
        "terminal_lift_feed",
        "Requested terminal feed changed; do not silently cap the source command.",
    )?;
    reject(
        args[&'Z'] == wanted_z,
        "terminal_lift_z",
        "Terminal endpoint does not use the rounded source increment.",
    )?;
    let r = args[&'I'];
    let end = PointMm([start.0[0], start.0[1], args[&'Z']]);
    let center = [start.0[0] + r, start.0[1]];
    let minimum = [center[0] - r, center[1] - r, start.0[2]];
    let maximum = [center[0] + r, center[1] + r, end.0[2]];
    let bounds = plan.machine.motion_bounds();
    reject(
        (0..3).all(|a| minimum[a] >= bounds.min.0[a] && maximum[a] <= bounds.max.0[a]),
        "out_of_bounds",
        "Full reopened spiral circle exceeds captured motion limits.",
    )?;
    let n = e.spans.len();
    reject(
        n >= 4 && n == declared.nominal_subdivisions && n % 4 == 0,
        "terminal_lift_spans",
        "Missing nominal lift subdivisions.",
    )?;
    let chord_error = r * (1. - (PI / n as f64).cos());
    reject(
        chord_error <= super::lift::CHORD_ERROR_MM
            && declared.chord_error_bound_mm == super::lift::CHORD_ERROR_MM,
        "terminal_lift_spans",
        "Nominal chord error bound changed or exceeded.",
    )?;
    let mut previous = start;
    for (i, span) in e.spans.iter().enumerate() {
        let t = (i + 1) as f64 / n as f64;
        let angle = PI + 2. * PI * t;
        let next = if i + 1 == n {
            end
        } else {
            PointMm([
                center[0] + r * angle.cos(),
                center[1] + r * angle.sin(),
                start.0[2] + (end.0[2] - start.0[2]) * t,
            ])
        };
        reject(
            (0..3).all(|a| {
                near(span.start.0[a], previous.0[a], 1e-10) && near(span.end.0[a], next.0[a], 1e-10)
            }) && span.memberships.is_empty()
                && span.volumes.desired_mm3 == Some(0.)
                && span.volumes.commanded_mm3 == Some(0.)
                && span.volumes.deposited_command_mm3 == Some(0.),
            "terminal_lift_spans",
            "Nominal spiral chord geometry/material differs from reopened commands.",
        )?;
        previous = next;
    }
    let frame = plan
        .events
        .iter()
        .find(|p| p.id == declared.frame_event)
        .ok_or_else(|| fail("terminal_lift_frame", "Missing frame origin."))?;
    reject(
        (0..3).all(|a| near(start.0[a], declared.start_mm.0[a], 1e-10))
            && declared.end_mm == end
            && e.object_id == frame.object_id
            && e.feed_mm_s == Some(args[&'F'] / 60.)
            && e.kind == EventKind::Motion
            && e.timing == (Timing::Motion { duration_s: None })
            && e.execution_uncertain
            && e.volumes.desired_mm3 == Some(0.)
            && e.volumes.commanded_mm3 == Some(0.)
            && e.volumes.deposited_command_mm3 == Some(0.)
            && e.volumes.simulated_delivered_mm3.is_none(),
        "terminal_lift_state",
        "Spiral lost its frame/object, zero-material accounting or uncertain timing.",
    )?;
    let length = (2. * PI * r).hypot(end.0[2] - start.0[2]);
    let requested = args[&'F'] / 60.;
    let z_component = requested * (end.0[2] - start.0[2]) / length;
    Ok((
        end,
        json!({"state":"source_rule_conformant","scope":"Emitted command derivation and nominal circle only; not firmware execution parity",
        "plane_event":plan.events[plane_index].id,"arc_event":e.id,"source":declared.source,
        "post_wipe_mm":start,"nominal_z_mm":nominal,"already_lifted_mm":0.,"configured_hop_mm":rule.hop,
        "end_mm":end,"actual_rounded_increment_mm":end.0[2]-start.0[2],"radius_mm":r,"center_xy_mm":center,
        "circle_min_mm":minimum,"circle_max_mm":maximum,"nominal_subdivisions":n,"chord_error_mm":chord_error,
        "nominal_chord_bound_mm":super::lift::CHORD_ERROR_MM,"nominal_helix_length_mm":length,
        "requested_feed_mm_s":requested,"ideal_z_component_mm_s":z_component,"captured_max_z_feed_mm_s":plan.machine.max_z_feed_mm_s(),
        "feed_state":if z_component>plan.machine.max_z_feed_mm_s(){"unresolved_execution_feed_limit"}else{"unqualified_firmware_execution"},
        "executed_feed_mm_s":null,"duration_s":null,"desired_mm3":0.,"commanded_mm3":0.,"deposited_command_mm3":0.,
        "firmware_scope":"P handling, arc segmentation, acceleration and enforcement unknown; nominal chords are not firmware segments. FS07 swept-head clearance remains separate future work."}),
    ))
}
