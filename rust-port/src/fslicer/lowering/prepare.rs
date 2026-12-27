use super::fail;
use super::*;
use crate::deposition::*;
use serde_json::json;
use std::collections::BTreeMap;

fn state(command: &str, l: &Limits) -> Result<Event, LoweringFailure> {
    let p = import_reader(
        format!("{command}\n").as_bytes(),
        &ImportOptions {
            limits: l.clone(),
            ..ImportOptions::default()
        },
    )?;
    p.events
        .into_iter()
        .next()
        .ok_or_else(|| fail("invalid_command", "Empty state command."))
}
fn append(
    events: &mut Vec<Event>,
    origins: &mut Vec<CommandOrigin>,
    mut event: Event,
    origin: CommandOrigin,
) {
    event.id = format!("execution-{:08}", events.len());
    events.push(event);
    origins.push(origin);
}
fn origin(phase: Phase) -> CommandOrigin {
    CommandOrigin {
        phase,
        native_path: None,
        native_span: None,
        reference_line: None,
    }
}
fn travel(from: PointMm, to: PointMm, feed: f64) -> Event {
    Event {
        id: String::new(),
        source_line: None,
        raw_command: None,
        kind: EventKind::Motion,
        timing: Timing::Motion { duration_s: None },
        tool: Some(0),
        object_id: None,
        donor_object: None,
        donor_role: None,
        extrusion_role: ExtrusionRole::Auxiliary,
        layer: 0,
        stratum: None,
        material_id: None,
        profile: LocalProfile::default(),
        feed_mm_s: Some(feed),
        volumes: Volumes {
            commanded_mm3: Some(0.),
            deposited_command_mm3: Some(0.),
            ..Volumes::default()
        },
        spans: vec![MotionSpan {
            start: from,
            end: to,
            volumes: Volumes {
                commanded_mm3: Some(0.),
                deposited_command_mm3: Some(0.),
                ..Volumes::default()
            },
            memberships: Vec::new(),
        }],
        geometry_status: GeometryStatus::Known,
        execution_uncertain: false,
        diagnostics: Vec::new(),
    }
}

fn control(source: &Event, layer: usize) -> Event {
    let mut e = source.clone();
    e.id.clear();
    e.source_line = None;
    e.raw_command = None;
    e.object_id = None;
    e.extrusion_role = ExtrusionRole::Auxiliary;
    e.layer = layer;
    e.profile = LocalProfile::default();
    e.feed_mm_s = None;
    e.spans.clear();
    e.geometry_status = GeometryStatus::NotApplicable;
    e.volumes = Volumes {
        desired_mm3: Some(0.),
        commanded_mm3: Some(0.),
        deposited_command_mm3: Some(0.),
        simulated_delivered_mm3: None,
    };
    e
}
fn extruder(source: &Event, layer: usize, delta: f64, feed: f64, area: f64) -> Event {
    let mut e = control(source, layer);
    e.kind = EventKind::Extruder {
        filament_delta_mm: Some(delta),
        recovered_mm: Some(delta.max(0.)),
    };
    e.raw_command = Some(format!("G1 E{delta:.9} F{:.6}", feed * 60.));
    e.timing = Timing::Motion { duration_s: None };
    e.feed_mm_s = Some(feed);
    e.volumes.commanded_mm3 = Some(delta * area);
    e.diagnostics.push("Signed stationary extrusion-control accounting; actual pressure, delivered matter and motion duration are not measured or simulated. Terminal retraction is not automatically recovered.".into());
    e
}

fn history_closed(events: &[Event], origins: &[CommandOrigin], history: &[usize]) -> bool {
    history.len() >= 3
        && events[history[0]].spans[0].start == events[*history.last().unwrap()].spans[0].end
        && history.iter().enumerate().all(|(span, &i)| {
            origins[i].native_path == origins[history[0]].native_path
                && origins[i].native_span == Some(span)
        })
}

// Independently implemented arclength clipping: forward from a closed ring's
// seam, backward over an open path. No donor C++ is copied. The retained command
// witness binds loop direction and the split, not physical wiping efficacy.
fn wipe(
    events: &[Event],
    origins: &[CommandOrigin],
    history: &[usize],
    policy: &WipePolicy,
    retract: &StationaryRetraction,
    area: f64,
) -> Vec<(Event, CommandOrigin)> {
    let total = history
        .iter()
        .map(|&i| distance(events[i].spans[0].start, events[i].spans[0].end))
        .sum::<f64>()
        .min(policy.distance_mm);
    if total <= 0. {
        return Vec::new();
    }
    let mut remaining = total;
    let mut result = Vec::new();
    let forward = history_closed(events, origins, history);
    for index in 0..history.len() {
        let i = history[if forward {
            index
        } else {
            history.len() - 1 - index
        }];
        if remaining <= 1e-12 {
            break;
        }
        let old = &events[i].spans[0];
        let full = distance(old.start, old.end);
        let amount = remaining.min(full);
        let fraction = amount / full;
        let (start, finish) = if forward {
            (old.start, old.end)
        } else {
            (old.end, old.start)
        };
        let end = PointMm(std::array::from_fn(|axis| {
            start.0[axis] + (finish.0[axis] - start.0[axis]) * fraction
        }));
        let mut e = events[i].clone();
        e.id.clear();
        e.raw_command = None;
        e.kind = EventKind::Motion;
        e.extrusion_role = ExtrusionRole::Auxiliary;
        e.timing = Timing::Motion { duration_s: None };
        let delta = -retract.length_mm * policy.distributed_fraction * amount / total;
        e.feed_mm_s = Some(
            e.feed_mm_s
                .unwrap()
                .min(retract.retract_feed_mm_s * amount / (-delta)),
        );
        e.volumes = Volumes {
            desired_mm3: Some(0.),
            commanded_mm3: Some(delta * area),
            deposited_command_mm3: Some(0.),
            simulated_delivered_mm3: None,
        };
        let memberships = old
            .memberships
            .iter()
            .filter_map(|m| {
                let lo = m
                    .start_fraction
                    .max(if forward { 0. } else { 1. - fraction });
                let hi = m.end_fraction.min(if forward { fraction } else { 1. });
                (hi > lo).then(|| FeatureMembership {
                    feature_id: m.feature_id.clone(),
                    start_fraction: if forward {
                        lo / fraction
                    } else {
                        (1. - hi) / fraction
                    },
                    end_fraction: if forward {
                        hi / fraction
                    } else {
                        (1. - lo) / fraction
                    },
                })
            })
            .collect();
        e.spans = vec![MotionSpan {
            start,
            end,
            volumes: e.volumes.clone(),
            memberships,
        }];
        e.diagnostics.push("Nominal path-backed wipe: signed actuator retraction, zero commanded model deposition; no material-removal or adhesion measurement.".into());
        let mut o = origins[i].clone();
        o.phase = Phase::Wipe;
        result.push((e, o));
        remaining -= amount;
    }
    result
}

