//! Source-rule checks are computed, never supplied by a caller. Their scope is
//! nominal emitted commands; they cannot qualify firmware or physical outcomes.
use super::*;
use crate::deposition::{
    CrossSection, Event, EventKind, FeatureMembership, PointMm, ScheduleSource,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn check(ok: bool, code: &str, message: &str) -> Result<(), LoweringFailure> {
    if ok { Ok(()) } else { Err(fail(code, message)) }
}
fn point(a: PointMm, b: PointMm) -> bool {
    (0..3).all(|i| near(a.0[i], b.0[i], 0.0000011))
}
fn delta(e: &Event, area: f64) -> f64 {
    e.volumes.commanded_mm3.unwrap_or(0.) / area
}
fn history_closed(plan: &ExecutionPlan, history: &[usize]) -> bool {
    if history.len() < 3 {
        return false;
    }
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    let o = &plan.origins[history[0]];
    let p = &intent.paths[o.native_path.as_ref().unwrap()];
    p.points.len() == history.len() + 1
        && p.points.first() == p.points.last()
        && history.iter().enumerate().all(|(span, &i)| {
            plan.origins[i].native_path == o.native_path
                && plan.origins[i].native_span == Some(span)
        })
}

// Separate verification from the clipping constructor: consume the
// emitted wipe by projecting each command onto a previous deposited segment,
// checking order, arclength, attribution and fractional membership coverage.
fn check_wipe(
    plan: &ExecutionPlan,
    observed: &[Event],
    indices: &[usize],
    history: &[usize],
    policy: &WipePolicy,
    length: f64,
) -> Result<(f64, f64, bool, Value), LoweringFailure> {
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    let full = history
        .iter()
        .map(|&i| {
            let o = &plan.origins[i];
            let path = &intent.paths[o.native_path.as_ref().unwrap()];
            let span = o.native_span.unwrap();
            distance(path.points[span], path.points[span + 1])
        })
        .sum::<f64>();
    let target = full.min(policy.distance_mm);
    if target == 0. {
        check(
            indices.is_empty(),
            "wipe_conformance",
            "Wipe has no preceding deposited path.",
        )?;
        return Ok((
            0.,
            0.,
            false,
            json!({"state":"not_applicable","cap_applied":false}),
        ));
    }
    let mut planned_feed = 0_f64;
    for &i in history {
        let path = &intent.paths[plan.origins[i].native_path.as_ref().unwrap()];
        planned_feed = planned_feed.max(super::contact::feed(
            &plan.options,
            path,
            plan.material_process.as_ref(),
        )?);
    }
    let cap = plan
        .options
        .operating_policy
        .as_ref()
        .unwrap()
        .retraction
        .retract_feed_mm_s
        * target
        / (length * policy.distributed_fraction);
    let capped = planned_feed > cap;
    let mut feeds = Vec::new();
    let mut remaining = target;
    let mut consumed = 0usize;
    let forward = history_closed(plan, history);
    for offset in 0..history.len() {
        let prior = history[if forward {
            offset
        } else {
            history.len() - 1 - offset
        }];
        if remaining <= 1e-12 {
            break;
        }
        let &index = indices
            .get(consumed)
            .ok_or_else(|| fail("wipe_conformance", "Missing path-backed wipe subspan."))?;
        let o = &plan.origins[prior];
        let w = &plan.origins[index];
        let path = &intent.paths[o.native_path.as_ref().unwrap()];
        let s = o.native_span.unwrap();
        let (a, b) = if forward {
            (path.points[s + 1], path.points[s])
        } else {
            (path.points[s], path.points[s + 1])
        };
        let available = distance(a, b);
        let clipped = remaining.min(available);
        let end = PointMm(std::array::from_fn(|axis| {
            b.0[axis] - (b.0[axis] - a.0[axis]) * clipped / available
        }));
        let actual = &observed[index];
        let span = &actual.spans[0];
        check(
            w.native_path == o.native_path
                && w.native_span == o.native_span
                && actual.object_id == observed[prior].object_id
                && actual.profile == observed[prior].profile
                && point(span.start, b)
                && point(span.end, end),
            "wipe_conformance",
            "Wipe does not follow the closed ring forward or the open path backward.",
        )?;
        let mut memberships = Vec::new();
        for m in &path.memberships[s] {
            let lo = m.start_fraction.max(if forward {
                0.
            } else {
                1. - clipped / available
            });
            let hi = m
                .end_fraction
                .min(if forward { clipped / available } else { 1. });
            if hi > lo {
                memberships.push(FeatureMembership {
                    feature_id: m.feature_id.clone(),
                    start_fraction: if forward {
                        lo * available / clipped
                    } else {
                        (1. - hi) * available / clipped
                    },
                    end_fraction: if forward {
                        hi * available / clipped
                    } else {
                        (1. - lo) * available / clipped
                    },
                });
            }
        }
        check(
            memberships.len() == span.memberships.len()
                && memberships.iter().zip(&span.memberships).all(|(a, b)| {
                    a.feature_id == b.feature_id
                        && near(a.start_fraction, b.start_fraction, 1e-10)
                        && near(a.end_fraction, b.end_fraction, 1e-10)
                }),
            "wipe_mapping",
            "Wipe subspan lost or shifted source feature membership.",
        )?;
        check(
            near(
                delta(actual, plan.machine.filament_area_mm2()),
                -length * policy.distributed_fraction * clipped / target,
                1.01e-9,
            ) && actual.volumes.desired_mm3 == Some(0.)
                && actual.volumes.deposited_command_mm3 == Some(0.),
            "wipe_conformance",
            "Wipe actuator accounting differs from the bound split or invents model deposition.",
        )?;
        let feed = actual.feed_mm_s.unwrap();
        let expected_feed =
            super::contact::feed(&plan.options, path, plan.material_process.as_ref())?.min(cap);
        check(
            near(feed, expected_feed, 4e-8),
            "wipe_feed",
            "Wipe does not use planned pre-cooling feed capped by retract velocity.",
        )?;
        feeds.push(json!({"event":actual.id,"line":actual.source_line,"feed_mm_s":feed}));
        remaining -= clipped;
        consumed += 1;
    }
    check(
        consumed == indices.len() && remaining.abs() < 1e-12,
        "wipe_conformance",
        "Extra or incomplete wipe path.",
    )?;
    Ok((
        length * policy.distributed_fraction,
        full,
        forward,
        json!({
            "state":if capped {"declared_feed_cap_unresolved"} else {"source_rule_conformant"},
            "cap_applied":capped,"planned_pre_cooling_feed_mm_s":planned_feed,
            "native_retract_speed_cap_mm_s":cap,"observed":feeds,
            "scope":"The native filament-speed cap is retained conservatively. The bound donor terminal witness at line 5400 uses uncapped F12000; applying this cap is an unqualified operating difference, not donor equivalence."
        }),
    ))
}

fn terminal_retraction(
    plan: &ExecutionPlan,
    observed: &[Event],
    pending: &[usize],
    history: &[usize],
) -> Result<Value, LoweringFailure> {
    if plan.options.retraction_mode != RetractionMode::PathBackedWipe {
        check(
            pending.is_empty(),
            "retraction_conformance",
            "Trailing native controls lack a destination deposition.",
        )?;
        return Ok(json!({"state":"not_requested","outstanding_filament_mm":0.}));
    }
    let policy = plan.options.operating_policy.as_ref().unwrap();
    let r = &policy.retraction;
    let w = policy.wipe.as_ref().unwrap();
    let (&remainder, wipes) = pending.split_last().ok_or_else(|| {
        fail(
            "terminal_retraction",
            "Missing final wipe and stationary remainder.",
        )
    })?;
    check(
        plan.origins[remainder].phase == Phase::Retract
            && wipes.iter().all(|&i| plan.origins[i].phase == Phase::Wipe),
        "terminal_retraction",
        "Terminal sequence must be path-backed wipe then one remainder, without travel or recovery.",
    )?;
    let (moving, available, forward, feed) =
        check_wipe(plan, observed, wipes, history, w, r.length_mm)?;
    let capped = feed["cap_applied"] == true;
    let last = *history
        .last()
        .ok_or_else(|| fail("terminal_retraction", "Final deposited history is absent."))?;
    let origin = &plan.origins[remainder];
    let event = &observed[remainder];
    let area = plan.machine.filament_area_mm2();
    check(
        origin.native_path == plan.origins[last].native_path
            && origin.native_span == plan.origins[last].native_span
            && matches!(event.kind, EventKind::Extruder { .. })
            && near(delta(event, area), -(r.length_mm - moving), 2e-9)
            && event
                .feed_mm_s
                .is_some_and(|v| near(v, r.retract_feed_mm_s, 1e-8))
            && event.volumes.desired_mm3 == Some(0.)
            && event.volumes.deposited_command_mm3 == Some(0.),
        "terminal_retraction",
        "Terminal remainder lost its final span, bound feed or exact signed extrusion accounting.",
    )?;
    // Independent decimal command accounting: preceding travel pairs must
    // cancel; this is the only outstanding native retraction entering ending.
    let outstanding_units: i64 = pending
        .iter()
        .map(|&i| (-delta(&observed[i], area) * 1e9).round() as i64)
        .sum();
    check(
        outstanding_units == (r.length_mm * 1e9).round() as i64,
        "terminal_retraction",
        "Terminal wipe and remainder do not sum to the bound filament retraction.",
    )?;
    let reference_lines = [5400, 5401, 5402, 5403, 5404, 5406];
    let reference = plan
        .machine
        .reference_gcode
        .lines()
        .enumerate()
        .filter(|(i, _)| reference_lines.contains(&(i + 1)))
        .map(|(i, raw)| json!({"line":i+1,"command":raw}))
        .collect::<Vec<_>>();
    Ok(json!({
        "state":if available < w.distance_mm {"declared_short_history_unresolved"} else if capped {"declared_feed_cap_unresolved"} else {"source_rule_conformant"},
        "feed_cap_applied":capped,"feed":feed,
        "rule":"terminal_path_backed_retract/v1","history_mm":available,
        "wipe_direction":if forward {"closed_forward"} else {"open_backward"},
        "moving_retraction_mm":moving,"stationary_retraction_mm":-delta(event,area),
        "outstanding_filament_mm":outstanding_units as f64 / 1e9,
        "wipe_events":wipes.iter().map(|&i| &observed[i].id).collect::<Vec<_>>(),
        "remainder_event":event.id,"recovery":"none",
        "desired_mm3":0.,"deposited_command_mm3":0.,"commanded_mm3":-(outstanding_units as f64 / 1e9)*area,
        "effective_settings_sha256":w.effective_settings_sha256,"reference_sha256":w.reference_sha256,
        "reference":reference,"sources":{"machine":policy.machine,"process":policy.process,"material":policy.material},
        "scope":"Final native history and planned pre-cooling feed capped by retract speed. Does not reproduce donor coordinates, uncapped feed, acceleration or spiral lift. End-template extrusion is additional and separately retained; no automatic recovery or physical clearance qualification."
    }))
}

// Check reopened commands against the captured channel definitions and located
// reference, independently of the constructor and the imported fan events.
fn terminal_shutdown(
    plan: &ExecutionPlan,
    observed: &[Event],
) -> Result<(usize, Value), LoweringFailure> {
    let ending = plan
        .origins
        .iter()
        .position(|o| o.phase == Phase::Ending)
        .ok_or_else(|| fail("terminal_shutdown", "Missing end template."))?;
    let first = ending
        .checked_sub(2)
        .ok_or_else(|| fail("terminal_shutdown", "Missing terminal fan shutdown."))?;
    let last = plan
        .origins
        .iter()
        .rposition(|o| o.phase == Phase::Deposition)
        .ok_or_else(|| fail("terminal_shutdown", "Missing final deposition."))?;
    check(
        first > last,
        "terminal_shutdown",
        "Fan shutdown must follow final deposition.",
    )?;
    if plan.options.retraction_mode == RetractionMode::PathBackedWipe {
        check(
            first >= 3
                && plan.origins[first - 1].phase == Phase::Lift
                && plan.origins[first - 2].phase == Phase::Lift
                && plan.origins[first - 3].phase == Phase::Retract,
            "terminal_shutdown",
            "Fan shutdown must immediately follow terminal remainder, G17 and spiral lift.",
        )?;
    }
    let section = "gcode_macro M106";
    let body = plan.machine.capture["config"][section]["gcode"]
        .as_str()
        .ok_or_else(|| fail("fan_source_mismatch", "Captured M106 source is absent."))?;
    let locate = |s: &str| {
        body.lines()
            .position(|line| line.trim() == s)
            .map(|i| i + 1)
            .ok_or_else(|| fail("fan_source_mismatch", format!("Captured M106 lacks {s}.")))
    };
    let default = "{% set p = params.P|default(0)|int %}";
    let default_line = locate(default)?;
    let mut commands = Vec::new();
    for (offset, (line, channel, target, raw)) in [
        (5410, 0, "cooling_fan", "M106 S0"),
        (5411, 2, "auxiliary_cooling_fan", "M106 P2 S0"),
    ]
    .into_iter()
    .enumerate()
    {
        let index = first + offset;
        let e = &observed[index];
        let o = &plan.origins[index];
        let (command, args) = super::audit::parse(e.raw_command.as_deref().unwrap_or(""))?;
        check(
            o.phase == Phase::Cooling
                && o.reference_line == Some(line)
                && command == "M106"
                && args.len() == 2
                && args.get(&'P') == Some(&f64::from(channel))
                && args.get(&'S') == Some(&0.)
                && e.kind
                    == (EventKind::Fan {
                        channel,
                        fraction: 0.,
                    })
                && e.timing == crate::deposition::Timing::OrderedState
                && e.spans.is_empty()
                && e.volumes.desired_mm3 == Some(0.)
                && e.volumes.commanded_mm3 == Some(0.)
                && e.volumes.deposited_command_mm3 == Some(0.)
                && e.volumes.simulated_delivered_mm3.is_none(),
            "terminal_shutdown",
            "Expected ordered part/auxiliary fan-off commands immediately before ending, without motion or extrusion.",
        )?;
        check(
            plan.machine.reference_gcode.lines().nth(line - 1) == Some(raw),
            "terminal_shutdown",
            "Terminal reference command differs.",
        )?;
        let target_section = format!("fan_generic {target}");
        let condition =
            format!("{{% if p == {channel} and printer[\"{target_section}\"] is defined %}}");
        let effect = format!("SET_FAN_SPEED FAN={target} SPEED={{(params.S|float / 255.0)}}");
        check(
            plan.machine.capture["config"]
                .get(&target_section)
                .is_some(),
            "fan_source_mismatch",
            "Terminal fan target is absent from captured configuration.",
        )?;
        commands.push(
            json!({"event":e.id,"line":e.source_line,"command":e.raw_command,
            "channel":channel,"fraction":0.,"target_section":target_section,
            "reference_line":line,"reference_command":raw,
            "condition_line":locate(&condition)?,"condition":condition,
            "effect_line":locate(&effect)?,"effect":effect}),
        );
    }
    Ok((
        first,
        json!({"state":"source_rule_conformant","rule":"terminal_part_aux_fans_off/v1",
        "reference_sha256":plan.machine.reference_sha256,"snapshot_sha256":plan.machine.snapshot_sha256,
        "macro_section":section,"macro_sha256":evidence::digest_bytes(body.as_bytes()),
        "default_channel_line":default_line,"default_channel_source":default,"commands":commands,
        "scope":"Ordered part/auxiliary fan-off targets after native terminal controls and before the end template. Spin-down duration and thermal response are unknown; source-derived lift/markers do not qualify installed firmware effects."}),
    ))
}

pub(super) fn operating(
    plan: &ExecutionPlan,
    observed: &[Event],
) -> Result<Value, LoweringFailure> {
    let (shutdown_start, shutdown) = terminal_shutdown(plan, observed)?;
    if plan.options.native_schedule.is_some() {
        return crate::native_schedule::audit_operating(plan, observed, shutdown)
            .map_err(|e| fail(&e.code, e.message));
    }
    let Some(policy) = &plan.options.operating_policy else {
        return Ok(json!({"state":"not_requested","terminal_shutdown":shutdown}));
    };
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    let mut fans = BTreeMap::new();
    let mut ordinal = 0usize;
    let mut z = None;
    let mut previous = PointMm([158., 2.5, 1.]);
    let mut history = Vec::<usize>::new();
    let mut pending = Vec::<usize>::new();
    let mut groups = Vec::new();
    let mut transitions = Vec::new();
    let mut times = BTreeMap::<usize, (f64, Vec<f64>)>::new();
    let mut short_history = false;
    let mut feed_capped = false;
    let mut feed_divergences = Vec::new();
    let area = plan.machine.filament_area_mm2();
    for (i, (event, o)) in observed.iter().zip(&plan.origins).enumerate() {
        if matches!(o.phase, Phase::Startup | Phase::Ending | Phase::Layer)
            || (shutdown_start..shutdown_start + 2).contains(&i)
            || matches!(o.phase, Phase::Lift | Phase::ObjectBoundary)
        {
            continue;
        }
        if let EventKind::Fan { channel, fraction } = event.kind {
            fans.insert(channel, fraction);
        }
        if o.phase == Phase::Reset {
            continue;
        }
        if o.phase != Phase::Deposition {
            pending.push(i);
            continue;
        }
        let path = &intent.paths[o.native_path.as_ref().unwrap()];
        let s = o.native_span.unwrap();
        let start = path.points[s];
        let end = path.points[s + 1];
        let top = path.stratum.top_z_mm;
        check(
            z.is_none_or(|prior| top >= prior),
            "fan_group_order",
            "Cooling groups descend in Z.",
        )?;
        let new = z != Some(top);
        if new {
            ordinal += 1;
            z = Some(top);
        }
        let f = &policy.fans;
        for (channel, fraction) in [
            (
                f.part_channel.channel,
                if ordinal <= f.part_off_layers {
                    f.first_part_fraction
                } else {
                    f.part_fraction
                },
            ),
            (
                f.auxiliary_channel.channel,
                if ordinal <= f.auxiliary_off_layers {
                    0.
                } else {
                    f.auxiliary_fraction
                },
            ),
            (f.chamber_channel.channel, f.chamber_fraction),
        ] {
            check(
                fans.get(&channel)
                    .is_some_and(|v| near(*v, fraction, 1e-10)),
                "fan_group_conformance",
                "Observed fan state disagrees with its independently counted deposition group.",
            )?;
        }
        check(
            event.layer == ordinal,
            "fan_group_conformance",
            "Event's group ordinal differs from native geometry order.",
        )?;
        if new {
            groups.push(json!({"ordinal":ordinal,"top_z_mm":top,"fans":fans}));
        }
        let r = &policy.retraction;
        let travel = previous != start;
        let required = travel
            && ((start.0[0] - previous.0[0]).hypot(start.0[1] - previous.0[1])
                >= r.minimum_xy_travel_mm
                || (new && r.on_layer_change));
        let picks = |phase: Phase| {
            pending
                .iter()
                .copied()
                .filter(|&j| plan.origins[j].phase == phase)
                .collect::<Vec<_>>()
        };
        let retract = picks(Phase::Retract);
        let recover = picks(Phase::Recover);
        let wipes = picks(Phase::Wipe);
        let moves = picks(Phase::Travel);
        if required {
            check(
                retract.len() == 1 && recover.len() == 1 && !moves.is_empty(),
                "retraction_conformance",
                "Qualifying travel requires one remainder/recovery pair and explicit travel.",
            )?;
            let mut moved = 0.;
            let mut available_history = 0.;
            let mut forward = false;
            let mut feed = json!({"state":"not_applicable","cap_applied":false});
            if plan.options.retraction_mode == RetractionMode::PathBackedWipe {
                (moved, available_history, forward, feed) = check_wipe(
                    plan,
                    observed,
                    &wipes,
                    &history,
                    policy.wipe.as_ref().unwrap(),
                    r.length_mm,
                )?;
            } else {
                check(
                    wipes.is_empty(),
                    "retraction_conformance",
                    "Stationary mode acquired a wipe.",
                )?;
            }
            let short = available_history > 0.
                && available_history < policy.wipe.as_ref().map_or(0., |w| w.distance_mm);
            short_history |= short;
            let capped = feed["cap_applied"] == true;
            feed_capped |= capped;
            if capped {
                feed_divergences.push(json!({"phase":"inter_deposition","destination_path":path.id,"span":s,"feed":feed}));
            }
            check(
                wipes.last().is_none_or(|&w| w < retract[0])
                    && retract[0] < moves[0]
                    && *moves.last().unwrap() < recover[0],
                "retraction_order",
                "Wipe/retract/travel/recovery order changed.",
            )?;
            check(
                near(
                    delta(&observed[retract[0]], area),
                    -(r.length_mm - moved),
                    2e-9,
                ) && near(delta(&observed[recover[0]], area), r.length_mm, 2e-9)
                    && near(
                        observed[retract[0]].feed_mm_s.unwrap(),
                        r.retract_feed_mm_s,
                        1e-8,
                    )
                    && near(
                        observed[recover[0]].feed_mm_s.unwrap(),
                        r.recover_feed_mm_s,
                        1e-8,
                    ),
                "retraction_conformance",
                "Per-travel length or feed differs from bound profile.",
            )?;
            transitions.push(json!({"destination_path":path.id,"span":s,"retraction_mm":r.length_mm,"moving_retraction_mm":moved,"history_mm":available_history,"wipe_direction":if available_history==0.{"none"}else if forward{"closed_forward"}else{"open_backward"},"wipe_scope":if short{"declared_short_history_unresolved"}else if capped{"declared_feed_cap_unresolved"}else{"source_rule_conformant"},"feed":feed,"remainder_event":observed[retract[0]].id,"recovery_event":observed[recover[0]].id}));
        } else {
            check(
                retract.is_empty() && recover.is_empty() && wipes.is_empty(),
                "retraction_conformance",
                "Nonqualifying transition acquired extrusion controls.",
            )?;
        }
        if travel
            || history
                .last()
                .is_some_and(|&j| observed[j].object_id != event.object_id)
            || (s == 0
                && ((path.points.len() >= 4 && path.points.first() == path.points.last())
                    || history_closed(plan, &history)))
        {
            history.clear();
        }
        history.push(i);
        pending.clear();
        previous = end;
        let row = times.entry(ordinal).or_default();
        row.0 += distance(event.spans[0].start, event.spans[0].end);
        row.1.push(event.feed_mm_s.unwrap());
    }
    let terminal = terminal_retraction(plan, observed, &pending, &history)?;
    if terminal["feed_cap_applied"] == true {
        feed_divergences.push(json!({"phase":"terminal","feed":terminal["feed"]}));
    }
    let mut cooling = Vec::new();
    if plan.material_process.is_some() {
        cooling = contact_cooling(plan, observed, policy)?;
    } else if plan.options.cooling_mode == CoolingMode::ProfileSlowdown {
        for (layer, (length, feeds)) in times {
            let c = &policy.cooling;
            let expected = plan
                .options
                .deposition_feed_mm_s
                .min((length / c.target_seconds).max(c.minimum_feed_mm_s));
            let actual_feed = feeds[0];
            for feed in feeds {
                check(
                    near(feed, expected, 4e-8)
                        && feed == actual_feed
                        && feed >= plan.options.deposition_feed_mm_s.min(c.minimum_feed_mm_s),
                    "cooling_conformance",
                    "Observed feed does not implement bounded profile slowdown.",
                )?;
            }
            // Each group has one checked emitted feed. Summing lengths before
            // division avoids subdivision-dependent time rounding. Wipe/travel
            // duration does not contribute to this declared deposition bound.
            let actual_time = length / actual_feed;
            let attainable = length / plan.options.deposition_feed_mm_s.min(c.minimum_feed_mm_s)
                >= c.target_seconds;
            if attainable {
                check(
                    actual_time >= c.target_seconds,
                    "cooling_conformance",
                    "Emitted deposition-time lower bound misses cooling target.",
                )?;
            }
            cooling.push(json!({"group":layer,"emitted_deposition_length_mm":length,"deposition_time_lower_bound_s":actual_time,"target_s":c.target_seconds,"state":if attainable{"declared_deposition_only_lower_bound"}else{"unresolved_at_speed_floor"},"scope":"Emitted deposition geometry/feed only; excludes travel and wipe time and is not donor cooling-buffer equivalence","actual_thermal_state":"unknown"}));
        }
    }
    let common = json!({"machine":policy.machine,"process":policy.process,"material":policy.material,"snapshot_sha256":policy.snapshot_sha256});
    Ok(
        json!({"fan_groups":{"state":"source_rule_conformant","rule":"ascending_deposition_plane_fans/v1","sources":common,"groups":groups,"channels":[policy.fans.part_channel,policy.fans.auxiliary_channel,policy.fans.chamber_channel]},
        "retraction":{"state":if plan.options.retraction_mode!=RetractionMode::PathBackedWipe{"incomplete_wipe_policy"}else if short_history{"declared_short_history_unresolved"}else if feed_capped{"declared_feed_cap_unresolved"}else{"source_rule_conformant"},"feed_cap_applied":feed_capped,"rule":"per_connection_retract_wipe_recover/v1","sources":common,"wipe":policy.wipe,"transitions":transitions,
        "scope":"Native inter-deposition connections; reference totals and terminal donor wipe are retained separately, not matched by count."},"terminal_retraction":terminal,"terminal_shutdown":shutdown,"wipe_feed_divergences":feed_divergences,"cooling":cooling}),
    )
}

pub(super) fn park(plan: &ExecutionPlan) -> Result<Value, LoweringFailure> {
    let top = plan
        .schedule
        .events
        .iter()
        .flat_map(|e| e.spans.iter())
        .flat_map(|s| [s.start.0[2], s.end.0[2]])
        .fold(0., f64::max);
    let h = plan.park_policy.printable_height_mm;
    if top > h {
        return Err(fail(
            "park_bounds",
            "Object exceeds source printable height.",
        ));
    }
    let reference = plan
        .machine
        .ending()
        .into_iter()
        .filter(|(_, raw)| !raw.starts_with("M73 "))
        .collect::<Vec<_>>();
    let end: Vec<_> = plan
        .events
        .iter()
        .zip(&plan.origins)
        .filter(|(_, o)| o.phase == Phase::Ending)
        .collect();
    if end.len() != reference.len() {
        return Err(fail("park_conformance", "Missing ending command."));
    }
    let mut parks = Vec::new();
    let mut modal_reference_feed = None;
    for ((event, origin), (line, reference)) in end.into_iter().zip(reference) {
        let raw = event
            .raw_command
            .as_deref()
            .ok_or_else(|| fail("park_conformance", "Ending command missing."))?;
        if origin.reference_line != Some(line) {
            return Err(fail("park_conformance", "Ending source line changed."));
        }
        if reference.starts_with("G0 Z") || reference.starts_with("G1 Z") {
            let (command, args) = super::audit::parse(raw)?;
            let (_, reference_args) = super::audit::parse(&reference)?;
            let explicit_feed = reference_args.get(&'F').copied().map(|v| v / 60.);
            let (z, feed) = if reference.starts_with("G0 Z") {
                (h.min(top + 3.), explicit_feed.unwrap())
            } else if top < h / 2. {
                (h / 2. + 10., explicit_feed.unwrap())
            } else {
                (
                    h.min(top + 3.),
                    plan.machine
                        .max_z_feed_mm_s()
                        .min(modal_reference_feed.ok_or_else(|| {
                            fail(
                                "park_conformance",
                                "No source feed before high-object park.",
                            )
                        })?),
                )
            };
            if command != reference.split_whitespace().next().unwrap()
                || args.len() != 2
                || !args.get(&'Z').is_some_and(|a| near(*a, z, 1e-9))
                || !args.get(&'F').is_some_and(|a| near(*a / 60., feed, 1e-9))
                || z > plan.machine.motion_bounds().max.0[2]
                || feed > plan.machine.max_z_feed_mm_s()
            {
                return Err(fail(
                    "park_conformance",
                    format!(
                        "Reference line {line}: park violates source template or captured axis limit."
                    ),
                ));
            }
            parks.push(
                json!({"reference_line":line,"command":raw,"target_z_mm":z,"feed_mm_s":feed}),
            );
        } else if raw != reference {
            return Err(fail(
                "park_conformance",
                format!("Reference line {line}: non-park ending command differs."),
            ));
        }
        if reference.starts_with("G0 ") || reference.starts_with("G1 ") {
            let (_, args) = super::audit::parse(&reference)?;
            if let Some(feed) = args.get(&'F') {
                modal_reference_feed = Some(*feed / 60.);
            }
        }
    }
    Ok(
        json!({"rule":"profile_end_template/v1","machine_profile":plan.park_policy.machine,
        "template_pointer":plan.park_policy.template_pointer,"height_pointer":plan.park_policy.height_pointer,
        "effective_settings_sha256":plan.park_policy.effective_settings_sha256,"native_top_z_mm":top,
        "commands":parks,"high_branch_feed":"explicitly capped by captured Z velocity after source XY feed",
        "scope":"Nominal command conformance only; donor M73 display progress omitted, unknown macro effects and clearance remain unresolved"}),
    )
}

// Independent numeric reduction over parsed spans. Compensated length sums
// preserve short segments beside long ones. Cohorts share an identical parsed
// F only; changing a feed changes the corresponding divisor, never the length.
fn audit_sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut sum, mut correction) = (0_f64, 0_f64);
    for value in values {
        let next = sum + value;
        correction += if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    sum + correction
}
fn audit_feed_time(spans: impl Iterator<Item = (f64, f64)>) -> f64 {
    let mut by_feed = BTreeMap::<u64, Vec<f64>>::new();
    for (length, feed) in spans {
        by_feed.entry(feed.to_bits()).or_default().push(length);
    }
    audit_sum(
        by_feed
            .into_iter()
            .map(|(feed, lengths)| audit_sum(lengths.into_iter()) / f64::from_bits(feed)),
    )
}

