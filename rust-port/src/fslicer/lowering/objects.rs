//! Native object command ranges, not recovered donor identity or cancellation
//! qualification. DEFINE rectangles are independently audited in startup.rs.
use super::fail;
use super::*;
use crate::deposition::{
    Event, EventKind, ExtrusionRole, GeometryStatus, LocalProfile, ObjectIdentity, ObjectRole,
    ScheduleSource, ScheduledPlan, Timing, Volumes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectMarkerBinding {
    pub object: ObjectIdentity,
    /// ASCII digest of the complete native UTF-8 ID, never raw user G-code.
    pub firmware_name: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectMarkerPolicy {
    pub bindings: Vec<ObjectMarkerBinding>,
    pub source: Value,
}

pub(super) fn policy(
    s: &ScheduledPlan,
    m: &MachineProfile,
) -> Result<ObjectMarkerPolicy, LoweringFailure> {
    let ScheduleSource::Native { intent } = &s.source else {
        return Err(fail(
            "object_association",
            "Object markers require frozen native intent.",
        ));
    };
    let config = m.capture["config"]
        .get("exclude_object")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            fail(
                "object_configuration",
                "Captured exclude_object section is absent.",
            )
        })?;
    for command in [
        "EXCLUDE_OBJECT_DEFINE",
        "EXCLUDE_OBJECT_START",
        "EXCLUDE_OBJECT_END",
    ] {
        if m.capture["config"]
            .get(format!("gcode_macro {command}"))
            .is_some()
        {
            return Err(fail(
                "object_configuration",
                "An overridden object command needs its own captured effects.",
            ));
        }
    }
    let mut objects = BTreeMap::new();
    for event in &s.events {
        let id = event
            .object_id
            .as_ref()
            .ok_or_else(|| fail("object_association", "Native path has no object identity."))?;
        let object = intent.objects.iter().find(|o| &o.id == id).ok_or_else(|| {
            fail(
                "object_association",
                "Scheduled object has no immutable identity.",
            )
        })?;
        // A donor support label does not associate generated support with the
        // model it supports. FS01 explicitly binds independently designed pins.
        let supported_role = match object.role {
            ObjectRole::FinishedModel => matches!(
                event.extrusion_role,
                ExtrusionRole::Model | ExtrusionRole::Bridge
            ),
            ObjectRole::SacrificialPin => matches!(
                event.extrusion_role,
                ExtrusionRole::Model
                    | ExtrusionRole::Bridge
                    | ExtrusionRole::Support
                    | ExtrusionRole::SupportInterface
            ),
            ObjectRole::Auxiliary => {
                intent.auxiliary.is_some() && event.extrusion_role == ExtrusionRole::Auxiliary
            }
            _ => false,
        };
        if !supported_role {
            return Err(fail(
                "unsupported_object_association",
                format!(
                    "Object {id:?}: only explicit finished-model paths, separately declared sacrificial pins and replay-admitted auxiliary paths have supported native exclusion association; generated supports need their source association, not a donor role label; Unknown/Auxiliary deposition roles are not supported for pins."
                ),
            ));
        }
        objects.insert(id.clone(), object.clone());
    }
    Ok(ObjectMarkerPolicy {
        bindings: objects
            .into_values()
            .map(|object| ObjectMarkerBinding {
                firmware_name: super::startup::name(&object.id),
                object,
            })
            .collect(),
        source: json!({
            "rule":"native_object_command_ranges/v1",
            "schedule_sha256":s.sha256,"snapshot_sha256":m.snapshot_sha256,
            "config_pointer":"/config/exclude_object","config_sha256":hash(config)?,
            "reference_sha256":m.reference_sha256,"final_end_reference_line":5398,
            "reference_stop_comment_line":5409,
            "same_z_transition_reference_lines":[103,115],"layer_change_reference_lines":[171,199],
            "release_commit":"c58fdc56629005395a672cb4e8713018a087df1b",
            "source_sha256":"0aa5dfdebd296f40e31263db63dc7dd1ba12e7654610d4077d259116eb32de4d",
            "source_locations":["GCode.cpp:5143-5149","GCode.cpp:5301-5307","GCode.cpp:5369-5375","GCode.cpp:5587-5593","GCode.cpp:8162-8177","GCode.cpp:5743-5779","GCode.cpp:7395-7400"],
            "api_source":"klipper3d.org--exclude-object-html--3563c8",
            "api_source_sha256":"860a362c5d02f9a04dc97232d0b74373d12d655ea1d05e14abf86c46ee8a6054",
            "definition_scope":"Conservative scheduled-material bounding rectangles for captured KAMP/UI; not exact exclusion geometry. Command ranges determine object membership.",
            "range_scope":"Each contiguous native object visit at one top Z. Same-Z object transition: END, START, outgoing wipe/retraction, incoming travel/recovery, optionally its exact replayed FS07 width-change M400 immediately before deposition. This extra nominal queue stop is a native policy, not donor stop-placement or firmware qualification. Layer change: END, outgoing wipe/retraction, START, incoming travel/recovery. END immediately follows final deposition, including terminal END before wipe/lift/fans. First visit has no prior object range. No donor names, visit counts or geometry transplanted.",
            "execution_scope":"Nominal all-object command attribution only. Installed firmware/excluded-object state and behavior on cancellation are unverified; cancelling a sacrificial pin can invalidate model contact. No automatic cancellation grouping or clearance qualification."
        }),
    })
}

pub(super) fn same_visit(a: &Event, b: &Event) -> bool {
    a.object_id == b.object_id
        && a.stratum.as_ref().map(|s| s.top_z_mm) == b.stratum.as_ref().map(|s| s.top_z_mm)
}