// Match the exact coordinate formatter, including its decimal tie behavior.
// The independent checker obtains these coordinates by parsing emitted bytes.
pub(super) fn emitted_point(p: PointMm) -> PointMm {
    PointMm(p.0.map(|v| format!("{v:.6}").parse().unwrap()))
}
fn emitted_feed(feed: f64) -> f64 {
    format!("{:.6}", feed * 60.).parse::<f64>().unwrap() / 60.
}

fn slow_down(
    events: &mut [Event],
    origins: &[CommandOrigin],
    policy: &CoolingPolicy,
) -> Vec<String> {
    let mut lengths = BTreeMap::<usize, f64>::new();
    for (e, o) in events.iter().zip(origins) {
        if o.phase == Phase::Deposition {
            *lengths.entry(e.layer).or_default() += distance(
                emitted_point(e.spans[0].start),
                emitted_point(e.spans[0].end),
            );
        }
    }
    let mut warnings = Vec::new();
    for (e, o) in events.iter_mut().zip(origins) {
        if o.phase == Phase::Deposition {
            let length = lengths[&e.layer];
            let requested = e.feed_mm_s.unwrap();
            let feed = e
                .feed_mm_s
                .unwrap()
                .min((length / policy.target_seconds).max(policy.minimum_feed_mm_s));
            // Floor F to its emitted precision: rounding up cannot invalidate
            // the independently checked lower bound on deposition time.
            let floor = requested.min(policy.minimum_feed_mm_s);
            let mut rounded = ((feed * 60. * 1e6).floor() / (60. * 1e6)).max(floor);
            if length / emitted_feed(rounded) < policy.target_seconds && rounded > floor {
                rounded = (rounded - 1. / (60. * 1e6)).max(floor);
            }
            e.feed_mm_s = Some(rounded);
        }
    }
    let mut times = BTreeMap::<usize, f64>::new();
    for (e, o) in events.iter().zip(origins) {
        if o.phase == Phase::Deposition {
            times.insert(
                e.layer,
                lengths[&e.layer] / emitted_feed(e.feed_mm_s.unwrap()),
            );
        }
    }
    for (layer, time) in times {
        if time < policy.target_seconds {
            warnings.push(format!("operating_policy/cooling_time: plane {layer} cannot meet {} s using deposition slowdown above the {} mm/s floor; no dwell or measured thermal result is invented.",policy.target_seconds,policy.minimum_feed_mm_s));
        }
    }
    warnings
}

/// One locally generated execution. Only `prepare_for_native_compose` can
/// construct this value; it cannot be deserialized or mutated by the caller.
/// Public emit/audit still replay arbitrary ExecutionPlans in full.
pub(crate) struct FreshExecution<'a> {
    plan: ExecutionPlan,
    limits: &'a Limits,
}

pub(crate) fn prepare_for_native_compose<'a>(
    schedule: &ScheduledPlan,
    machine: &MachineProfile,
    options: &ProcessOptions,
    limits: &'a Limits,
) -> Result<FreshExecution<'a>, LoweringFailure> {
    Ok(FreshExecution {
        plan: prepare(schedule, machine, options, limits)?,
        limits,
    })
}

impl FreshExecution<'_> {
    pub(crate) fn plan(&self) -> &ExecutionPlan {
        &self.plan
    }

    // Retention callbacks can change files even though the generated execution
    // and limits are immutably borrowed. Reopen every original source at each
    // subsequent use. Owned machine/reference bytes and the derived execution
    // cannot change without consuming this private value.
    fn recheck_source(&self) -> Result<(), LoweringFailure> {
        let ScheduleSource::Native { intent } = &self.plan.schedule.source else {
            return Err(fail(
                "not_native_intent",
                "Fresh native execution lost its source.",
            ));
        };
        intent.manufacturing.verify()?;
        Ok(())
    }

    pub(crate) fn emit(&self) -> Result<LoweredOutput, LoweringFailure> {
        self.recheck_source()?;
        emit_body(&self.plan, self.limits)
    }

    pub(crate) fn audit(
        self,
        output: &LoweredOutput,
    ) -> Result<(ExecutionPlan, AuditReport), LoweringFailure> {
        self.recheck_source()?;
        let report = super::audit::audit_tail(
            &self.plan,
            output.gcode.as_bytes(),
            &output.sidecar,
            self.limits,
        )?;
        Ok((self.plan, report))
    }
}

