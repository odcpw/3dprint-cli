//! Adapter consumes FS07 actions in FS03's actual execution stream. FS03 keeps
//! captured startup/ending, material conversion, fixed contact/bridge processes and fans.
use super::*;
use crate::lowering as l;
use serde_json::{Value, json};
use std::collections::BTreeMap;
fn map(e: l::LoweringFailure) -> p::PlanarError {
    p::error(&e.code, e.message)
}
fn budget(s: &NativeSchedule) -> p::Result<p::WorkBudget> {
    let d::ScheduleSource::Native { intent } = &s.schedule.source else {
        return Err(p::error("not_native", "Expected native schedule"));
    };
    p::WorkBudget::new(&intent.manufacturing.resources())
}
/// Called only by the preparer's shared integration hunk, before its final hash.
/// Templates are retained. Old body motion/retraction is replaced, not appended.
pub fn apply_to_execution(plan: &mut l::ExecutionPlan, limits: &d::Limits) -> p::Result<()> {
    let s = plan
        .options
        .native_schedule
        .as_ref()
        .ok_or_else(|| p::error("missing_schedule", "No native schedule binding"))?;
    let mut b = budget(s)?;
    b.temporary(|b| {
        b.metadata(&plan.machine.capture)?;
        let prefix_bytes=plan.machine.reference_gcode.find("; MACHINE_START_GCODE_END").unwrap_or(plan.machine.reference_gcode.len());
        b.charge((prefix_bytes as u64).saturating_mul(128),prefix_bytes as u64/64+1)?;
        let expected=super::startup::startup_occupancy(&plan.machine,limits)?;
        if s.profile.startup_occupancy.as_ref() != Some(&expected) {
            return Err(p::error("native_startup_binding", "FS07 compact startup evidence differs from the exact retained execution machine source"));
        }
        Ok(((),0))
    })?;
    verify(s, limits, &mut b)?;
    if s.schedule != plan.schedule || s.profile.initial_position != d::PointMm([158., 2.5, 1.]) {
        return Err(p::error(
            "native_start_binding",
            "Schedule/order or assumed captured startup endpoint changed",
        ));
    }
    if s.profile.motion.max_axis_feed_mm_s[0] > plan.machine.max_feed_mm_s()
        || s.profile.motion.max_axis_feed_mm_s[1] > plan.machine.max_feed_mm_s()
        || s.profile.motion.max_axis_feed_mm_s[2] > plan.machine.max_z_feed_mm_s()
        || super::timing::acceleration(&s.profile.motion) > plan.machine.max_acceleration_mm_s2()
    {
        return Err(p::error(
            "native_machine_limit",
            "FS07 motion bounds exceed independently captured firmware bounds",
        ));
    }
    // This optional native route can be used without an OperatingPolicy. In
    // that case the profile's actuator requests must still obey the same
    // independently captured firmware limits as source-bound stationary pairs.
    let extruder_limit = |name: &str| -> p::Result<f64> {
        plan.machine.capture["config"]["extruder"][name]
            .as_str()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| positive(*v))
            .ok_or_else(|| {
                p::error(
                    "native_machine_limit",
                    format!("Missing finite captured extruder limit {name}"),
                )
            })
    };
    let r = &s.profile.motion.retraction;
    let maximum_length = extruder_limit("max_extrude_only_distance")?;
    let maximum_feed = extruder_limit("max_extrude_only_velocity")?;
    let maximum_acceleration = extruder_limit("max_extrude_only_accel")?;
    if r.length_mm > maximum_length
        || r.retract_feed_mm_s > maximum_feed
        || r.recover_feed_mm_s > maximum_feed
        || super::timing::acceleration(&s.profile.motion) > maximum_acceleration
    {
        return Err(p::error(
            "native_extruder_limit",
            "FS07 extrusion-only length/feed/acceleration exceeds independently captured firmware bounds",
        ));
    }
    if s.profile.operating_policy.is_some()
        || plan.options.operating_policy.is_some()
        || plan.options.contact_process.is_some()
        || plan.options.bridge_process.is_some()
    {
        let d::ScheduleSource::Native { intent } = &plan.schedule.source else {
            return Err(p::error(
                "not_native",
                "Expected immutable native process input",
            ));
        };
        let mut input = plan.options.clone();
        input.native_schedule = None;
        let binding = input.contact_process.take();
        let ids = binding
            .as_ref()
            .map(|c| c.selected_fill.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let proofs = binding
            .as_ref()
            .map_or(&[][..], |c| c.fill_provenance.as_slice());
        let wall_ids = binding
            .as_ref()
            .map(|c| c.selected_walls.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let wall_proofs = binding
            .as_ref()
            .map_or(&[][..], |c| c.wall_provenance.as_slice());
        let (_, derived) = l::resolve_schedule_process_with_walls(
            intent,
            &s.foundation,
            &ids,
            proofs,
            &wall_ids,
            wall_proofs,
            &plan.machine,
            &input,
            &s.profile,
            limits,
        )
        .map_err(map)?;
        if derived != s.profile || s.profile.operating_policy != plan.options.operating_policy {
            return Err(p::error(
                "native_process_binding",
                "Timed feeds/fans/cooling differ from independently resolved final process inputs",
            ));
        }
    }
    b.metadata(&plan.events)?;
    b.metadata(&plan.origins)?;
    let old: Vec<_> = plan
        .events
        .iter()
        .cloned()
        .zip(plan.origins.iter().cloned())
        .collect();
    let last = old
        .iter()
        .rposition(|(_, o)| o.phase == l::Phase::Deposition)
        .ok_or_else(|| p::error("empty_plan", "No native deposition"))?;
    let mut templates = BTreeMap::new();
    let mut pre = BTreeMap::new();
    let mut post = BTreeMap::new();
    let mut starts = BTreeMap::new();
    let mut prefix = Vec::new();
    let mut suffix = Vec::new();
    let mut pending = Vec::new();
    let mut previous = None;
    let mut previous_z = None;
    for (index, (e, o)) in old.into_iter().enumerate() {
        let key = (
            o.native_path.clone().unwrap_or_default(),
            o.native_span.unwrap_or(0),
        );
        match o.phase {
            l::Phase::Startup | l::Phase::Reset => prefix.push((e, o)),
            l::Phase::Deposition => {
                pre.insert(key.clone(), std::mem::take(&mut pending));
                previous = Some(key.clone());
                previous_z = e.stratum.as_ref().map(|s| s.top_z_mm);
                templates.insert(key, (e, o));
            }
            l::Phase::Cooling if s.profile.operating_policy.is_some() && index <= last => {}
            l::Phase::Travel
            | l::Phase::Retract
            | l::Phase::Recover
            | l::Phase::Wipe
            | l::Phase::Lift => {}
            l::Phase::ObjectBoundary
                if e.raw_command
                    .as_ref()
                    .is_some_and(|s| s.starts_with("EXCLUDE_OBJECT_END")) =>
            {
                let key = previous
                    .clone()
                    .ok_or_else(|| p::error("object_order", "END before deposition"))?;
                post.entry(key).or_insert_with(Vec::new).push((e, o));
            }
            l::Phase::ObjectBoundary
                if e.raw_command
                    .as_ref()
                    .is_some_and(|s| s.starts_with("EXCLUDE_OBJECT_START")) =>
            {
                b.charge(0, s.schedule.events.len() as u64)?;
                let incoming = s
                    .schedule
                    .events
                    .iter()
                    .find(|source| o.native_path.as_deref() == Some(source.id.as_str()))
                    .ok_or_else(|| {
                        p::error(
                            "object_order",
                            "START lacks its exact scheduled native source",
                        )
                    })?;
                let z = incoming
                    .stratum
                    .as_ref()
                    .ok_or_else(|| p::error("object_order", "START source lacks stratum"))?
                    .top_z_mm;
                if previous_z == Some(z) {
                    // Captured same-Z scope is END, START, then connectors.
                    // Attaching START to incoming deposition (the old pre map)
                    // put FS07's travel/retraction outside the incoming range.
                    let key = previous.as_ref().ok_or_else(|| {
                        p::error("object_order", "Same-Z START before deposition")
                    })?;
                    let controls = post
                        .get_mut(key)
                        .ok_or_else(|| p::error("object_order", "Same-Z START lacks prior END"))?;
                    if controls.len() != 1 || controls[0].0.object_id == incoming.object_id {
                        return Err(p::error(
                            "object_order",
                            "Same-Z START does not follow one outgoing object END",
                        ));
                    }
                    controls.push((e, o));
                } else {
                    // A first/later-Z visit may have a verified width-change
                    // stop AFTER its travel/recovery. Defer only START until
                    // the exact physical suffix before deposition is known.
                    // Layer/fan metadata keeps its existing pre placement.
                    if starts.insert((incoming.id.clone(), 0), (e, o)).is_some() {
                        return Err(p::error("object_order", "Repeated native visit START"));
                    }
                }
            }
            _ if index > last => suffix.push((e, o)),
            _ => pending.push((e, o)),
        }
    }
    let mut result = prefix;
    for (event, origin) in s.events.iter().zip(&s.origins) {
        b.charge(0, 1)?;
        if let Some(span) = origin.span_index {
            let key = (origin.path_id.clone(), span);
            if let Some(controls) = pre.remove(&key) {
                result.extend(controls);
            }
            let (template, o) = templates.remove(&key).ok_or_else(|| {
                p::error(
                    "native_projection",
                    "Scheduled native span missing/duplicated in material lowering",
                )
            })?;
            if event.spans.len() != 1
                || event.spans[0].start != template.spans[0].start
                || event.spans[0].end != template.spans[0].end
                || event.profile != template.profile
                || event.volumes.desired_mm3 != template.volumes.desired_mm3
            {
                return Err(p::error(
                    "native_projection",
                    "FS07 cannot change geometry, dimensions or desired material",
                ));
            }
            let requested = event.feed_mm_s.unwrap();
            let bound = super::emitted_feed(template.feed_mm_s.unwrap())?;
            let bridge_fixed = plan
                .options
                .bridge_process
                .as_ref()
                .is_some_and(|p| p.seeds.contains_key(&origin.path_id));
            let fixed = bridge_fixed
                || plan.options.contact_process.as_ref().is_some_and(|c| {
                    c.selected_fill.contains_key(&origin.path_id)
                        || c.selected_walls.contains_key(&origin.path_id)
                });
            if requested > bound || (fixed && requested != bound) {
                return Err(p::error(
                    "native_process_feed",
                    "Scheduler feed conflicts with independently derived material/fixed-process feed; regenerate the schedule with those limits",
                ));
            }
            let mut e = template;
            e.id = event.id.clone();
            e.feed_mm_s = event.feed_mm_s;
            e.timing = event.timing.clone();
            if let Some(start) = starts.remove(&key) {
                let mut at = result.len();
                while at > 0
                    && matches!(result[at - 1].1.phase, l::Phase::Travel | l::Phase::Recover)
                {
                    b.charge(0, 1)?;
                    at -= 1;
                }
                // Insert before only the final travel/recovery suffix. An
                // intervening M400, dwell, fan or retract stays outside this
                // incoming range. No FS07 physical action changes position
                // relative to any other FS07 action.
                b.charge(0, (result.len() - at) as u64 + 1)?;
                result.insert(at, start);
            }
            result.push((e, o));
            if let Some(controls) = post.remove(&key) {
                result.extend(controls);
            }
        } else {
            // Layer metadata precedes actual incoming travel/recovery. START
            // is independently placed at the final connector suffix above.
            // All FS07 actions remain in their exact verified order.
            let incoming_connector = matches!(event.kind, d::EventKind::Motion)
                || matches!(event.kind, d::EventKind::Extruder {filament_delta_mm:Some(delta),..} if delta > 0.);
            if incoming_connector && !origin.path_id.is_empty() {
                if let Some(controls) = pre.remove(&(origin.path_id.clone(), 0)) {
                    result.extend(controls);
                }
            }
            let mut e = event.clone();
            let phase = match e.kind {
                d::EventKind::Motion => l::Phase::Travel,
                d::EventKind::Extruder {
                    filament_delta_mm: Some(delta),
                    ..
                } => {
                    e.volumes.commanded_mm3 = Some(delta * plan.machine.filament_area_mm2());
                    if delta < 0. {
                        l::Phase::Retract
                    } else {
                        l::Phase::Recover
                    }
                }
                d::EventKind::Fan { .. } => l::Phase::Cooling,
                d::EventKind::State { .. } => l::Phase::Reset,
                d::EventKind::Wait { .. } => l::Phase::Layer,
                _ => {
                    return Err(p::error(
                        "unsupported_schedule_action",
                        "Unsupported native process action",
                    ));
                }
            };
            result.push((
                e,
                l::CommandOrigin {
                    phase,
                    native_path: (!origin.path_id.is_empty()).then(|| origin.path_id.clone()),
                    native_span: None,
                    reference_line: None,
                },
            ));
        }
    }
    if !templates.is_empty()
        || !pre.is_empty()
        || !post.is_empty()
        || !starts.is_empty()
        || !pending.is_empty()
    {
        return Err(p::error(
            "native_projection",
            "Unconsumed native deposition/control metadata",
        ));
    }
    result.extend(suffix);
    if result.len() > limits.max_events {
        return Err(p::error(
            "resource_budget",
            "FS07 lowered event budget exhausted",
        ));
    }
    // Machine actions contain event indices; always re-resolve after splicing.
    plan.machine_actions.clear();
    for (i, (e, o)) in result.iter_mut().enumerate() {
        if !e.id.starts_with("fs07-") {
            e.id = format!("execution-{i:08}");
        }
        if matches!(
            o.phase,
            l::Phase::Startup
                | l::Phase::Ending
                | l::Phase::Reset
                | l::Phase::Cooling
                | l::Phase::Layer
        ) && (!e.id.starts_with("fs07-") || matches!(e.kind, d::EventKind::Fan { .. }))
        {
            plan.machine_actions.push((
                i,
                l::resolve_machine_command(
                    &plan.machine,
                    e.raw_command.as_deref().unwrap(),
                    limits,
                )
                .map_err(map)?,
            ));
        }
    }
    (plan.events, plan.origins) = result.into_iter().unzip();
    plan.unresolved.extend(s.unresolved.clone());
    plan.unresolved.push("native_schedule/clearance_scope: exact native body only. Captured startup prime endpoint is conditional; unknown macro trajectories/ooze and ending occupied-scene clearance are unqualified. Declared envelope qualification is unchanged; no machine measurement is inferred.".into());
    Ok(())
}
/// Called AFTER the independent FS03 interpreter reconstructs final rounded
/// XYZ/F/E. Every actual native sweep is rechecked against actual earlier beads;
/// emitter rounding is not excused by the nominal geometry comparison tolerance.
pub fn audit_execution(
    s: &NativeSchedule,
    observed: &[d::Event],
    b: &mut p::WorkBudget,
) -> p::Result<Value> {
    use super::clearance::{Scene, deposited};
    let d::ScheduleSource::Native { intent } = &s.schedule.source else {
        return Err(p::error("not_native", "Expected native schedule"));
    };
    let actual: Vec<_> = observed
        .iter()
        .filter(|e| e.id.starts_with("fs07-"))
        .collect();
    if actual.len() != s.events.len() {
        return Err(p::error(
            "native_event_count",
            "Final emitted native actions missing or added",
        ));
    }
    let mut scene = Scene::new(&s.profile.envelope, b)?;
    let prefix = observed
        .iter()
        .take_while(|e| !e.id.starts_with("fs07-"))
        .cloned()
        .collect::<Vec<_>>();
    let startup = if let Some(binding) = &s.profile.startup_occupancy {
        let occupied = super::startup::from_events(
            &binding.machine_snapshot_sha256,
            &binding.reference_sha256,
            &prefix,
        );
        b.metadata(&occupied)?;
        for mut obstacle in occupied.obstacles.iter().cloned() {
            obstacle.uncertainty_mm = s.profile.envelope.deposited_uncertainty_mm;
            scene.insert(obstacle, &s.profile.envelope, b)?;
        }
        Some(occupied)
    } else {
        None
    };
    let mut position = s.profile.initial_position;
    let mut checked = 0;
    let mut by_layer: BTreeMap<usize, Vec<d::Event>> = BTreeMap::new();
    for ((a, expected), origin) in actual.iter().zip(&s.events).zip(&s.origins) {
        if a.id != expected.id || a.kind != expected.kind || a.layer != expected.layer {
            return Err(p::error(
                "native_event_order",
                "Final native action order/state changed",
            ));
        }
        if matches!(a.kind, d::EventKind::Motion) {
            if a.spans.len() != 1 || a.spans[0].start != position {
                return Err(p::error(
                    "native_continuity",
                    "Reopened native motion is not continuous",
                ));
            }
            let span = &a.spans[0];
            let contact_path = intent.paths.get(&origin.path_id).map(|path| {
                let mut path = path.clone();
                path.points = vec![d::PointMm(
                    path.points[0].0.map(|v| format!("{v:.6}").parse().unwrap()),
                )];
                path.stratum.top_z_mm = path.points[0].0[2];
                path
            });
            let result = scene.check_native(
                span.start,
                span.end,
                &s.profile,
                contact_path.as_ref(),
                origin.span_index.is_none(),
                b,
            )?;
            if result.iter().any(|w| !w.clear) {
                return Err(p::error(
                    "emitted_clearance_collision",
                    format!(
                        "Rounded command {} intersects previously deposited/static/protected geometry: {result:?}",
                        a.id
                    ),
                ));
            }
            let length = distance(span.start, span.end);
            let feed = a
                .feed_mm_s
                .ok_or_else(|| p::error("native_feed", "Reopened feed absent"))?;
            for k in 0..3 {
                if length > 0.
                    && feed * (span.end.0[k] - span.start.0[k]).abs() / length
                        > s.profile.motion.max_axis_feed_mm_s[k]
                {
                    return Err(p::error(
                        "emitted_axis_limit",
                        "Rounded command exceeds an FS07 axis feed bound",
                    ));
                }
            }
            if origin.span_index.is_some() {
                let path = &intent.paths[&origin.path_id];
                let mut reopened = path.clone();
                reopened.points = vec![span.start, span.end];
                reopened.stratum.top_z_mm = span.end.0[2];
                scene.deposit(
                    deposited(&reopened, 0, s.profile.envelope.deposited_uncertainty_mm),
                    &reopened,
                    span.end,
                    &s.profile.envelope,
                    b,
                )?;
            }
            position = span.end;
            checked += 1;
        }
        b.metadata(*a)?;
        by_layer.entry(a.layer).or_default().push((*a).clone());
    }
    let mut layer_times = Vec::new();
    for (layer, events) in by_layer.into_iter().filter(|(n, _)| *n > 0) {
        let timed = super::timing::time_event_bounds(&events, &s.profile.motion, b)?;
        let duration = timed.nominal_s;
        let lower = timed.cooling_lower_s(s.profile.motion.duration_uncertainty_fraction);
        let required = s
            .layers
            .get(layer - 1)
            .ok_or_else(|| {
                p::error(
                    "native_layer_timing",
                    "Emitted layer has no schedule timing row",
                )
            })?
            .minimum_time_required;
        if required && lower < s.profile.motion.minimum_layer_time_s {
            return Err(p::error(
                "emitted_layer_time",
                "Rounded commands no longer satisfy the declared minimum layer time",
            ));
        }
        layer_times.push(json!({"layer":layer,"minimum_time_required":required,"modeled_lower_bound_s":lower,"nominal_s":duration}));
    }
    Ok(
        json!({"native_schedule_sha256":s.sha256,"checked_emitted_motions":checked,"layers":layer_times,"startup_occupancy":startup,"scope_disclosures":s.scope_disclosures,
        "scope":"exact emitted native body against declared fixed-axis complete-head/static/known occupied geometry; startup and ending remain unqualified"}),
    )
}
/// Distinct native policy audit; retains all bound fan and fixed contact/bridge checks.
/// It does not report donor retraction/slowdown parity for FS07's different route.
pub fn audit_operating(
    plan: &l::ExecutionPlan,
    observed: &[d::Event],
    shutdown: Value,
) -> p::Result<Value> {
    let s = plan
        .options
        .native_schedule
        .as_ref()
        .ok_or_else(|| p::error("missing_schedule", "Expected native binding"))?;
    let mut b = budget(s)?;
    let clearance = audit_execution(s, observed, &mut b)?;
    let mut fans = BTreeMap::new();
    let mut groups = Vec::new();
    let mut previous = 0;
    for (e, o) in observed.iter().zip(&plan.origins) {
        if let d::EventKind::Fan { channel, fraction } = e.kind {
            fans.insert(channel, fraction);
        }
        if o.phase != l::Phase::Deposition {
            continue;
        }
        if let Some(policy) = &plan.options.operating_policy {
            for (channel, expected) in policy.fans.for_layer(e.layer) {
                if fans
                    .get(&channel)
                    .is_none_or(|v| (v - expected).abs() > 1e-10)
                {
                    return Err(p::error(
                        "native_fan_policy",
                        "Reopened native fan state differs from bound material/contact policy",
                    ));
                }
            }
        }
        if e.layer != previous {
            groups.push(json!({"ordinal":e.layer,"fans":fans}));
            previous = e.layer;
        }
        if let Some(binding) = &plan.options.bridge_process {
            if let Some(seed) = binding.seeds.get(o.native_path.as_ref().unwrap()) {
                let expected = format!("{:.6}", seed.fixed_feed_mm_s * 60.)
                    .parse::<f64>()
                    .unwrap()
                    / 60.;
                if e.feed_mm_s != Some(expected) {
                    return Err(p::error(
                        "native_bridge_feed",
                        "Timed/emitted circular bridge feed changed",
                    ));
                }
            }
        }
        if let Some(binding) = &plan.options.contact_process {
            let id = o.native_path.as_ref().unwrap();
            let fixed = binding
                .selected_fill
                .get(id)
                .map(|p| (p.requested_feed_mm_s, p.volumetric_limit_mm3_s))
                .or_else(|| {
                    binding
                        .selected_walls
                        .get(id)
                        .map(|p| (p.requested_feed_mm_s, p.volumetric_limit_mm3_s))
                });
            if let Some((requested_feed, volumetric_limit)) = fixed {
                let area = d::bead_area(&match &plan.schedule.source {
                    d::ScheduleSource::Native { intent } => {
                        intent.paths[o.native_path.as_ref().unwrap()].bead.clone()
                    }
                    _ => unreachable!(),
                })
                .map_err(|e| p::error(&e.code, e.message))?;
                let expected = super::emitted_feed(requested_feed.min(volumetric_limit / area))?;
                // Compare the exact decoded command on the shared grid. The
                // nominal tick value and F/60 can differ by one binary ulp,
                // but there is no tolerance or alternate feed quantization.
                let expected = format!("{:.6}", expected * 60.).parse::<f64>().unwrap() / 60.;
                if e.feed_mm_s != Some(expected) {
                    return Err(p::error(
                        "native_contact_feed",
                        "Cooling altered fixed contact feed",
                    ));
                }
            }
        }
    }
    let outstanding: f64 = observed
        .iter()
        .filter(|e| e.id.starts_with("fs07-"))
        .filter_map(|e| match e.kind {
            d::EventKind::Extruder {
                filament_delta_mm: Some(delta),
                ..
            } => Some(-delta),
            _ => None,
        })
        .sum();
    Ok(
        json!({"state":"native_schedule_policy","clearance":clearance,
        "fan_groups":{"state":"source_rule_conformant","groups":groups},"terminal_shutdown":shutdown,
        "retraction":{"state":"native_schedule_rule","schedule_sha256":s.sha256},
        "terminal_retraction":{"state":if outstanding > 0. {"unrecovered_native_retraction"} else {"recovered_before_deposition"},"outstanding_filament_mm":outstanding},
        "scope":"Source-bound fans/contact feeds retained; native route/retraction/cooling is distinct from donor-wide operating parity"}),
    )
}