pub(super) fn boundary(source: &Event, layer: usize, start: bool) -> (Event, CommandOrigin) {
    let command = if start {
        "EXCLUDE_OBJECT_START"
    } else {
        "EXCLUDE_OBJECT_END"
    };
    let args = format!(
        "NAME={}",
        super::startup::name(source.object_id.as_ref().unwrap())
    );
    let e = Event {
        id: String::new(), source_line: None,
        raw_command: Some(format!("{command} {args}")),
        kind: EventKind::State { command: command.into(), parameters: BTreeMap::new(), raw_arguments: args },
        timing: Timing::OrderedState, tool: None, object_id: source.object_id.clone(),
        donor_object: None, donor_role: None, extrusion_role: source.extrusion_role.clone(), layer,
        stratum: None, material_id: None, profile: LocalProfile::default(), feed_mm_s: None,
        volumes: Volumes { desired_mm3: Some(0.), commanded_mm3: Some(0.), deposited_command_mm3: Some(0.), simulated_delivered_mm3: None },
        spans: Vec::new(), geometry_status: GeometryStatus::NotApplicable, execution_uncertain: true,
        diagnostics: vec!["Native command-range boundary bound by object_markers.source and frozen schedule; installed cancellation effects and duration are unqualified.".into()],
    };
    (
        e,
        CommandOrigin {
            phase: Phase::ObjectBoundary,
            native_path: Some(source.id.clone()),
            native_span: None,
            reference_line: None,
        },
    )
}

// Ephemeral references into the semantically replayed FS07 plan, never a
// serialized permission or an ID-prefix/phase whitelist. The public audit
// calls ExecutionPlan::validate and the reopened FS07 audit before reaching us.
struct WidthStop<'a> {
    event: &'a Event,
    incoming_path: &'a str,
    outgoing_deposition: &'a str,
    incoming_deposition: &'a str,
}

fn zero_motion_width_stop(event: &Event) -> bool {
    event.raw_command.as_deref() == Some("M400")
        && matches!(&event.kind, EventKind::Wait { condition } if condition == "planner_queue_empty")
        && matches!(&event.timing, Timing::Barrier { reason, duration_s: Some(seconds) }
            if reason == "queue drain before bounded process boundary" && *seconds == 0.)
        && event.source_line.is_none()
        && event.tool == Some(0)
        && event.object_id.is_none()
        && event.donor_object.is_none()
        && event.donor_role.is_none()
        && event.extrusion_role == ExtrusionRole::Auxiliary
        && event.stratum.is_none()
        && event.material_id.is_none()
        && event.profile == LocalProfile::default()
        && event.feed_mm_s.is_none()
        && event.volumes
            == (Volumes {
                desired_mm3: Some(0.),
                commanded_mm3: Some(0.),
                deposited_command_mm3: Some(0.),
                simulated_delivered_mm3: None,
            })
        && event.spans.is_empty()
        && event.geometry_status == GeometryStatus::NotApplicable
        && !event.execution_uncertain
        && event.diagnostics.is_empty()
}

fn width_stops(plan: &ExecutionPlan) -> Result<BTreeMap<usize, WidthStop<'_>>, LoweringFailure> {
    let reject = || {
        fail(
            "object_markers",
            "Native width-stop provenance or placement changed.",
        )
    };
    let Some(schedule) = plan.options.native_schedule.as_deref() else {
        return Ok(BTreeMap::new());
    };
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(reject());
    };
    let threshold = schedule.profile.motion.max_width_change_without_stop_mm;
    if schedule.schedule != plan.schedule
        || schedule.events.len() != schedule.origins.len()
        || plan.events.len() != plan.origins.len()
        || !threshold.is_finite()
        || threshold < 0.
    {
        return Err(reject());
    }
    derive_width_stops(
        &intent.paths,
        &schedule.events,
        &schedule.origins,
        threshold,
        &plan.machine.capture,
        &plan.events,
        &plan.origins,
    )
}