pub fn prepare(
    schedule: &ScheduledPlan,
    machine: &MachineProfile,
    options: &ProcessOptions,
    l: &Limits,
) -> Result<ExecutionPlan, LoweringFailure> {
    schedule.validate(l)?;
    if options.native_schedule.is_some()
        && (options.retraction_mode != RetractionMode::StationaryPairs
            || options.cooling_mode != CoolingMode::Unchanged)
    {
        return Err(fail(
            "duplicate_process_scheduler",
            "FS07 owns native travel/retraction/cooling; alternate wipe and slowdown need an explicit jointly checked schedule",
        ));
    }
    machine.validate(l)?;
    let ScheduleSource::Native { intent } = &schedule.source else {
        return Err(fail(
            "not_native_intent",
            "Observed command plans cannot be relabeled as editable native output.",
        ));
    };
    if options.planner_pressure_compensation {
        return Err(fail(
            "double_compensation",
            "This Q2 adapter owns pressure advance in firmware; planner compensation is unsupported.",
        ));
    }
    if !near(options.firmware_pressure_advance, 0.034, 1e-12) {
        return Err(fail(
            "reference_difference",
            "Pressure advance differs from the bound FS00 operating reference.",
        ));
    }
    for (name, v, max) in [
        (
            "deposition feed",
            options.deposition_feed_mm_s,
            machine.max_feed_mm_s(),
        ),
        (
            "travel feed",
            options.travel_feed_mm_s,
            machine.max_feed_mm_s(),
        ),
        (
            "acceleration",
            options.acceleration_mm_s2,
            machine.max_acceleration_mm_s2(),
        ),
        ("travel clearance", options.travel_clearance_mm, 20.),
    ] {
        if !v.is_finite() || v <= 0. || v > max {
            return Err(fail(
                "machine_limit",
                format!("Invalid {name}: {v}; captured maximum {max}."),
            ));
        }
    }
    if let Some(binding) = &options.contact_process {
        binding.verify(schedule, machine, l)?;
        if options.operating_policy.is_none() {
            return Err(fail(
                "contact_operating_policy",
                "Contact process requires the existing bound fan/operating policy.",
            ));
        }
    }
    if let Some(binding) = &options.bridge_process {
        let scheduled = options.native_schedule.as_ref().ok_or_else(|| {
            fail(
                "bridge_schedule",
                "Bridge process requires the actual native timed schedule.",
            )
        })?;
        if scheduled.profile.bridge_process.as_ref() != Some(binding)
            || options.operating_policy.is_none()
            || options.contact_process.is_some()
            || options.cooling_mode != CoolingMode::Unchanged
        {
            return Err(fail(
                "bridge_process_mismatch",
                "Bridge process must be bound before FS07 timing with unchanged cooling and operating controls.",
            ));
        }
        let mut budget = crate::planar::WorkBudget::new(&intent.manufacturing.resources())
            .map_err(|e| fail(&e.code, e.message))?;
        binding.verify(intent, &scheduled.foundation, machine, l, &mut budget)?;
    } else if intent
        .paths
        .values()
        .any(|p| p.role == crate::deposition::ExtrusionRole::Bridge)
    {
        return Err(fail(
            "bridge_process_pending",
            "Circular native Bridge paths require explicit rederived process and timed schedule.",
        ));
    }
    let material_process = super::material::resolve_source(&intent.manufacturing, machine, l)?;
    let declaration = intent.manufacturing.profiles()?;
    let park_policy = super::park::resolve_source(&intent.manufacturing, l)?;
    // Declared PRINT_START/startup heater arguments: filament profile plus the
    // explicit plate kind; with no plate kind the captured reference values
    // are carried and the blocking plate_kind_undeclared row is raised below.
    let startup_arguments =
        super::startup::resolve_arguments(&intent.manufacturing, options.plate_kind, machine, l)?;
    if options.operating_policy.is_none()
        && (options.retraction_mode != RetractionMode::StationaryPairs
            || options.cooling_mode != CoolingMode::Unchanged)
    {
        return Err(fail(
            "missing_operating_policy",
            "Wipe/cooling modes require the bound operating policy.",
        ));
    }
    if let Some(operating) = &options.operating_policy {
        let resolved = super::operating::resolve_source(&intent.manufacturing, machine, l)?;
        if operating != &resolved {
            return Err(fail(
                "operating_policy_changed",
                "Operating policy differs from its frozen profile fields or captured machine binding.",
            ));
        }
        if options.retraction_mode == RetractionMode::PathBackedWipe && operating.wipe.is_none() {
            return Err(fail(
                "missing_wipe_evidence",
                "Path-backed wipe requires the exact retained effective settings and compatible source profiles.",
            ));
        }
        // FS02 currently produces deposition-only native schedules. Keep this
        // explicit gate when FS07 gains travel/process scheduling: it must own
        // those events, rather than acquire a second set here during formatting.
        if schedule.events.iter().any(|e| {
            !matches!(e.kind, EventKind::Motion)
                || e.spans.is_empty()
                || !e.volumes.desired_mm3.is_some_and(|v| v > 0.)
        }) {
            return Err(fail(
                "already_scheduled_process",
                "This preparer only adds controls to deposition-only intent; an ordered process schedule needs direct lowering.",
            ));
        }
    }
    let refs = declaration.layer_policy.ok_or_else(|| {
        fail(
            "sampling_only",
            "Geometry sampling slabs lack a source-bound executable layer policy.",
        )
    })?;
    let mut budget = crate::planar::WorkBudget::new(intent.manufacturing.resources())
        .map_err(|e| fail(&e.code, e.message))?;
    let policy = crate::planar::resolve_layer_policy(
        &declaration.machine,
        &declaration.process,
        refs,
        &mut budget,
    )
    .map_err(|e| fail(&e.code, e.message))?;
    let first = schedule
        .events
        .first()
        .and_then(|e| e.stratum.as_ref())
        .ok_or_else(|| {
            fail(
                "empty_plan",
                "At least one native deposition stratum is required.",
            )
        })?;
    if !near(first.height_mm, policy.first_height_mm, 1e-9)
        || !near(first.top_z_mm, first.height_mm, 1e-9)
    {
        return Err(fail(
            "first_layer_mismatch",
            "First deposition slab must start at the plate and use the resolved first-layer height.",
        ));
    }
    for event in &schedule.events {
        let s = event.stratum.as_ref().unwrap();
        if s.height_mm < policy.minimum_height_mm - 1e-12
            || s.height_mm > policy.maximum_height_mm + 1e-12
            || event.tool != Some(0)
            || event.material_id.as_deref() != Some(&declaration.material.id)
        {
            return Err(fail(
                "unsupported_process",
                "Native path has an out-of-policy layer, material, or tool; this adapter supports one declared material on T0.",
            ));
        }
    }
    let object_markers = super::objects::policy(schedule, machine)?;
    let startup = super::startup::commands(schedule, machine, &startup_arguments)?;
    let startup_text = startup
        .iter()
        .map(|(_, s, _)| s.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let imported = import_reader(
        startup_text.as_bytes(),
        &ImportOptions {
            dialect: Dialect::Qidi,
            filament_diameter_mm: BTreeMap::from([(0, machine.filament_diameter_mm())]),
            limits: l.clone(),
            ..ImportOptions::default()
        },
    )?;
    let mut events = Vec::new();
    let mut origins = Vec::new();
    for mut event in imported.events {
        let line = event.source_line.unwrap();
        let mut o = origin(Phase::Startup);
        o.reference_line = startup[line - 1].0;
        event.object_id = startup[line - 1].2.clone();
        if event.object_id.is_some() {
            // This definition is generated from immutable native geometry, not
            // a command located in the retained donor startup.
            event.source_line = None;
            event.volumes = Volumes {
                desired_mm3: Some(0.),
                commanded_mm3: Some(0.),
                deposited_command_mm3: Some(0.),
                simulated_delivered_mm3: None,
            };
            event.diagnostics.push("Conservative scheduled-material XY bounding rectangle for KAMP probing; not exact object shape or an exclusion-mask claim.".into());
        }
        append(&mut events, &mut origins, event, o);
    }
    for command in [
        "G21".to_string(),
        "G90".into(),
        "M83".into(),
        "G92 E0".into(),
        "M220 S100".into(),
        "M221 S100".into(),
        format!("M204 S{}", options.acceleration_mm_s2),
        format!(
            "SET_PRESSURE_ADVANCE ADVANCE={} SMOOTH_TIME=0.03",
            options.firmware_pressure_advance
        ),
        "M106 S0".into(),
        "M106 P2 S0".into(),
        "M106 P3 S255".into(),
    ] {
        append(
            &mut events,
            &mut origins,
            state(&command, l)?,
            origin(Phase::Reset),
        );
    }
    // This explicit endpoint follows the retained prime sequence. Its physical
    // frame is still conditional on PRINT_START; that uncertainty is not erased.
    let mut position = PointMm([158., 2.5, 1.]);
    let clearance = schedule
        .events
        .iter()
        .flat_map(|e| e.spans.iter())
        .flat_map(|s| [s.start.0[2], s.end.0[2]])
        .fold(1., f64::max)
        + options.travel_clearance_mm;
    let mut layer = 0usize;
    let mut previous_z = None;
    // Reset commands above establish these exact nominal channel states.
    let mut fans = BTreeMap::from([(0u32, 0.), (2, 0.), (3, 1.)]);
    let mut history = Vec::<usize>::new();
    let mut wipe_findings = Vec::new();
    for (source_index, source) in schedule.events.iter().enumerate() {
        let mut needs_start = source_index == 0
            || !super::objects::same_visit(&schedule.events[source_index - 1], source);
        let z = source.stratum.as_ref().unwrap().top_z_mm;
        let new_layer = previous_z != Some(z);
        if new_layer {
            layer += 1;
            let mut e = state(&format!("SET_PRINT_STATS_INFO CURRENT_LAYER={layer}"), l)?;
            e.layer = layer;
            append(&mut events, &mut origins, e, origin(Phase::Layer));
        }
        if let Some(operating) = &options.operating_policy {
            if previous_z.is_some_and(|prior| z < prior) {
                return Err(fail(
                    "operating_layer_order",
                    "AscendingDistinctTopZ fan policy cannot be applied to a descending native deposition order.",
                ));
            }
            for (channel, fraction) in operating.fans.for_layer(layer) {
                if fans.insert(channel, fraction) != Some(fraction) {
                    let mut event = control(source, layer);
                    event.kind = EventKind::Fan { channel, fraction };
                    event.raw_command = Some(format!("M106 P{channel} S{:.9}", fraction * 255.));
                    event.timing = Timing::OrderedState;
                    event.diagnostics.push("Ordered nominal fan target; spin-up and thermal response duration remain unknown.".into());
                    let mut o = origin(Phase::Cooling);
                    o.native_path = Some(source.id.clone());
                    append(&mut events, &mut origins, event, o);
                }
            }
        }
        // Same-Z object changes enter the incoming object before retracting
        // along the outgoing object's history (reference 104-112). Layer
        // changes retract before START (reference 171-199). Physical paths and
        // their source-object attribution do not change with this command scope.
        if needs_start && !new_layer {
            let (e, o) = super::objects::boundary(source, layer, true);
            append(&mut events, &mut origins, e, o);
            needs_start = false;
        }
        previous_z = Some(z);
        for (i, span) in source.spans.iter().enumerate() {
            if position != span.start {
                let retract = options
                    .operating_policy
                    .as_ref()
                    .map(|p| &p.retraction)
                    .filter(|r| {
                        let xy = (span.start.0[0] - position.0[0])
                            .hypot(span.start.0[1] - position.0[1]);
                        xy >= r.minimum_xy_travel_mm || (new_layer && i == 0 && r.on_layer_change)
                    });
                if let Some(r) = retract {
                    let mut stationary = r.length_mm;
                    if options.retraction_mode == RetractionMode::PathBackedWipe {
                        let w = options
                            .operating_policy
                            .as_ref()
                            .unwrap()
                            .wipe
                            .as_ref()
                            .unwrap();
                        let wiped = wipe(
                            &events,
                            &origins,
                            &history,
                            w,
                            r,
                            machine.filament_area_mm2(),
                        );
                        let history_length = history
                            .iter()
                            .map(|&j| distance(events[j].spans[0].start, events[j].spans[0].end))
                            .sum::<f64>();
                        if history_length > 0. && history_length < w.distance_mm {
                            wipe_findings.push(format!("operating_policy/short_history: before {} span {i}, available history {history_length} mm is shorter than {} mm. {}", source.id, w.distance_mm, w.short_history_scope));
                        }
                        if !wiped.is_empty() {
                            stationary *= 1. - w.distributed_fraction;
                            for (e, o) in wiped {
                                position = e.spans[0].end;
                                append(&mut events, &mut origins, e, o);
                            }
                        }
                    }
                    let mut o = origin(Phase::Retract);
                    o.native_path = Some(source.id.clone());
                    o.native_span = Some(i);
                    append(
                        &mut events,
                        &mut origins,
                        extruder(
                            source,
                            layer,
                            -stationary,
                            r.retract_feed_mm_s,
                            machine.filament_area_mm2(),
                        ),
                        o,
                    );
                }
                history.clear();
                if needs_start {
                    let (e, o) = super::objects::boundary(source, layer, true);
                    append(&mut events, &mut origins, e, o);
                    needs_start = false;
                }
                for next in [
                    PointMm([position.0[0], position.0[1], clearance]),
                    PointMm([span.start.0[0], span.start.0[1], clearance]),
                    span.start,
                ] {
                    if position != next {
                        let vertical = position.0[2] != next.0[2];
                        append(
                            &mut events,
                            &mut origins,
                            travel(
                                position,
                                next,
                                if vertical {
                                    options.travel_feed_mm_s.min(machine.max_z_feed_mm_s())
                                } else {
                                    options.travel_feed_mm_s
                                },
                            ),
                            origin(Phase::Travel),
                        );
                        position = next;
                    }
                }
                if let Some(r) = retract {
                    let mut o = origin(Phase::Recover);
                    o.native_path = Some(source.id.clone());
                    o.native_span = Some(i);
                    append(
                        &mut events,
                        &mut origins,
                        extruder(
                            source,
                            layer,
                            r.length_mm,
                            r.recover_feed_mm_s,
                            machine.filament_area_mm2(),
                        ),
                        o,
                    );
                }
            }
            if needs_start {
                let (e, o) = super::objects::boundary(source, layer, true);
                append(&mut events, &mut origins, e, o);
                needs_start = false;
            }
            let mut event = source.clone();
            event.layer = layer;
            event.spans = vec![span.clone()];
            event.feed_mm_s = Some(super::contact::feed(
                options,
                &intent.paths[&source.id],
                material_process.as_ref(),
            )?);
            let volume = span.volumes.desired_mm3.ok_or_else(|| {
                fail(
                    "missing_volume",
                    "Native span needs declared desired volume.",
                )
            })?;
            event.volumes = Volumes {
                desired_mm3: Some(volume),
                commanded_mm3: Some(
                    volume
                        * material_process
                            .as_ref()
                            .map_or(1., |p| p.filament_flow_ratio),
                ),
                deposited_command_mm3: Some(
                    volume
                        * material_process
                            .as_ref()
                            .map_or(1., |p| p.filament_flow_ratio),
                ),
                simulated_delivered_mm3: None,
            };
            event.spans[0].volumes = event.volumes.clone();
            // A new complete ring owns its own forward wipe; a completed ring
            // must not be prepended to a following open path at the same seam.
            if i == 0
                && ((source.spans.len() >= 3
                    && source.spans[0].start == source.spans.last().unwrap().end)
                    || history_closed(&events, &origins, &history))
            {
                history.clear();
            }
            if history.last().is_some_and(|&prior| {
                events[prior].object_id != event.object_id
                    || events[prior].spans[0].end != span.start
            }) {
                history.clear();
            }
            history.push(events.len());
            append(
                &mut events,
                &mut origins,
                event,
                CommandOrigin {
                    phase: Phase::Deposition,
                    native_path: Some(source.id.clone()),
                    native_span: Some(i),
                    reference_line: None,
                },
            );
            position = span.end;
        }
        if schedule
            .events
            .get(source_index + 1)
            .is_none_or(|next| !super::objects::same_visit(source, next))
        {
            let (e, o) = super::objects::boundary(source, layer, false);
            append(&mut events, &mut origins, e, o);
        }
    }
    // The reference retracts after its final deposition before the end
    // template. Use native history, never the donor's object coordinates.
    // Generate this before slowdown so wiping retains the planned feed.
    if options.retraction_mode == RetractionMode::PathBackedWipe {
        let policy = options.operating_policy.as_ref().unwrap();
        let w = policy.wipe.as_ref().unwrap();
        let r = &policy.retraction;
        let last = *history
            .last()
            .ok_or_else(|| fail("terminal_wipe", "No final deposition history."))?;
        let source = events[last].clone();
        let mut o = origins[last].clone();
        let history_length = history
            .iter()
            .map(|&i| distance(events[i].spans[0].start, events[i].spans[0].end))
            .sum::<f64>();
        let wiped = wipe(
            &events,
            &origins,
            &history,
            w,
            r,
            machine.filament_area_mm2(),
        );
        if history_length < w.distance_mm {
            wipe_findings.push(format!("operating_policy/terminal_wipe: final history {history_length} mm is shorter than {} mm. {}", w.distance_mm, w.short_history_scope));
        }
        let remainder = if wiped.is_empty() {
            r.length_mm
        } else {
            r.length_mm * (1. - w.distributed_fraction)
        };
        for (e, origin) in wiped {
            append(&mut events, &mut origins, e, origin);
        }
        o.phase = Phase::Retract;
        append(
            &mut events,
            &mut origins,
            extruder(
                &source,
                source.layer,
                -remainder,
                r.retract_feed_mm_s,
                machine.filament_area_mm2(),
            ),
            o,
        );
    }
    let terminal_lift = if options.retraction_mode == RetractionMode::PathBackedWipe {
        let (declaration, commands) = super::lift::generate(
            &events,
            &origins,
            options.operating_policy.as_ref().unwrap(),
            machine,
            l,
        )?;
        for (event, origin) in commands {
            append(&mut events, &mut origins, event, origin);
        }
        Some(declaration)
    } else {
        None
    };
    // The captured pre-template shutdown is ordered after the final native
    // wipe/remainder. Make the implicit part-fan P0 explicit in emitted bytes;
    // the captured M106 mapping is independently checked during output audit.
    let last_deposition = events
        .iter()
        .zip(&origins)
        .rfind(|(_, o)| o.phase == Phase::Deposition)
        .map(|(e, _)| e.clone())
        .ok_or_else(|| fail("empty_plan", "No deposition before terminal fan shutdown."))?;
    for (line, channel) in [(5410, 0), (5411, 2)] {
        let raw = machine
            .reference_gcode
            .lines()
            .nth(line - 1)
            .ok_or_else(|| {
                fail(
                    "terminal_shutdown",
                    "Missing captured terminal fan command.",
                )
            })?;
        let declared = state(raw, l)?;
        if declared.kind
            != (EventKind::Fan {
                channel,
                fraction: 0.,
            })
        {
            return Err(fail(
                "terminal_shutdown",
                "Captured terminal fan target differs.",
            ));
        }
        let mut event = control(&last_deposition, last_deposition.layer);
        event.kind = declared.kind;
        event.raw_command = Some(format!("M106 P{channel} S0"));
        event.timing = Timing::OrderedState;
        event.diagnostics.push("Ordered terminal fan-off target from the captured Q2 reference; spin-down duration and thermal response remain unknown.".into());
        let mut o = origin(Phase::Cooling);
        o.reference_line = Some(line);
        append(&mut events, &mut origins, event, o);
    }
    let cooling_findings = if options.cooling_mode == CoolingMode::ProfileSlowdown {
        let c = &options.operating_policy.as_ref().unwrap().cooling;
        if !c.enabled || c.preserve_outer_wall_speed {
            return Err(fail(
                "unsupported_cooling",
                "Bound material must request cooling slowdown and allow slowing outer walls; role exceptions are not inferred.",
            ));
        }
        if material_process.is_some() {
            super::contact::slow_down(&mut events, &origins, options, c)
        } else {
            slow_down(&mut events, &origins, c)
        }
    } else {
        Vec::new()
    };
    // Keep reference end actions (including unload and shutdown) in the view.
    // Z park commands are explicitly specialized to the new object's extent.
    let top = schedule
        .events
        .iter()
        .filter_map(|e| e.stratum.as_ref().map(|s| s.top_z_mm))
        .fold(0., f64::max);
    for (line, command) in park_policy.ending(top, machine)? {
        let mut o = origin(Phase::Ending);
        o.reference_line = Some(line);
        append(&mut events, &mut origins, state(&command, l)?, o);
    }
    if events.len() > l.max_events {
        return Err(fail("budget_exceeded", "Execution event budget exceeded."));
    }
    let bounds = machine.motion_bounds();
    for (e, o) in events.iter().zip(&origins).filter(|(_, o)| {
        matches!(
            o.phase,
            Phase::Travel | Phase::Deposition | Phase::Wipe | Phase::Lift
        )
    }) {
        for s in &e.spans {
            for p in [s.start, s.end] {
                for axis in 0..3 {
                    if !p.0[axis].is_finite()
                        || p.0[axis] < bounds.min.0[axis]
                        || p.0[axis] > bounds.max.0[axis]
                    {
                        return Err(fail(
                            "out_of_bounds",
                            format!("{} {:?} exceeds captured motion limits", e.id, o.phase),
                        ));
                    }
                }
            }
        }
    }
    // FS03 row severity inventory (PLAN-DRAFT I10, PLAN-AMENDMENTS §5,
    // DIAGNOSIS B14). Every row a package carries is classified here by its
    // SOURCE, never by omission; `audit::fs03_row_severity()` publishes the
    // same inventory in every audit report so a reader can check it.
    //
    // BLOCKING (`unresolved`: `complete` stays false, the package is never
    // selection-eligible):
    //   plate_kind_undeclared      no declared plate kind; the captured
    //                              reference start arguments are carried
    //   operating_policy/*         unqualified operating differences and
    //                              findings (cooling, wipe, terminal actions,
    //                              terminal lift, z_hop)
    //   contact_process/*, bridge_process/scope
    //   material_process           unbound: no captured material conversion/
    //                              cap outside the exact captured profile
    //                              triple; bound: the unconditional donor-
    //                              parity scope row (pre-I10, kept blocking)
    //   object_exclusion_execution unconditional pre-I10 row on the installed
    //                              exclude_object module's runtime behaviour
    //                              (kept blocking; the marker BYTES are also
    //                              checked in objects::audit)
    //   native_schedule/*          rows apply_to_execution appends
    //   coverage rows              feature-mapping reclip (audit.rs)
    //   reference_difference/*     unqualified machine-consequential rows of
    //                              the FS00 comparison (comparison.rs)
    //   every audit refusal        geometry, extrusion/reset modes, E
    //                              accounting, fan channels, object marker
    //                              bytes, first-layer Z/height, feed and
    //                              acceleration, travel and deposition bounds,
    //                              temperatures and PRINT_START arguments,
    //                              exact-file identity (audit.rs)
    //
    // ADVISORY (`advisory`: reported with the package, never a blocker) --
    // exactly the rows whose leading text is an `audit::FS03_ADVISORY_ROWS`
    // prefix (`audit::fs03_advisory_family`): the captured macro blanket
    // row, the effects.rs runtime-effect barriers (G28, Z_TILT_ADJUST,
    // BED_MESH_CALIBRATE, overridden or template-called macros), the opaque
    // PRINT_START/PRINT_END branches, the runtime-input / BED_MESH_CLEAR /
    // BEEP / set_zoffset rows the same expansion attaches, Box extension
    // commands without FS02 semantics, and the lexical inventory's missing
    // implementations and runtime-resolved template calls. Classification is
    // fail-closed: a machine-action row with no advisory prefix is BLOCKING,
    // and so is every capture-integrity finding of the lexical inventory
    // (`machine_inventory/inventory_findings`), because an unbounded macro
    // text has effects that are not even enumerable.
    //   temperature_layer_schedule the declared other-layer bed/nozzle target
    //                              differs from the initial-layer target and
    //                              no layer-change heater command is emitted
    //
    // The macro text is emitted verbatim as opaque events with declared
    // timing uncertainty; no advisory row is a machine-consequential check.
    // The two unconditional pre-I10 rows above are not checks either, but
    // demoting them is outside I10's binding list; they are named in the
    // published inventory so that decision is visible, not silent.
    let mut advisory = vec!["Captured PRINT_START/PRINT_END and Box binary-extension effects are unresolved; the macro text is emitted verbatim as opaque events with declared timing uncertainty, which establishes no physical dispatch eligibility.".to_string()];
    let mut unresolved: Vec<String> = Vec::new();
    if options.plate_kind.is_none() {
        let c = &startup_arguments.captured_reference;
        unresolved.push(format!(
            "plate_kind_undeclared: no plate kind (cool|hot|textured) is declared, so the captured FS00 reference PRINT_START arguments BED={} HOTEND={} CHAMBER={} (reference line {}) are carried instead of profile-generated values; the package is not selection-eligible until the request names the plate (bead 3dp-ayt).",
            super::startup::temperature_text(c.bed_c),
            super::startup::temperature_text(c.hotend_c),
            super::startup::temperature_text(c.chamber_c),
            c.reference_line
        ));
    }
    // The declared profile's other-layer targets must be what the file holds
    // after the first layer; native lowering emits no layer-change heater
    // command, so a profile whose other-layer target differs is blocked.
    for difference in &startup_arguments.layer_schedule_differences {
        unresolved.push(format!("temperature_layer_schedule: {difference}"));
    }
    if let Some(operating) = &options.operating_policy {
        unresolved.extend(
            operating
                .unresolved
                .iter()
                .filter(|s| {
                    !(options.retraction_mode == RetractionMode::PathBackedWipe
                        && s.starts_with("operating_policy/wipe:"))
                        && !(options.cooling_mode == CoolingMode::ProfileSlowdown
                            && s.starts_with("operating_policy/cooling_time:"))
                })
                .cloned(),
        );
    }
    if let Some(binding) = &options.bridge_process {
        unresolved.push(format!("bridge_process/scope: {}", binding.scope));
    }
    if let Some(binding) = &options.contact_process {
        unresolved.push(if binding.selected_walls.is_empty() {
            "contact_process/scope: selected straight contact-bottom fill uses fixed captured rounded flow, material conversion and cooling eligibility. Contact walls, internal/thick bridges, sublayer factors and donor-wide process/physical parity remain unqualified."
        } else {
            "contact_process/scope: selected straight contact-bottom fill or wall fragments use fixed captured rounded flow, material conversion and cooling eligibility. Full-contour wall process, internal/thick bridges, sublayer factors and donor-wide process/physical parity remain unqualified."
        }.into());
        for witness in &binding.foundation.models {
            if !binding.selected_fill.contains_key(&witness.path_id)
                && !binding.selected_walls.contains_key(&witness.path_id)
            {
                unresolved.push(if binding.selected_walls.is_empty() {
                    format!("contact_process/pending: foundation path {} has no selected contact-bottom fill process; its wall/other branch remains pending.",witness.path_id)
                } else {
                    format!("contact_process/pending: foundation path {} has no selected contact-bottom fill/wall process; its other branch remains pending.",witness.path_id)
                });
            }
        }
    }
    if material_process.is_none() {
        unresolved.push("material_process: native material conversion/cap is unqualified outside the exact captured input-profile scope.".into());
    } else {
        // Unconditional, pre-I10 blocking row (see the inventory above): kept
        // blocking under PLAN-AMENDMENTS §5 "nothing else is demoted".
        unresolved.push("material_process: captured shared conversion is applied once; extra sublayer factors and donor-wide first/top/role process parity remain unqualified.".into());
    }
    unresolved.extend(cooling_findings);
    unresolved.extend(wipe_findings);
    if options.retraction_mode == RetractionMode::PathBackedWipe {
        unresolved.push("operating_policy/terminal_actions: native terminal wipe, G17/spiral command and fan shutdown do not resolve installed object-cancellation behavior, vendor firmware effects or installed arc/P/segmentation semantics at reference lines 5407-5408. Source-rule derivation is not execution parity; FS07 swept-head clearance remains separate future work.".into());
        if let Some(lift) = &terminal_lift {
            let rise = lift.end_mm.0[2] - lift.start_mm.0[2];
            let length = (std::f64::consts::TAU * lift.radius_mm).hypot(rise);
            let z_component = lift.requested_feed_mm_s * rise / length;
            unresolved.push(format!("operating_policy/terminal_lift_execution: requested source feed F{:.3} is retained. The ideal helix Z component is {z_component:.9} mm/s; the captured Z limit is {:.9} mm/s. Enforcement, executed feed, timing, swept-head clearance and selection eligibility remain unresolved.", lift.requested_feed_mm_s * 60., machine.max_z_feed_mm_s()));
        }
    }
    fs03_inventory_rows(&machine.macro_evidence(), &mut advisory, &mut unresolved);
    let mut machine_actions = Vec::new();
    let mut effect_count = 0usize;
    for (i, (event, origin)) in events.iter().zip(&origins).enumerate() {
        if !matches!(
            origin.phase,
            Phase::Startup | Phase::Ending | Phase::Reset | Phase::Cooling | Phase::Layer
        ) {
            continue;
        }
        let action = resolve_machine_command(machine, event.raw_command.as_ref().unwrap(), l)?;
        effect_count = effect_count
            .checked_add(action.effects.len())
            .ok_or_else(|| fail("budget_exceeded", "Macro effect count overflow."))?;
        if effect_count > l.max_events {
            return Err(fail(
                "budget_exceeded",
                "Resolved machine effects exceed event budget.",
            ));
        }
        fs03_action_rows(&action.unresolved, &mut advisory, &mut unresolved);
        machine_actions.push((i, action));
    }
    // Unconditional, pre-I10 blocking row (see the inventory above): kept
    // blocking under PLAN-AMENDMENTS §5 "nothing else is demoted".
    unresolved.push("object_exclusion_execution: native command ranges and explicit pin identities do not qualify the unknown installed exclude_object implementation or runtime excluded-object state. Cancelling a pin can invalidate its declared model contact; no automatic dependency cancellation is established.".into());
    let mut p = ExecutionPlan {
        schema: "3dp/machine-execution-plan/2".into(),
        sha256: String::new(),
        implementation_sha256: implementation_sha256(),
        schedule: schedule.clone(),
        machine: machine.clone(),
        options: options.clone(),
        material_process,
        park_policy,
        terminal_lift,
        object_markers,
        runtime_assumptions: runtime::assumptions(machine),
        startup_arguments,
        events,
        origins,
        machine_actions,
        unresolved,
        advisory,
    };
    if options.native_schedule.is_some() {
        crate::native_schedule::apply_to_execution(&mut p, l)
            .map_err(|e| fail(&e.code, e.message))?;
    }
    p.sha256 = p.content_hash()?;
    Ok(p)
}

/// FS03 severity of the lexical macro inventory rows (see the inventory in
/// `prepare`): missing implementations and runtime-resolved template calls
/// are advisory captured macro effects; every capture-integrity finding is
/// BLOCKING, because an inventory that could not bound the macro text cannot
/// enumerate its effects.
fn fs03_inventory_rows(
    macro_evidence: &serde_json::Value,
    advisory: &mut Vec<String>,
    unresolved: &mut Vec<String>,
) {
    for missing in macro_evidence["missing_implementations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        advisory.push(format!(
            "Missing machine implementation: {}",
            missing
                .as_str()
                .map_or_else(|| missing.to_string(), str::to_owned)
        ));
    }
    for finding in macro_evidence["unresolved_template_calls"]
        .as_array()
        .into_iter()
        .flatten()
    {
        advisory.push(format!(
            "machine_inventory/unresolved_template_calls: {finding}"
        ));
    }
    for finding in macro_evidence["inventory_findings"]
        .as_array()
        .into_iter()
        .flatten()
    {
        unresolved.push(format!("machine_inventory/inventory_findings: {finding}"));
    }
}