// Independent mixed-feed audit: time comes from reopened XYZ/F for EVERY span,
// never aggregate length divided by an arbitrary (e.g. last) feed. The
// construction's search is not called here; proportionality, fixed paths,
// floors, target and rounding interval are checked as mathematical conditions.
fn contact_cooling(
    plan: &ExecutionPlan,
    observed: &[Event],
    policy: &OperatingPolicy,
) -> Result<Vec<Value>, LoweringFailure> {
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    let binding = plan.options.contact_process.as_ref();
    let mut layers = BTreeMap::<usize, Vec<(f64, f64, f64, bool)>>::new();
    for (event, origin) in observed.iter().zip(&plan.origins) {
        if origin.phase != Phase::Deposition {
            continue;
        }
        let id = origin.native_path.as_ref().unwrap();
        let path = &intent.paths[id];
        let h = path.bead.height_mm;
        let area = match path.bead.cross_section {
            CrossSection::RoundedRectangle => {
                h * (path.bead.width_mm - h) + std::f64::consts::PI * h * h / 4.
            }
            CrossSection::DeclaredArea { area_mm2 } => area_mm2,
        };
        let fixed = binding
            .is_some_and(|b| b.selected_fill.contains_key(id) || b.selected_walls.contains_key(id));
        // Independently pinned by bridge_speed=50 in the verified binding;
        // this audit does not call the construction's feed calculation.
        let requested = (if fixed {
            50.
        } else {
            plan.options.deposition_feed_mm_s
        })
        .min(14. / area);
        let actual = event.feed_mm_s.unwrap();
        let floor = requested.min(policy.cooling.minimum_feed_mm_s);
        check(
            actual > 0. && actual <= requested + 1e-8 && actual + 1e-8 >= floor,
            "contact_feed",
            "Observed deposition exceeds nominal-area cap or its cooling floor.",
        )?;
        if fixed || plan.options.cooling_mode == CoolingMode::Unchanged {
            check(
                near(actual, requested, 1e-8),
                "contact_feed",
                "Fixed contact feed or unchanged ordinary feed was modified.",
            )?;
        }
        layers.entry(event.layer).or_default().push((
            distance(event.spans[0].start, event.spans[0].end),
            requested,
            actual,
            fixed,
        ));
    }
    let mut out = Vec::new();
    for (layer, rows) in layers {
        let target = policy.cooling.target_seconds;
        // Evaluate branch eligibility and reports with the same parsed-feed
        // quantities, without snapping a computed duration to the target.
        let formatted = |v: f64| format!("{:.6}", v * 60.).parse::<f64>().unwrap() / 60.;
        let initial = audit_feed_time(
            rows.iter()
                .map(|&(length, request, _, _)| (length, formatted(request))),
        );
        let maximum = audit_feed_time(rows.iter().map(|&(length, request, _, fixed)| {
            (
                length,
                formatted(if fixed {
                    request
                } else {
                    request.min(policy.cooling.minimum_feed_mm_s)
                }),
            )
        }));
        let fixed_time = audit_feed_time(rows.iter().filter(|r| r.3).map(|r| (r.0, r.2)));
        let ordinary_time = audit_feed_time(rows.iter().filter(|r| !r.3).map(|r| (r.0, r.2)));
        let mut round_time = 1e-10;
        let (mut lower, mut upper) = (0_f64, 1_f64);
        for &(length, request, feed, fixed) in &rows {
            let floor = request.min(policy.cooling.minimum_feed_mm_s);
            if !fixed {
                round_time += length * 4e-8 / (floor * floor);
                if feed > floor + 4e-8 {
                    lower = lower.max((feed - 1e-8) / request);
                }
                upper = upper.min((feed + 4e-8) / request);
            }
        }
        let actual_time = audit_feed_time(rows.iter().map(|r| (r.0, r.2)));
        if plan.options.cooling_mode == CoolingMode::ProfileSlowdown {
            if initial >= target {
                for &(_, request, feed, _) in &rows {
                    check(
                        near(request, feed, 4e-8),
                        "cooling_conformance",
                        "Already sufficient layer was slowed.",
                    )?;
                }
            } else if maximum < target {
                for &(_, request, feed, fixed) in &rows {
                    let expected = if fixed {
                        request
                    } else {
                        request.min(policy.cooling.minimum_feed_mm_s)
                    };
                    check(
                        near(expected, feed, 4e-8),
                        "cooling_conformance",
                        "Unattainable layer did not preserve fixed contact and ordinary floors.",
                    )?;
                }
            } else {
                check(
                    lower <= upper && actual_time >= target && actual_time <= target + round_time,
                    "cooling_conformance",
                    "Mixed-feed slowdown lost proportionality or misses its target/formatting interval.",
                )?;
            }
        }
        out.push(json!({"group":layer,"emitted_deposition_length_mm":audit_sum(rows.iter().map(|r|r.0)),"fixed_contact_time_s":fixed_time,
            "adjustable_ordinary_time_s":ordinary_time,"deposition_time_lower_bound_s":actual_time,
            "target_s":target,"state":if maximum<target{"unresolved_at_speed_floor"}else{"declared_deposition_only_lower_bound"},
            "actual_thermal_state":"unknown",
            "scope":"Per-span reopened XYZ/F; fixed contact time is included but contact feed is excluded from slowdown. Travel, acceleration and thermal response are unqualified."}));
    }
    Ok(out)
}

#[cfg(test)]
mod reopened_time_tests {
    use super::audit_feed_time;

    #[test]
    fn reopened_mixed_feed_time_preserves_exact_subdivision_and_strict_target() {
        let mut spans = vec![(8., 25.); 24];
        spans.extend([(0.0625, 25.); 23]);
        spans.push((6.5625, 25.));
        assert_eq!(audit_feed_time(spans.iter().copied()), 8.);
        spans.push((50., 50.));
        assert_eq!(audit_feed_time(spans.into_iter()), 9.);
        assert!(audit_feed_time([(200., 25_f64.next_up())].into_iter()) < 8.);
        assert!(audit_feed_time([(200., 25_f64.next_down())].into_iter()) > 8.);
    }
}