// Keep the data-level derivation independently testable: mutation tests must
// reach its width and captured-macro checks, beyond outer hash/replay guards.
fn derive_width_stops<'a>(
    paths: &'a BTreeMap<String, crate::deposition::NativePath>,
    events: &'a [Event],
    event_origins: &[crate::native_schedule::EventOrigin],
    threshold: f64,
    capture: &Value,
    planned: &[Event],
    origins: &[CommandOrigin],
) -> Result<BTreeMap<usize, WidthStop<'a>>, LoweringFailure> {
    let reject = || {
        fail(
            "object_markers",
            "Native width-stop provenance or placement changed.",
        )
    };
    if events.len() != event_origins.len()
        || planned.len() != origins.len()
        || !threshold.is_finite()
        || threshold < 0.
    {
        return Err(reject());
    }
    // Derive the need from adjacent actual deposited paths, not a barrier
    // reason, a source-map claim, or a generated event ID.
    let mut previous: Option<(&Event, &crate::deposition::NativePath)> = None;
    let mut pending = BTreeMap::new();
    for (index, (event, origin)) in events.iter().zip(event_origins).enumerate() {
        let Some(span) = origin.span_index else {
            continue;
        };
        let path = paths.get(&origin.path_id).ok_or_else(reject)?;
        if let Some((prior_event, prior_path)) = previous {
            if span == 0
                && prior_path.object_id != path.object_id
                && prior_path.stratum.top_z_mm == path.stratum.top_z_mm
                && (prior_path.bead.width_mm - path.bead.width_mm).abs() > threshold
            {
                let stop_index = index.checked_sub(1).ok_or_else(reject)?;
                let stop = &events[stop_index];
                let source = &event_origins[stop_index];
                if !zero_motion_width_stop(stop)
                    || stop.layer != event.layer
                    || source.path_id != path.id
                    || source.span_index.is_some()
                    || pending
                        .insert(
                            stop.id.as_str(),
                            WidthStop {
                                event: stop,
                                incoming_path: &path.id,
                                outgoing_deposition: &prior_event.id,
                                incoming_deposition: &event.id,
                            },
                        )
                        .is_some()
                {
                    return Err(reject());
                }
            }
        }
        previous = Some((event, path));
    }
    // Only captured built-in M400 has the declared zero-motion queue-drain
    // effect here. A macro override cannot inherit the exception from its name.
    if !pending.is_empty()
        && capture["config"].as_object().is_none_or(|config| {
            config.keys().any(|section| {
                let mut words = section.split_whitespace();
                words
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("gcode_macro"))
                    && words
                        .next()
                        .is_some_and(|word| word.eq_ignore_ascii_case("M400"))
            })
        })
    {
        return Err(reject());
    }
    let mut permitted = BTreeMap::new();
    let mut previous_deposition = None;
    for (index, (event, origin)) in planned.iter().zip(origins).enumerate() {
        if let Some(stop) = pending.remove(event.id.as_str()) {
            if event != stop.event
                || previous_deposition != Some(stop.outgoing_deposition)
                || planned.get(index + 1).map(|next| next.id.as_str())
                    != Some(stop.incoming_deposition)
                || origin.phase != Phase::Layer
                || origin.native_path.as_deref() != Some(stop.incoming_path)
                || origin.native_span.is_some()
                || origin.reference_line.is_some()
            {
                return Err(reject());
            }
            permitted.insert(index, stop);
        }
        if origin.phase == Phase::Deposition {
            previous_deposition = Some(event.id.as_str());
        }
    }
    if !pending.is_empty() {
        return Err(reject());
    }
    Ok(permitted)
}

fn exact_width_stop(
    stop: &WidthStop<'_>,
    planned: &Event,
    observed: &Event,
    origin: &CommandOrigin,
) -> bool {
    // The independent interpreter supplies only this command's actual line;
    // everything else must equal the exact semantically replayed FS07 event.
    let mut actual = observed.clone();
    actual.source_line = None;
    zero_motion_width_stop(stop.event)
        && planned == stop.event
        && actual == *stop.event
        && origin.phase == Phase::Layer
        && origin.native_path.as_deref() == Some(stop.incoming_path)
        && origin.native_span.is_none()
        && origin.reference_line.is_none()
}

/// Reopen command words independently; never call boundary(), emit(), or FS02's
/// importer. Actual byte positions must bracket the native schedule, not merely
/// be balanced or agree with caller-supplied marker labels.
pub(super) fn audit(plan: &ExecutionPlan, observed: &[Event]) -> Result<Value, LoweringFailure> {
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(fail("object_markers", "Missing frozen native intent."));
    };
    let markers = audit_stream(
        &plan.schedule.events,
        &intent.objects,
        &plan.events,
        &plan.origins,
        observed,
        &width_stops(plan)?,
    )?;
    Ok(
        json!({"state":"source_rule_conformant","scope":"Native object command attribution; not donor-name equality or installed cancellation qualification", "bindings":plan.object_markers.bindings,"source":plan.object_markers.source,"markers":markers,"balanced":true}),
    )
}