/// FS03 severity of one resolved machine action's rows. Fail-closed: a row is
/// advisory only if it starts with an `audit::FS03_ADVISORY_ROWS` prefix; any
/// other row, including a new or reworded one, is blocking.
fn fs03_action_rows(rows: &[String], advisory: &mut Vec<String>, unresolved: &mut Vec<String>) {
    for row in rows {
        if super::audit::fs03_advisory_family(row).is_some() {
            advisory.push(row.clone());
        } else {
            unresolved.push(row.clone());
        }
    }
}

#[cfg(test)]
mod fs03_row_severity_tests {
    use super::*;

    #[test]
    fn inventory_integrity_findings_block_and_macro_effects_are_advisory() {
        let evidence = json!({
            "missing_implementations": ["BOX_EXTRAS"],
            "unresolved_template_calls": [{"command":"{macro}","line":3}],
            "inventory_findings": [
                {"code":"inventory_budget_exceeded","source_section":"config","line_start":1,"line_end":1,"message":"limit"},
                {"code":"ambiguous_macro_name","source_section":"gcode_macro Beep","line_start":1,"line_end":1,"message":"case"}
            ]
        });
        let (mut advisory, mut unresolved) = (Vec::new(), Vec::new());
        fs03_inventory_rows(&evidence, &mut advisory, &mut unresolved);
        assert_eq!(
            advisory,
            vec![
                "Missing machine implementation: BOX_EXTRAS".to_string(),
                format!(
                    "machine_inventory/unresolved_template_calls: {}",
                    json!({"command":"{macro}","line":3})
                ),
            ]
        );
        assert_eq!(unresolved.len(), 2);
        for row in &unresolved {
            assert!(row.starts_with("machine_inventory/inventory_findings: "));
            assert_eq!(super::super::audit::fs03_advisory_family(row), None);
        }
        assert!(unresolved[0].contains("inventory_budget_exceeded"));
        assert!(unresolved[1].contains("ambiguous_macro_name"));
        for row in &advisory {
            assert!(super::super::audit::fs03_advisory_family(row).is_some());
        }
    }

    #[test]
    fn machine_action_rows_are_advisory_only_by_an_explicit_prefix() {
        let rows = vec![
            "Unresolved captured runtime macro/geometry effects: G28".to_string(),
            "Unresolved captured runtime macro/geometry effects: Z_TILT_ADJUST".to_string(),
            "Unresolved captured runtime macro/geometry effects: BED_MESH_CALIBRATE".to_string(),
            "PRINT_END has runtime idle-timeout/offset/Box branches; x".to_string(),
            "Captured runtime inputs are explicit offline assumptions and y".to_string(),
            // Not a named advisory family: stays blocking.
            "Existing vendor firmware blocker".to_string(),
            "unresolved captured runtime macro/geometry effects: G28".to_string(),
            " Unresolved captured runtime macro/geometry effects: G28".to_string(),
        ];
        let (mut advisory, mut unresolved) = (Vec::new(), Vec::new());
        fs03_action_rows(&rows, &mut advisory, &mut unresolved);
        assert_eq!(advisory, rows[..5].to_vec());
        assert_eq!(unresolved, rows[5..].to_vec());
    }
}

pub(super) fn metadata(e: &Event) -> serde_json::Value {
    json!({"id":e.id,"object":e.object_id,"role":e.extrusion_role,"material":e.material_id,"tool":e.tool,"stratum":e.stratum,"profile":e.profile,"memberships":e.spans.iter().map(|s|&s.memberships).collect::<Vec<_>>()})
}
fn attributed_metadata(e: &Event, plan: &ExecutionPlan, o: &CommandOrigin) -> serde_json::Value {
    let mut meta = metadata(e);
    if let Some(purpose) = super::purpose::native_purpose(plan, o) {
        meta["native_purpose"] = json!(purpose);
    }
    if let Some(process) = super::contact::attribution(&plan.options, o) {
        meta["process"] = json!(process);
    }
    meta
}