// The production object-order audit, separated only from the execution-plan
// wrapper/report. Native source validation and physical byte interpretation are
// callers' gates; this core must independently reject self-consistent bad order.
fn audit_stream(
    native: &[Event],
    objects: &[ObjectIdentity],
    planned: &[Event],
    origins: &[CommandOrigin],
    observed: &[Event],
    width_stops: &BTreeMap<usize, WidthStop<'_>>,
) -> Result<Vec<Value>, LoweringFailure> {
    let reject = |message: &str| fail("object_markers", message);
    if planned.len() != observed.len() || origins.len() != observed.len() {
        return Err(reject("Object audit event/origin lengths differ."));
    }
    let mut actual_depositions = Vec::new();
    let mut expected_spans = native
        .iter()
        .flat_map(|e| (0..e.spans.len()).map(move |i| (e, i)));
    for (i, (e, o)) in observed.iter().zip(origins).enumerate() {
        if o.phase != Phase::Deposition {
            continue;
        }
        let (source, span) = expected_spans
            .next()
            .ok_or_else(|| reject("Extra native deposition."))?;
        if o.native_path.as_deref() != Some(source.id.as_str())
            || o.native_span != Some(span)
            || e.object_id != source.object_id
        {
            return Err(reject(
                "Deposition order/object differs from frozen schedule.",
            ));
        }
        actual_depositions.push((i, source));
    }
    if expected_spans.next().is_some() || actual_depositions.is_empty() {
        return Err(reject("Missing native deposition."));
    }
    // Compute expected boundaries from schedule identity and actual physical
    // command positions. Derive the source ordering distinction from the prior
    // native visit's Z, independently of prepare's visit/new-layer predicates.
    let mut expected = BTreeMap::new();
    for (j, (index, source)) in actual_depositions.iter().enumerate() {
        let key = (&source.object_id, source.stratum.as_ref().unwrap().top_z_mm);
        let same =
            |other: &Event| (&other.object_id, other.stratum.as_ref().unwrap().top_z_mm) == key;
        if j == 0 || !same(actual_depositions[j - 1].1) {
            let prior_same_z = j > 0
                && actual_depositions[j - 1]
                    .1
                    .stratum
                    .as_ref()
                    .unwrap()
                    .top_z_mm
                    == source.stratum.as_ref().unwrap().top_z_mm;
            let marker = if prior_same_z {
                // END must immediately follow the preceding native deposition;
                // START must immediately follow END. A backwards scan can stop
                // at a misplaced START and incorrectly accept the old v1 order.
                let marker = actual_depositions[j - 1]
                    .0
                    .checked_add(2)
                    .filter(|marker| *marker < *index)
                    .ok_or_else(|| reject("Same-Z visit lacks adjacent END then START."))?;
                if origins[marker - 1].phase != Phase::ObjectBoundary
                    || origins[marker].phase != Phase::ObjectBoundary
                    || (marker + 1..*index).any(|at| {
                        !(matches!(
                            (&origins[at].phase, &observed[at].kind),
                            (Phase::Wipe | Phase::Travel, EventKind::Motion)
                                | (Phase::Retract | Phase::Recover, EventKind::Extruder { .. })
                        )) && !(at + 1 == *index
                            && width_stops.get(&at).is_some_and(|stop| {
                                stop.outgoing_deposition == planned[actual_depositions[j - 1].0].id
                                    && stop.incoming_deposition == planned[*index].id
                                    && stop.incoming_path == source.id
                                    && exact_width_stop(
                                        stop,
                                        &planned[at],
                                        &observed[at],
                                        &origins[at],
                                    )
                            }))
                    })
                {
                    return Err(reject(
                        "Same-Z START must immediately follow prior deposition END; only wipe/retract/travel/recover or its exact source-proved width stop may precede incoming deposition.",
                    ));
                }
                marker
            } else {
                let mut begin = *index;
                while begin > 0
                    && matches!(origins[begin - 1].phase, Phase::Travel | Phase::Recover)
                {
                    begin -= 1;
                }
                begin
                    .checked_sub(1)
                    .ok_or_else(|| reject("Missing START before native visit."))?
            };
            expected.insert(marker, (true, *source));
        }
        if j + 1 == actual_depositions.len() || !same(actual_depositions[j + 1].1) {
            expected.insert(index + 1, (false, *source));
        }
    }
    let mut active: Option<String> = None;
    let mut definitions = BTreeSet::new();
    let mut markers = Vec::new();
    for (i, (e, o)) in observed.iter().zip(origins).enumerate() {
        let raw = e.raw_command.as_deref().unwrap_or("");
        let mut words = raw.split_whitespace();
        let command = words.next().unwrap_or("");
        if command == "EXCLUDE_OBJECT_DEFINE" {
            if o.phase != Phase::Startup {
                return Err(reject("Object redefinition outside startup."));
            }
            let name = words
                .find_map(|w| w.strip_prefix("NAME="))
                .ok_or_else(|| reject("DEFINE lacks NAME."))?;
            if !definitions.insert(name.to_string()) {
                return Err(reject("Repeated object definition."));
            }
            continue;
        }
        if let Some((start, source)) = expected.get(&i) {
            let wanted = if *start {
                "EXCLUDE_OBJECT_START"
            } else {
                "EXCLUDE_OBJECT_END"
            };
            let native_id = source.object_id.as_ref().unwrap();
            let name = words
                .next()
                .and_then(|w| w.strip_prefix("NAME="))
                .ok_or_else(|| reject("Boundary lacks sole NAME argument."))?;
            // Independent deterministic identity derivation, not an emitted name
            // or the persisted ObjectMarkerBinding as the oracle.
            let intended_name = format!("fslicer_{}", evidence::digest_bytes(native_id.as_bytes()));
            if command != wanted
                || raw != format!("{wanted} NAME={intended_name}")
                || planned[i].raw_command.as_deref() != Some(raw)
                || words.next().is_some()
                || name != intended_name
                || !definitions.contains(name)
                || o.phase != Phase::ObjectBoundary
                || o.native_path.as_deref() != Some(source.id.as_str())
                || o.native_span.is_some()
                || o.reference_line.is_some()
                || e.object_id.as_ref() != Some(native_id)
                || e.extrusion_role != source.extrusion_role
                || !e.spans.is_empty()
                || e.feed_mm_s.is_some()
                || e.geometry_status != GeometryStatus::NotApplicable
                || e.volumes.desired_mm3 != Some(0.)
                || e.volumes.commanded_mm3 != Some(0.)
                || e.volumes.deposited_command_mm3 != Some(0.)
                || e.volumes.simulated_delivered_mm3.is_some()
                || e.timing != Timing::OrderedState
            {
                return Err(reject(
                    "Boundary identity, placement, attribution or zero-effect accounting changed.",
                ));
            }
            if *start {
                if active.replace(name.into()).is_some() {
                    return Err(reject("Nested object START."));
                }
            } else if active.take().as_deref() != Some(name) {
                return Err(reject("END is unbalanced or names another object."));
            }
            let identity = objects
                .iter()
                .find(|obj| &obj.id == native_id)
                .ok_or_else(|| reject("Object identity absent."))?;
            markers.push(json!({"event_index":i,"line":e.source_line,"command":raw,"object":identity,"path":source.id,"start":start}));
        } else if o.phase == Phase::ObjectBoundary || command.starts_with("EXCLUDE_OBJECT") {
            return Err(reject("Extra, shifted or unsupported object command."));
        } else if o.phase == Phase::Deposition {
            let id = e.object_id.as_ref().unwrap();
            if active.as_deref()
                != Some(format!("fslicer_{}", evidence::digest_bytes(id.as_bytes())).as_str())
            {
                return Err(reject("Deposition is outside its native object range."));
            }
        }
    }
    if active.is_some() || markers.len() != expected.len() {
        return Err(reject("Unclosed or missing object markers."));
    }
    Ok(markers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deposition::{DimensionAnnotation, DimensionKind, MotionSpan, PointMm, Stratum};

    // Minimal analytic input to the production object audit. It deliberately
    // supplies no machine/FS01 wrapper: the regression must reach the independent
    // ordering check, rather than pass through prepare or fail a hash gate.
    fn state(raw: String, object: Option<&str>, role: ExtrusionRole) -> Event {
        let (command, arguments) = raw.split_once(' ').unwrap_or((&raw, ""));
        Event {
            id: String::new(),
            source_line: None,
            kind: EventKind::State {
                command: command.into(),
                parameters: BTreeMap::new(),
                raw_arguments: arguments.into(),
            },
            raw_command: Some(raw),
            timing: Timing::OrderedState,
            tool: None,
            object_id: object.map(str::to_string),
            donor_object: None,
            donor_role: None,
            extrusion_role: role,
            layer: 1,
            stratum: None,
            material_id: None,
            profile: LocalProfile::default(),
            feed_mm_s: None,
            volumes: Volumes {
                desired_mm3: Some(0.),
                commanded_mm3: Some(0.),
                deposited_command_mm3: Some(0.),
                simulated_delivered_mm3: None,
            },
            spans: vec![],
            geometry_status: GeometryStatus::NotApplicable,
            execution_uncertain: true,
            diagnostics: vec![],
        }
    }

    fn deposition(id: &str, object: &str, role: ExtrusionRole, x: f64) -> Event {
        let volume = 4. * (0.2 * (0.4 - 0.2) + std::f64::consts::PI * 0.2 * 0.2 / 4.);
        let area = std::f64::consts::PI * 1.75 * 1.75 / 4.;
        let mut e = state(
            format!("G1 X{} Y10 Z0.2 F1800 E{}", x + 4., volume / area),
            Some(object),
            role,
        );
        e.id = id.into();
        e.kind = EventKind::Motion;
        e.timing = Timing::Motion { duration_s: None };
        e.geometry_status = GeometryStatus::Known;
        e.tool = Some(0);
        e.material_id = Some("analytic-material".into());
        e.stratum = Some(Stratum {
            id: "first".into(),
            top_z_mm: 0.2,
            height_mm: 0.2,
        });
        let annotation = |value_mm, kind| DimensionAnnotation {
            value_mm,
            kind,
            source_line: 0,
            source_key: "analytic-native".into(),
        };
        e.profile = LocalProfile {
            width: Some(annotation(0.4, DimensionKind::DesiredWidth)),
            extrusion_height: Some(annotation(0.2, DimensionKind::DesiredExtrusionHeight)),
            stratum_height: Some(annotation(0.2, DimensionKind::PlannedStratumHeight)),
        };
        e.feed_mm_s = Some(30.);
        e.volumes.desired_mm3 = Some(volume);
        e.volumes.commanded_mm3 = Some(volume);
        e.volumes.deposited_command_mm3 = Some(volume);
        e.spans = vec![MotionSpan {
            start: PointMm([x, 10., 0.2]),
            end: PointMm([x + 4., 10., 0.2]),
            volumes: e.volumes.clone(),
            memberships: vec![],
        }];
        e
    }

    fn connector(phase: Phase) -> Event {
        let area = std::f64::consts::PI * 1.75 * 1.75 / 4.;
        let (raw, delta, segment) = match phase {
            Phase::Wipe => (
                "G1 X12 Y10 Z0.2 F1800 E-0.76",
                -0.76,
                Some(([14., 10., 0.2], [12., 10., 0.2])),
            ),
            Phase::Retract => ("G1 E-0.04 F1800", -0.04, None),
            Phase::Travel => (
                "G1 X20 Y10 Z0.2 F1800",
                0.,
                Some(([12., 10., 0.2], [20., 10., 0.2])),
            ),
            Phase::Recover => ("G1 E0.8 F1800", 0.8, None),
            _ => panic!("analytic connector phase"),
        };
        let mut e = state(raw.into(), None, ExtrusionRole::Auxiliary);
        e.timing = Timing::Motion { duration_s: None };
        e.feed_mm_s = Some(30.);
        e.volumes.commanded_mm3 = Some(delta * area);
        if let Some((start, end)) = segment {
            e.kind = EventKind::Motion;
            e.geometry_status = GeometryStatus::Known;
            e.spans = vec![MotionSpan {
                start: PointMm(start),
                end: PointMm(end),
                volumes: e.volumes.clone(),
                memberships: vec![],
            }];
            if phase == Phase::Wipe {
                e.object_id = Some("model".into());
                e.extrusion_role = ExtrusionRole::Model;
            }
        } else {
            e.kind = EventKind::Extruder {
                filament_delta_mm: Some(delta),
                recovered_mm: Some(delta.max(0.)),
            };
        }
        e
    }

    fn fixture() -> (
        Vec<Event>,
        Vec<ObjectIdentity>,
        Vec<Event>,
        Vec<CommandOrigin>,
    ) {
        let native = vec![
            deposition("model-path", "model", ExtrusionRole::Model, 10.),
            deposition("pin-path", "pin", ExtrusionRole::Support, 20.),
        ];
        // Identities bind these analytic spans; this isolated ordering test
        // neither substitutes for FS01 source verification nor claims a mesh.
        let objects = vec![
            ObjectIdentity {
                id: "model".into(),
                instance_id: "model-1".into(),
                role: ObjectRole::FinishedModel,
                geometry_sha256: hash(&native[0].spans).unwrap(),
            },
            ObjectIdentity {
                id: "pin".into(),
                instance_id: "pin-1".into(),
                role: ObjectRole::SacrificialPin,
                geometry_sha256: hash(&native[1].spans).unwrap(),
            },
        ];
        let name = |id: &str| format!("fslicer_{}", evidence::digest_bytes(id.as_bytes()));
        let mut events = vec![];
        let mut origins = vec![];
        let mut push = |mut e: Event, phase: Phase, path: Option<&str>| {
            e.id = format!("observed-{}", events.len());
            e.source_line = Some(events.len() + 1);
            origins.push(CommandOrigin {
                native_span: if phase == Phase::Deposition {
                    Some(0)
                } else {
                    None
                },
                phase,
                native_path: path.map(str::to_string),
                reference_line: None,
            });
            events.push(e);
        };
        for object in &objects {
            push(
                state(
                    format!("EXCLUDE_OBJECT_DEFINE NAME={}", name(&object.id)),
                    Some(&object.id),
                    ExtrusionRole::Auxiliary,
                ),
                Phase::Startup,
                None,
            );
        }
        push(
            state(
                format!("EXCLUDE_OBJECT_START NAME={}", name("model")),
                Some("model"),
                ExtrusionRole::Model,
            ),
            Phase::ObjectBoundary,
            Some("model-path"),
        );
        push(native[0].clone(), Phase::Deposition, Some("model-path"));
        push(
            state(
                format!("EXCLUDE_OBJECT_END NAME={}", name("model")),
                Some("model"),
                ExtrusionRole::Model,
            ),
            Phase::ObjectBoundary,
            Some("model-path"),
        );
        push(
            state(
                format!("EXCLUDE_OBJECT_START NAME={}", name("pin")),
                Some("pin"),
                ExtrusionRole::Support,
            ),
            Phase::ObjectBoundary,
            Some("pin-path"),
        );
        for phase in [Phase::Wipe, Phase::Retract, Phase::Travel, Phase::Recover] {
            push(connector(phase.clone()), phase, None);
        }
        push(native[1].clone(), Phase::Deposition, Some("pin-path"));
        push(
            state(
                format!("EXCLUDE_OBJECT_END NAME={}", name("pin")),
                Some("pin"),
                ExtrusionRole::Support,
            ),
            Phase::ObjectBoundary,
            Some("pin-path"),
        );
        (native, objects, events, origins)
    }

    #[test]
    fn direct_object_audit_rejects_self_consistent_v1_same_z_order() {
        let (native, objects, events, origins) = fixture();
        assert_eq!(
            audit_stream(
                &native,
                &objects,
                &events,
                &origins,
                &events,
                &BTreeMap::new()
            )
            .unwrap()
            .len(),
            4
        );
        let start = origins
            .iter()
            .position(|o| {
                o.phase == Phase::ObjectBoundary && o.native_path.as_deref() == Some("pin-path")
            })
            .unwrap();
        assert_eq!(origins[start - 1].phase, Phase::ObjectBoundary);
        assert_eq!(origins[start + 1].phase, Phase::Wipe);
        assert_eq!(origins[start + 2].phase, Phase::Retract);
        let mut wrong_events = events.clone();
        let mut wrong_origins = origins.clone();
        // Move the whole START record, not just raw text: planned/observed
        // events and origins all agree on v1's END,Wipe,Retract,START order.
        wrong_events[start..=start + 2].rotate_left(1);
        wrong_origins[start..=start + 2].rotate_left(1);
        for (i, e) in wrong_events.iter_mut().enumerate() {
            e.id = format!("observed-{i}");
            e.source_line = Some(i + 1);
        }
        assert_eq!(wrong_origins[start].phase, Phase::Wipe);
        assert_eq!(wrong_origins[start + 1].phase, Phase::Retract);
        assert_eq!(wrong_origins[start + 2].phase, Phase::ObjectBoundary);
        let planned = wrong_events.clone();
        let observed =
            serde_json::from_slice::<Vec<Event>>(&serde_json::to_vec(&wrong_events).unwrap())
                .unwrap();
        assert_eq!(planned, observed);
        let err = audit_stream(
            &native,
            &objects,
            &planned,
            &wrong_origins,
            &observed,
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert_eq!(err.code, "object_markers");
        assert!(err.message.contains("Same-Z START must immediately follow"));
    }

    #[test]
    fn direct_object_audit_rejects_non_connector_inside_same_z_transition() {
        let (native, objects, mut events, mut origins) = fixture();
        assert!(
            audit_stream(
                &native,
                &objects,
                &events,
                &origins,
                &events,
                &BTreeMap::new()
            )
            .is_ok()
        );
        let start = origins
            .iter()
            .position(|o| {
                o.phase == Phase::ObjectBoundary && o.native_path.as_deref() == Some("pin-path")
            })
            .unwrap();
        let mut fan = state("M106 P2 S0".into(), None, ExtrusionRole::Auxiliary);
        fan.kind = EventKind::Fan {
            channel: 2,
            fraction: 0.,
        };
        events.insert(start + 1, fan);
        origins.insert(
            start + 1,
            CommandOrigin {
                phase: Phase::Cooling,
                native_path: None,
                native_span: None,
                reference_line: None,
            },
        );
        for (i, e) in events.iter_mut().enumerate() {
            e.id = format!("observed-{i}");
            e.source_line = Some(i + 1);
        }
        let err = audit_stream(
            &native,
            &objects,
            &events,
            &origins,
            &events,
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert_eq!(err.code, "object_markers");
        assert!(err.message.contains("only wipe/retract/travel/recover"));
    }

    #[test]
    fn direct_object_audit_width_stop_needs_exact_proof_and_rejects_spoofs() {
        let (native, objects, mut planned, mut origins) = fixture();
        let incoming = origins
            .iter()
            .position(|origin| {
                origin.phase == Phase::Deposition
                    && origin.native_path.as_deref() == Some("pin-path")
            })
            .unwrap();
        let outgoing = origins
            .iter()
            .position(|origin| origin.phase == Phase::Deposition)
            .unwrap();
        let outgoing_id = planned[outgoing].id.clone();
        let incoming_id = planned[incoming].id.clone();
        let mut stop = state("M400".into(), None, ExtrusionRole::Auxiliary);
        stop.id = "fs07-spoofable-name".into();
        stop.tool = Some(0);
        stop.kind = EventKind::Wait {
            condition: "planner_queue_empty".into(),
        };
        stop.timing = Timing::Barrier {
            reason: "queue drain before bounded process boundary".into(),
            duration_s: Some(0.),
        };
        stop.execution_uncertain = false;
        assert!(zero_motion_width_stop(&stop));
        planned.insert(incoming, stop.clone());
        let source = CommandOrigin {
            phase: Phase::Layer,
            native_path: Some("pin-path".into()),
            native_span: None,
            reference_line: None,
        };
        origins.insert(incoming, source.clone());
        let observed = planned.clone();
        // Bare even correctly shaped M400, Layer phase and fs07 prefix confer
        // no permission. Actual source-bound production admission is exercised
        // separately by the real native_schedule auxiliary/pin integration.
        assert!(
            audit_stream(
                &native,
                &objects,
                &planned,
                &origins,
                &observed,
                &BTreeMap::new()
            )
            .is_err()
        );
        let proof = BTreeMap::from([(
            incoming,
            WidthStop {
                event: &stop,
                incoming_path: "pin-path",
                outgoing_deposition: &outgoing_id,
                incoming_deposition: &incoming_id,
            },
        )]);
        assert!(audit_stream(&native, &objects, &planned, &origins, &observed, &proof).is_ok());
        for mutation in 0..10 {
            let mut changed = planned.clone();
            let mut changed_origins = origins.clone();
            match mutation {
                0 => changed[incoming].id.push_str("-stale"),
                1 => changed[incoming].raw_command = Some("M400 P1".into()),
                2 => changed[incoming].timing = Timing::Dwell { seconds: 1. },
                3 => changed[incoming].spans = native[0].spans.clone(),
                4 => changed[incoming].execution_uncertain = true,
                5 => changed[incoming].volumes.commanded_mm3 = Some(0.01),
                6 => changed_origins[incoming].native_path = Some("model-path".into()),
                7 => changed_origins[incoming].phase = Phase::Travel,
                8 => {
                    changed.insert(incoming, stop.clone());
                    changed_origins.insert(incoming, source.clone());
                }
                9 => {
                    // The same valid stop moved ahead of recovery must fail;
                    // moving a real barrier changes checked chronology.
                    changed.swap(incoming - 1, incoming);
                    changed_origins.swap(incoming - 1, incoming);
                }
                _ => unreachable!(),
            }
            assert_eq!(
                audit_stream(
                    &native,
                    &objects,
                    &changed,
                    &changed_origins,
                    &changed,
                    &proof
                )
                .unwrap_err()
                .code,
                "object_markers",
                "mutation {mutation}"
            );
        }
        let mut wrong_visit = proof;
        wrong_visit.get_mut(&incoming).unwrap().incoming_deposition = "other-deposition";
        assert!(
            audit_stream(
                &native,
                &objects,
                &planned,
                &origins,
                &observed,
                &wrong_visit
            )
            .is_err()
        );
    }

    struct DerivationCase {
        native: Vec<Event>,
        objects: Vec<ObjectIdentity>,
        paths: BTreeMap<String, crate::deposition::NativePath>,
        scheduled: Vec<Event>,
        scheduled_origins: Vec<crate::native_schedule::EventOrigin>,
        planned: Vec<Event>,
        origins: Vec<CommandOrigin>,
        machine: MachineProfile,
        stop_index: usize,
    }
    fn derivation_case(incoming_width: f64) -> DerivationCase {
        use crate::deposition::{CrossSection, DesiredBead, NativePath, bead_area};
        let (mut native, objects, mut planned, mut origins) = fixture();
        native[1].profile.width.as_mut().unwrap().value_mm = incoming_width;
        let paths = native
            .iter()
            .map(|event| {
                let bead = DesiredBead {
                    width_mm: event.profile.width.as_ref().unwrap().value_mm,
                    height_mm: event.profile.extrusion_height.as_ref().unwrap().value_mm,
                    cross_section: CrossSection::RoundedRectangle,
                };
                let volume = 4. * bead_area(&bead).unwrap();
                (
                    event.id.clone(),
                    NativePath {
                        id: event.id.clone(),
                        object_id: event.object_id.clone().unwrap(),
                        material_id: event.material_id.clone().unwrap(),
                        tool: 0,
                        role: event.extrusion_role.clone(),
                        stratum: event.stratum.clone().unwrap(),
                        points: vec![event.spans[0].start, event.spans[0].end],
                        bead,
                        desired_volume_mm3: volume,
                        memberships: vec![vec![]],
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for event in &mut native {
            let volume = paths[&event.id].desired_volume_mm3;
            event.volumes.desired_mm3 = Some(volume);
            event.volumes.commanded_mm3 = Some(volume);
            event.volumes.deposited_command_mm3 = Some(volume);
            event.spans[0].volumes = event.volumes.clone();
            let [x, y, z] = event.spans[0].end.0;
            let area = std::f64::consts::PI * 1.75 * 1.75 / 4.;
            event.raw_command = Some(format!("G1 X{x} Y{y} Z{z} F1800 E{}", volume / area));
        }
        for (event, origin) in planned.iter_mut().zip(&origins) {
            if origin.phase == Phase::Deposition {
                let source = native
                    .iter()
                    .find(|e| Some(e.id.as_str()) == origin.native_path.as_deref())
                    .unwrap();
                let (id, line) = (event.id.clone(), event.source_line);
                *event = source.clone();
                event.id = id;
                event.source_line = line;
            }
        }
        let stop_index = origins
            .iter()
            .position(|origin| {
                origin.phase == Phase::Deposition
                    && origin.native_path.as_deref() == Some("pin-path")
            })
            .unwrap();
        let mut stop = state("M400".into(), None, ExtrusionRole::Auxiliary);
        stop.id = "bound-width-stop".into();
        stop.tool = Some(0);
        stop.kind = EventKind::Wait {
            condition: "planner_queue_empty".into(),
        };
        stop.timing = Timing::Barrier {
            reason: "queue drain before bounded process boundary".into(),
            duration_s: Some(0.),
        };
        stop.execution_uncertain = false;
        planned.insert(stop_index, stop);
        origins.insert(
            stop_index,
            CommandOrigin {
                phase: Phase::Layer,
                native_path: Some("pin-path".into()),
                native_span: None,
                reference_line: None,
            },
        );
        let (scheduled, scheduled_origins) = planned
            .iter()
            .zip(&origins)
            .filter(|(_, origin)| !matches!(origin.phase, Phase::Startup | Phase::ObjectBoundary))
            .map(|(event, origin)| {
                (
                    event.clone(),
                    crate::native_schedule::EventOrigin {
                        path_id: origin.native_path.clone().unwrap_or_default(),
                        span_index: origin.native_span,
                    },
                )
            })
            .unzip();
        let machine = MachineProfile::captured_q2(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
            super::super::machine::Q2_REFERENCE_SHA256,
            &crate::deposition::Limits::default(),
        )
        .unwrap();
        DerivationCase {
            native,
            objects,
            paths,
            scheduled,
            scheduled_origins,
            planned,
            origins,
            machine,
            stop_index,
        }
    }
    impl DerivationCase {
        fn derive(
            &self,
            threshold: f64,
        ) -> Result<BTreeMap<usize, WidthStop<'_>>, LoweringFailure> {
            derive_width_stops(
                &self.paths,
                &self.scheduled,
                &self.scheduled_origins,
                threshold,
                &self.machine.capture,
                &self.planned,
                &self.origins,
            )
        }
    }

    #[test]
    fn captured_m400_macro_override_refuses_actual_width_stop_derivation() {
        let mut case = derivation_case(0.8);
        let proof = case.derive(0.2).unwrap();
        assert_eq!(proof.len(), 1);
        assert!(proof.contains_key(&case.stop_index));
        assert!(
            audit_stream(
                &case.native,
                &case.objects,
                &case.planned,
                &case.origins,
                &case.planned,
                &proof
            )
            .is_ok()
        );
        drop(proof);
        // Start from the real captured machine, then explicitly plant a
        // configuration change. This is adverse input, not Q2 measurement.
        assert!(
            case.machine.capture["config"]
                .get("gcode_macro M400")
                .is_none()
        );
        case.machine.capture["config"]["gcode_macro M400"] = json!({
            "rename_existing": "M400_BASE",
            "gcode": "G1 X15 F600\nM400_BASE"
        });
        assert_eq!(
            case.machine
                .validate(&crate::deposition::Limits::default())
                .unwrap_err()
                .code,
            "machine_mismatch"
        );
        // Deliberately bypass that earlier identity guard: this assertion must
        // reach the independent derivation's captured-override refusal.
        let error = case
            .derive(0.2)
            .err()
            .expect("M400 macro must not inherit built-in zero-motion semantics");
        assert_eq!(error.code, "object_markers");
        assert!(error.message.contains("width-stop provenance"));
    }

    #[test]
    fn below_threshold_same_z_paths_cannot_derive_permission_for_a_planted_stop() {
        let case = derivation_case(0.5);
        let a = &case.paths["model-path"];
        let b = &case.paths["pin-path"];
        assert_ne!(a.object_id, b.object_id);
        assert_eq!(a.stratum.top_z_mm, b.stratum.top_z_mm);
        assert_eq!(a.stratum.height_mm, b.stratum.height_mm);
        assert!(a.desired_volume_mm3 > 0. && b.desired_volume_mm3 > 0.);
        let change = (a.bead.width_mm - b.bead.width_mm).abs();
        assert!(change > 0.05 && change < 0.2);
        // Exactly the same real path geometry/action placement admits the stop
        // under a .05 policy, but not under .2. No proof is supplied by hand.
        let required = case.derive(0.05).unwrap();
        assert_eq!(required.len(), 1);
        assert!(
            audit_stream(
                &case.native,
                &case.objects,
                &case.planned,
                &case.origins,
                &case.planned,
                &required
            )
            .is_ok()
        );
        let unneeded = case.derive(0.2).unwrap();
        assert!(unneeded.is_empty());
        assert_eq!(
            audit_stream(
                &case.native,
                &case.objects,
                &case.planned,
                &case.origins,
                &case.planned,
                &unneeded
            )
            .unwrap_err()
            .code,
            "object_markers"
        );
    }
}