pub fn emit(plan: &ExecutionPlan, l: &Limits) -> Result<LoweredOutput, LoweringFailure> {
    plan.validate(l)?;
    emit_body(plan, l)
}

fn emit_body(plan: &ExecutionPlan, l: &Limits) -> Result<LoweredOutput, LoweringFailure> {
    let mut text = String::from("; FSlicer native linear output / command-subspans v1\n");
    let mut commands = Vec::new();
    let mut line = 2;
    let mut residual = 0.;
    let mut wipe_residual = 0.;
    for (index, (e, o)) in plan.events.iter().zip(&plan.origins).enumerate() {
        let native = matches!(o.phase, Phase::Travel | Phase::Deposition | Phase::Wipe);
        let control = matches!(
            o.phase,
            Phase::Cooling | Phase::Retract | Phase::Recover | Phase::Lift | Phase::ObjectBoundary
        );
        if native || control {
            text.push_str(&format!(
                "; FSLICER_META {}\n",
                serde_json::to_string(&attributed_metadata(e, plan, o))
                    .map_err(|x| fail("invalid_document", x.to_string()))?
            ));
            line += 1;
            if o.phase == Phase::Deposition {
                if let Some(role) = super::purpose::feature(plan, o, e) {
                    text.push_str(&format!("; FEATURE: {role}\n"));
                    line += 1;
                }
                text.push_str(&format!(
                    "; WIDTH:{}\n; HEIGHT:{}\n; LAYER_HEIGHT:{}\n",
                    e.profile.width.as_ref().unwrap().value_mm,
                    e.profile.extrusion_height.as_ref().unwrap().value_mm,
                    e.profile.stratum_height.as_ref().unwrap().value_mm
                ));
                line += 3;
            }
        }
        let command = if native {
            let end = e.spans[0].end;
            let mut c = format!(
                "G1 X{:.6} Y{:.6} Z{:.6} F{:.6}",
                end.0[0],
                end.0[1],
                end.0[2],
                e.feed_mm_s.unwrap() * 60.
            );
            if o.phase == Phase::Deposition {
                let extrusion =
                    e.volumes.commanded_mm3.unwrap() / plan.machine.filament_area_mm2() + residual;
                let rounded = (extrusion * 1e9).round() / 1e9;
                residual = extrusion - rounded;
                c.push_str(&format!(" E{rounded:.9}"));
            } else if o.phase == Phase::Wipe {
                let extrusion = e.volumes.commanded_mm3.unwrap() / plan.machine.filament_area_mm2()
                    + wipe_residual;
                let rounded = (extrusion * 1e9).round() / 1e9;
                wipe_residual = extrusion - rounded;
                c.push_str(&format!(" E{rounded:.9}"));
            }
            c
        } else {
            if o.phase == Phase::Recover {
                wipe_residual = 0.;
            }
            e.raw_command.clone().ok_or_else(|| {
                fail(
                    "missing_command",
                    "Machine state lacks its predeclared command.",
                )
            })?
        };
        if command.len() > l.max_line_bytes {
            return Err(fail(
                "budget_exceeded",
                "Emitted command exceeds line byte budget.",
            ));
        }
        commands.push(CommandSpan {
            native_purpose: super::purpose::native_purpose(plan, o).cloned(),
            process: super::contact::attribution(&plan.options, o),
            line,
            event_index: index,
            event_id: e.id.clone(),
            origin: o.clone(),
            event: e.clone(),
        });
        text.push_str(&command);
        text.push('\n');
        line += 1;
        if text.len() as u64 > l.max_input_bytes || line > l.max_lines {
            return Err(fail(
                "budget_exceeded",
                "Emitted command bytes/lines exceed budget.",
            ));
        }
    }
    if text.lines().any(|line| line.len() > l.max_line_bytes) {
        return Err(fail(
            "budget_exceeded",
            "Emitted metadata exceeds line byte budget.",
        ));
    }
    let mut sidecar = Sidecar {
        schema: "3dp/command-subspans/1".into(),
        sha256: String::new(),
        execution_sha256: plan.sha256.clone(),
        gcode_sha256: evidence::digest_bytes(text.as_bytes()),
        commands,
    };
    sidecar.sha256 = sidecar.content_hash()?;
    Ok(LoweredOutput {
        gcode: text,
        sidecar,
    })
}
