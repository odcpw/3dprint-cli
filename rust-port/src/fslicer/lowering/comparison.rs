//! Machine-consequential comparison with exact FS00 command evidence. Geometry
//! differences are expected; operating-policy differences require qualification.
use super::{ExecutionPlan, LoweringFailure, Phase, StartupArgumentSource, StartupArguments};
use crate::deposition::{self, Event, EventKind, ImportOptions, Limits};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn unqualified_reference_reason(id: &str) -> String {
    format!(
        "reference_difference/{id}: native operating policy differs from the bound FS00 reference; no operating-difference qualification is bound."
    )
}

/// Record explicit file mode commands in each file's own chronology. Unit,
/// XYZ and E modes commute in the captured Klipper-family Q2 dialect; that
/// assumption does not qualify unverified installed firmware or macro effects.
/// A set of names cannot prove which mode governed a later move.
#[derive(Default)]
struct ModeTrace {
    prelude: Vec<String>,
    after_first_motion: Vec<String>,
    first_motion: Option<Value>,
}
impl ModeTrace {
    fn motion(&mut self, at: Value) {
        if self.first_motion.is_none() {
            self.first_motion = Some(at);
        }
    }
    fn command(&mut self, command: &str) {
        if self.first_motion.is_some() {
            self.after_first_motion.push(command.into());
        } else {
            self.prelude.push(command.into());
        }
    }
    fn stable_q2_body(&self) -> bool {
        self.first_motion.is_some()
            && self.after_first_motion.is_empty()
            && self.prelude.len() == 3
            && ["G21", "G90", "M83"].iter().all(|required| {
                self.prelude
                    .iter()
                    .filter(|mode| mode.as_str() == *required)
                    .count()
                    == 1
            })
    }
    fn evidence(&self) -> Value {
        json!({"prelude":self.prelude,"after_first_motion":self.after_first_motion,
            "first_motion":self.first_motion,"stable_q2_body":self.stable_q2_body()})
    }
}

fn is_body_movement(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Motion | EventKind::Extruder { .. })
}

fn mode_comparison(reference: &ModeTrace, native: &ModeTrace) -> Value {
    let stable = reference.stable_q2_body() && native.stable_q2_body();
    json!({
        "id":"coordinate_extrusion_modes",
        "reference":reference.evidence(),
        "native":native.evidence(),
        "state":if stable {"equivalent"} else {"unqualified_difference"},
        "scope":"Explicit file commands establish G21, G90 and M83 once before the first body movement, including E-only moves, with no later explicit file mode command. Prelude order is equivalent in the captured Klipper-family dialect; installed firmware and macro-internal mode effects remain unverified under separate body-action gates",
        "qualification":null,
    })
}

#[derive(Default)]
struct Policy {
    fans: BTreeMap<u32, f64>,
    fan_changes: Vec<Value>,
    fans_per_stratum: Vec<Value>,
    temperatures: Vec<Value>,
    retracts: Vec<Value>,
    primes: Vec<Value>,
    feed_min: Option<f64>,
    feed_max: Option<f64>,
    accelerations: Vec<f64>,
    modes: BTreeSet<String>,
    mode_trace: ModeTrace,
    resets: Vec<Value>,
    first: Option<Value>,
    layer_z: Option<f64>,
    unknown_motion: usize,
}
impl Policy {
    fn observe(&mut self, e: &Event, body: bool) {
        let at = json!({"event":e.id,"line":e.source_line});
        if body && is_body_movement(&e.kind) {
            self.mode_trace.motion(at.clone());
        }
        if let Some(s) = &e.stratum {
            self.layer_z = Some(s.top_z_mm);
        }
        if let EventKind::Annotation { key, value } = &e.kind {
            if key == "Z_HEIGHT" {
                self.layer_z = value
                    .split_once(':')
                    .and_then(|(_, s)| s.trim().parse().ok());
            }
        }
        match &e.kind {
            EventKind::Fan { channel, fraction } => {
                if self.fans.insert(*channel, *fraction) != Some(*fraction) && body {
                    self.fan_changes.push(
                        json!({"at":at,"z_mm":self.layer_z,"channel":channel,"fraction":fraction}),
                    );
                }
            }
            EventKind::Temperature {
                heater,
                target_c,
                wait,
                ..
            } => self
                .temperatures
                .push(json!({"at":at,"heater":heater,"target_c":target_c,"wait":wait})),
            EventKind::State {
                command,
                parameters,
                ..
            } if body => match command.as_str() {
                "G20" | "G21" | "G90" | "G91" | "M82" | "M83" => {
                    self.modes.insert(command.clone());
                    self.mode_trace.command(command);
                }
                "G92" => self.resets.push(json!({"at":at,"parameters":parameters})),
                "M204" => {
                    if let Some(s) = parameters.get("S") {
                        if !self.accelerations.contains(s) {
                            self.accelerations.push(*s);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        if !body {
            return;
        }
        if let Some(f) = e.feed_mm_s {
            self.feed_min = Some(self.feed_min.map_or(f, |a| a.min(f)));
            self.feed_max = Some(self.feed_max.map_or(f, |a| a.max(f)));
        }
        if e.volumes.commanded_mm3.is_some_and(|v| v < 0.) {
            self.retracts.push(
                json!({"at":at,"command":e.raw_command,"commanded_mm3":e.volumes.commanded_mm3}),
            );
        }
        if let EventKind::Extruder {
            filament_delta_mm: Some(v),
            ..
        } = &e.kind
        {
            if *v > 0. {
                self.primes.push(json!({"at":at,"filament_mm":v}));
            }
        }
        if matches!(e.kind, EventKind::Motion) && e.spans.is_empty() {
            self.unknown_motion += 1;
        }
        if e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.) {
            let layer = json!({"z_mm":self.layer_z,"fans":self.fans});
            if self.fans_per_stratum.last() != Some(&layer) {
                self.fans_per_stratum.push(layer);
            }
            if self.first.is_none() {
                self.first = Some(
                    json!({"z_mm":self.layer_z,"stratum_height_mm":e.profile.stratum_height.as_ref().map(|d|d.value_mm)}),
                );
            }
        }
    }
    fn evidence(&self) -> Value {
        json!({"fan_changes":self.fan_changes,"fans_per_stratum":self.fans_per_stratum,"temperatures":self.temperatures,
        "retractions":self.retracts,"recoveries_or_stationary_prime":self.primes,"feed_mm_s":{"minimum":self.feed_min,"maximum":self.feed_max},
        "acceleration_mm_s2":self.accelerations,"modes":self.modes,"mode_trace":self.mode_trace.evidence(),"e_resets":self.resets,"first_layer":self.first,"unresolved_motion_commands":self.unknown_motion})
    }
    fn temperature_policy(&self) -> Vec<Value> {
        self.temperatures
            .iter()
            .map(|v| json!({"heater":v["heater"],"target_c":v["target_c"],"wait":v["wait"]}))
            .collect()
    }
    fn fan_policy(&self) -> Vec<Value> {
        self.fan_changes
            .iter()
            .map(|v| json!({"z_mm":v["z_mm"],"channel":v["channel"],"fraction":v["fraction"]}))
            .collect()
    }
    fn retraction_policy(&self) -> Value {
        json!({"retraction_count":self.retracts.len(),"recovery_or_prime_count":self.primes.len(),"retracted_command_mm3":self.retracts.iter().filter_map(|v|v["commanded_mm3"].as_f64()).sum::<f64>()})
    }
}

fn heater_triple(bed: f64, nozzle: f64, chamber: f64) -> [Value; 3] {
    [
        json!({"heater":"bed","target_c":bed,"wait":false}),
        json!({"heater":"nozzle","target_c":nozzle,"wait":false}),
        json!({"heater":"chamber","target_c":chamber,"wait":false}),
    ]
}

// The bound donor repeats its existing, non-waiting M140 S45 after the first
// layer. Keep the command in chronological evidence; only its explicit file
// setpoint effect is redundant. The native startup carries the DECLARED
// triple (its own targets are audited against the declaration by the byte
// audit); the donor's first three commands are its captured triple. Macro-
// internal/runtime bed changes remain advisory captured effects.
fn one_repeated_bed_setpoint(
    donor: &[Value],
    native: &[Value],
    declared: &[Value; 3],
    captured: &[Value; 3],
) -> bool {
    donor.len() == 4
        && native == declared.as_slice()
        && donor[..3] == captured[..]
        && donor[3] == donor[0]
}

fn repeated_bed_set_rule(
    machine: &super::MachineProfile,
    native_events: &[Event],
    native_origins: &[super::CommandOrigin],
    reference: &[Event],
    donor: &Policy,
    native: &Policy,
    arguments: &StartupArguments,
) -> Option<Value> {
    let donor_commands = donor.temperature_policy();
    let native_commands = native.temperature_policy();
    let declared = heater_triple(arguments.bed_c, arguments.hotend_c, arguments.chamber_c);
    let c = &arguments.captured_reference;
    let captured = heater_triple(c.bed_c, c.hotend_c, c.chamber_c);
    let native_startup_command = format!(
        "M140 S{}",
        super::startup::temperature_text(arguments.bed_c)
    );
    let native_bed = native_events
        .iter()
        .zip(native_origins)
        .filter(|(event, origin)| {
            origin.phase != Phase::Ending
                && matches!(&event.kind, EventKind::Temperature { heater, .. } if heater == "bed")
        })
        .collect::<Vec<_>>();
    if machine.reference_sha256 != super::machine::Q2_REFERENCE_SHA256
        || native_events.len() != native_origins.len()
        || !one_repeated_bed_setpoint(&donor_commands, &native_commands, &declared, &captured)
        || [27_u64, 28, 29, 189]
            .iter()
            .zip(&donor.temperatures)
            .any(|(line, row)| row["at"]["line"].as_u64() != Some(*line))
        || machine
            .reference_gcode
            .lines()
            .nth(188)
            .and_then(super::machine::clean)
            .as_deref()
            != Some("M140 S45")
        || !reference.iter().any(|event| {
            event
                .source_line
                .is_some_and(|line| line > 29 && line < 189)
                && event
                    .volumes
                    .deposited_command_mm3
                    .is_some_and(|volume| volume > 0.)
        })
        || native_bed.len() != 1
        || native_bed[0].1.phase != Phase::Startup
        || native_bed[0].0.raw_command.as_deref() != Some(native_startup_command.as_str())
    {
        return None;
    }
    Some(
        json!({"state":"source_rule_conformant","rule":"captured_redundant_bed_setpoint/v1",
        "reference_sha256":machine.reference_sha256,"reference_lines":[27,189],
        "reference_reassertion":"M140 S45","native_startup_command":native_startup_command,
        "declared_bed_c":arguments.bed_c,"captured_reference_bed_c":c.bed_c,
        "declared_bed_equals_captured":arguments.bed_c == c.bed_c,
        "declared_source":arguments.source,
        "donor_equivalent":false,
        "scope":"Only explicit file M140 setpoint semantics: the bound donor repeats its own non-waiting target after first deposition; native retains its declared startup target once. A declared bed target that differs from the donor's is a reported PRINT_START argument difference, not a donor equivalence. Actual bed response and any macro/runtime setpoint changes are unverified."}),
    )
}

fn temperature_policy_row(reference: Value, native: Value, rule: Option<&Value>) -> Value {
    // This captured donor reasserts its bed target after deposition. Matching
    // heater arrays do not bind the native command to that motion-relative
    // point, even when the fourth heater command has the same arguments.
    json!({
        "id":"temperature_policy","reference":reference,"native":native,
        "state":if rule.is_some() {"source_rule_conformant"} else {"unqualified_difference"},
        "scope":"Ordered explicit heater target/wait commands before ending. Identical command arrays do not establish motion-relative placement; only the pinned three-versus-four bed-setpoint rule qualifies the captured difference.",
        "qualification":rule,
    })
}

// Layer groups describe each file's own chronology. They are not a mapping
// between donor and native strata or objects. Keep located commands as well as
// signatures: an absent macro cannot disappear inside aggregate fan/E checks.
#[derive(Default)]
struct BodyActions {
    groups: BTreeMap<usize, Vec<Value>>,
    commands: BTreeSet<String>,
    families: BTreeSet<String>,
}
impl BodyActions {
    fn observe(&mut self, group: usize, e: &Event, location: Value) {
        self.groups.entry(group).or_default();
        if matches!(
            e.kind,
            EventKind::Motion | EventKind::Extruder { .. } | EventKind::Annotation { .. }
        ) {
            return;
        }
        let Some(raw) = e.raw_command.as_deref() else {
            return;
        };
        let Some(command) = raw.split_whitespace().next() else {
            return;
        };
        self.commands.insert(raw.into());
        self.families.insert(command.into());
        self.groups.get_mut(&group).unwrap().push(json!({
            "command":command,"raw_command":raw,"location":location,
            "kind":e.kind,"timing":e.timing,"execution_uncertain":e.execution_uncertain,
            "attributed_layer":e.layer
        }));
    }
    fn policy(&self) -> Value {
        json!(self.groups.iter().map(|(group, rows)| json!({
            "transition":group,"commands":rows.iter().map(|r| &r["raw_command"]).collect::<Vec<_>>()
        })).collect::<Vec<_>>())
    }
    fn evidence(&self, other: &Self) -> Value {
        json!({"groups":self.groups.iter().map(|(group, rows)| json!({
            "transition":group,"commands":rows.iter().map(|row| {
                let mut row = row.clone();
                row["other_file_presence"] = json!(if !other.families.contains(row["command"].as_str().unwrap()) {
                    "command_family_absent"
                } else if !other.commands.contains(row["raw_command"].as_str().unwrap()) {
                    "exact_arguments_absent"
                } else {
                    "present_without_layer_correspondence"
                });
                row
            }).collect::<Vec<_>>()
        })).collect::<Vec<_>>(),
        "command_families_absent_from_other_file":self.families.difference(&other.families).collect::<Vec<_>>()})
    }
}

pub(super) fn compare(
    plan: &ExecutionPlan,
    observed: &[Event],
    l: &Limits,
    operating: &Value,
    startup: &Value,
    object_markers: &Value,
) -> Result<(Value, Vec<String>), LoweringFailure> {
    let options = ImportOptions {
        dialect: deposition::Dialect::Qidi,
        filament_diameter_mm: BTreeMap::from([(0, plan.machine.filament_diameter_mm())]),
        limits: l.clone(),
        ..ImportOptions::default()
    };
    let reference = deposition::import_reader(plan.machine.reference_gcode.as_bytes(), &options)?;
    let start_end = plan.machine.startup().last().unwrap().0;
    let ending_begin = plan.machine.ending().first().unwrap().0;
    // CHANGE_LAYER precedes the donor's timelapse call; CURRENT_LAYER follows
    // it. Grouping by CURRENT_LAYER would wrongly attach that call backwards.
    let mut group = 0;
    let reference_groups: Vec<_> = plan
        .machine
        .reference_gcode
        .lines()
        .map(|raw| {
            if raw.trim() == "; CHANGE_LAYER" {
                group += 1;
            }
            group
        })
        .collect();
    let mut reference_actions = BodyActions::default();
    for e in &reference.events {
        if let Some(line) = e
            .source_line
            .filter(|n| *n > start_end && *n < ending_begin)
        {
            reference_actions.observe(
                reference_groups[line - 1],
                e,
                json!({"source_line":line,"event":e.id}),
            );
        }
    }
    let mut native_actions = BodyActions::default();
    let mut group = 0;
    for (i, (e, o)) in plan.events.iter().zip(&plan.origins).enumerate() {
        if o.phase == Phase::Ending {
            break;
        }
        if o.phase == Phase::Startup {
            continue;
        }
        if o.phase == Phase::Layer {
            group += 1;
        }
        native_actions.observe(
            group,
            e,
            json!({"event_index":i,"event":e.id,"phase":o.phase}),
        );
    }
    let mut r = Policy::default();
    for e in &reference.events {
        if e.source_line.is_some_and(|n| n >= ending_begin) {
            break;
        }
        r.observe(e, e.source_line.is_some_and(|n| n > start_end));
    }
    let mut n = Policy::default();
    for (e, o) in plan.events.iter().zip(&plan.origins) {
        if o.phase == Phase::Ending {
            break;
        }
        n.observe(e, o.phase != Phase::Startup);
    }
    let mut checks = Vec::new();
    let mut unresolved = Vec::new();
    let park_rule = super::conformance::park(plan)?;
    let fan_rule = json!({"state":"source_rule_conformant", "groups":operating["fan_groups"],
        "terminal_shutdown":operating["terminal_shutdown"]});
    let temperature_rule = repeated_bed_set_rule(
        &plan.machine,
        &plan.events,
        &plan.origins,
        &reference.events,
        &r,
        &n,
        &plan.startup_arguments,
    );
    // REPORT row, never a blocking reason of its own: the emitted PRINT_START
    // arguments beside the declared values and the captured FS00 reference.
    // Emitted == declared is the byte audit's blocking temperature_conformance
    // check; a declared-versus-captured difference (U4 §3: captured BED=45,
    // hot_plate_temp 60) is shown here rather than carried silently, and the
    // undeclared-plate case is blocked by plate_kind_undeclared in prepare.
    let a = &plan.startup_arguments;
    let emitted_start = plan
        .events
        .iter()
        .zip(&plan.origins)
        .filter(|(_, o)| o.phase == Phase::Startup)
        .filter_map(|(e, _)| e.raw_command.as_deref())
        .find(|raw| *raw == "PRINT_START" || raw.starts_with("PRINT_START "))
        .map(|raw| json!({"raw":raw,"arguments":super::startup::parse_print_start(raw).ok()}));
    let print_start_row = json!({
        "id":"print_start_arguments",
        "state":match a.source {
            StartupArgumentSource::DeclaredProfile if a.reference_differences.is_empty() => "declared_equals_captured_reference",
            StartupArgumentSource::DeclaredProfile => "declared_differs_from_captured_reference",
            StartupArgumentSource::CapturedReference => "captured_reference_carried_plate_kind_undeclared",
        },
        "emitted":emitted_start,
        "declared":{"source":a.source,"plate_kind":a.plate_kind,"material_id":a.material_id,
            "material_profile_sha256":a.material_profile_sha256,"profile_pointers":a.profile_pointers,
            "bed_c":a.bed_c,"hotend_c":a.hotend_c,"chamber_c":a.chamber_c,"extruder":a.extruder,
            "other_layers_bed_c":a.other_layers_bed_c,"other_layers_hotend_c":a.other_layers_hotend_c},
        "captured_reference":a.captured_reference,
        "differences":a.reference_differences,
        "scope":"Report row: emitted PRINT_START arguments against the declared profile values and the captured FS00 reference. Emitted == declared is enforced by the byte audit (temperature_conformance); the reference difference is informational."
    });
    let mut check = |id: &str, a: Value, b: Value, scope: &str| {
        // Equal aggregate retraction counts/volumes cannot qualify an
        // independently detected command-feed divergence.
        let capped_wipe = id == "retraction_policy"
            && (operating["retraction"]["feed_cap_applied"] == true
                || operating["terminal_retraction"]["feed_cap_applied"] == true);
        // The only source-bound thermal rule in this pinned machine scope is
        // the three-versus-four reassertion. Array equality alone is not a
        // thermal chronology proof and must retain its unresolved reason.
        let equal = a == b && !capped_wipe && id != "temperature_policy";
        let rule = if equal {
            None
        } else if id == "ending" {
            Some(&park_rule)
        } else if id == "object_marker_derivation" {
            Some(object_markers)
        } else if id == "startup_and_prime" {
            Some(startup)
        } else if id == "fan_policy"
            && operating["fan_groups"]["state"] == "source_rule_conformant"
            && operating["terminal_shutdown"]["state"] == "source_rule_conformant"
        {
            Some(&fan_rule)
        } else if id == "temperature_policy" {
            temperature_rule.as_ref()
        } else if id == "retraction_policy"
            && operating["retraction"]["state"] == "source_rule_conformant"
            && operating["terminal_retraction"]["state"] == "source_rule_conformant"
        {
            Some(&operating["retraction"])
        } else {
            None
        };
        checks.push(if id == "temperature_policy" {
            temperature_policy_row(a, b, rule)
        } else {
            json!({"id":id,"reference":a,"native":b,"state":if equal{"equivalent"}else if rule.is_some(){"source_rule_conformant"}else{"unqualified_difference"},"scope":scope,"qualification":rule})
        });
        if !equal && rule.is_none() {
            unresolved.push(unqualified_reference_reason(id));
        }
    };
    let reference_start: Vec<_> = plan.machine.startup().into_iter().map(|(_, c)| c).collect();
    let native_start: Vec<_> = plan
        .events
        .iter()
        .zip(&plan.origins)
        .filter(|(_, o)| o.phase == Phase::Startup)
        .filter_map(|(e, _)| e.raw_command.clone())
        .collect();
    check(
        "startup_and_prime",
        json!(reference_start),
        json!(native_start),
        "Fixed macro/prime commands remain exact; native definitions and layer count are independently reopened, donor display progress is omitted; macro effects remain unresolved",
    );
    let reference_end: Vec<_> = plan.machine.ending().into_iter().map(|(_, c)| c).collect();
    let native_end: Vec<_> = plan
        .events
        .iter()
        .zip(&plan.origins)
        .filter(|(_, o)| o.phase == Phase::Ending)
        .filter_map(|(e, _)| e.raw_command.clone())
        .collect();
    check(
        "ending",
        json!(reference_end),
        json!(native_end),
        "Every physical end action through EOF, including commands after EXECUTABLE_BLOCK_END, and park Z; a changed park is a located operating difference. Matching commands do not resolve unknown macro effects",
    );
    check(
        "fan_policy",
        json!(r.fan_policy()),
        json!(n.fan_policy()),
        "Channel transitions at annotated reference Z versus native stratum Z; different layer schedules are not silently aligned",
    );
    check(
        "retraction_policy",
        r.retraction_policy(),
        n.retraction_policy(),
        "All negative command extrusion, including wipe retraction, and positive stationary recoveries; not delivered volume",
    );
    check(
        "object_marker_derivation",
        json!(
            reference
                .events
                .iter()
                .filter(|e| e
                    .raw_command
                    .as_deref()
                    .is_some_and(|raw| raw.starts_with("EXCLUDE_OBJECT_START ")
                        || raw.starts_with("EXCLUDE_OBJECT_END ")))
                .map(|e| json!({"line":e.source_line,"command":e.raw_command}))
                .collect::<Vec<_>>()
        ),
        object_markers["markers"].clone(),
        "Native scheduled identities and visits independently define balanced command ranges. Donor names/counts are retained as evidence, not equated to native objects. Historical API/configuration does not qualify installed cancellation, support dependencies or vendor M624/M625 actions",
    );
    check(
        "body_machine_actions",
        reference_actions.policy(),
        native_actions.policy(),
        "Ordered non-motion commands within each file's own layer transitions (0 is the prelude). Motion and extrusion events are excluded; unresolved reference motions are counted in reference.unresolved_motion_commands, not located by this check. No donor/native layer or object correspondence is inferred. Native EXCLUDE_OBJECT ranges are checked separately by object_marker_derivation; all raw donor/native marker differences remain visible here. Other missing macros and argument differences remain unqualified, including runtime-dependent TIMELAPSE_TAKE_FRAME; native metadata conformance does not qualify other body actions",
    );
    // Per-deposition-group rules do not cover the donor's terminal wipe,
    // spiral lift and fan shutdown before MACHINE_END_GCODE_START. Preserve
    // these exact locations separately so aggregate conformance cannot hide
    // an omitted physical operation after the last native deposition.
    let last_reference_deposition = reference
        .events
        .iter()
        .filter(|e| {
            e.source_line.is_some_and(|line| line < ending_begin)
                && e.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
        })
        .filter_map(|e| e.source_line)
        .max()
        .unwrap_or(start_end);
    let reference_terminal = plan
        .machine
        .reference_gcode
        .lines()
        .enumerate()
        .filter(|(i, _)| i + 1 > last_reference_deposition && i + 1 < ending_begin)
        .filter_map(|(i, raw)| {
            super::machine::clean(raw).map(|command| json!({"line":i + 1,"command":command}))
        })
        .collect::<Vec<_>>();
    let last_native_deposition = plan
        .origins
        .iter()
        .rposition(|o| o.phase == Phase::Deposition)
        .unwrap();
    let native_terminal = observed
        .iter()
        .zip(&plan.origins)
        .skip(last_native_deposition + 1)
        .take_while(|(_, o)| o.phase != Phase::Ending)
        .map(|(e, _)| json!({"event":e.id,"line":e.source_line,"command":e.raw_command,"kind":e.kind}))
        .collect::<Vec<_>>();
    check(
        "terminal_body_actions",
        json!(reference_terminal),
        json!(native_terminal),
        "Located commands after final deposition and before the end template; inter-path fan/wipe conformance cannot qualify missing terminal actions",
    );
    check(
        "temperature_policy",
        json!(r.temperature_policy()),
        json!(n.temperature_policy()),
        "Ordered explicit heater target/wait commands before ending; a repeated donor bed setpoint needs its own bounded rule, and located occurrences remain below",
    );
    check(
        "first_layer",
        json!(r.first),
        json!(n.first),
        "Reference Z is donor stratum annotation, not a recovered physical coordinate frame; height kinds remain distinct",
    );
    check(
        "feed_policy",
        json!([r.feed_min, r.feed_max]),
        json!([n.feed_min, n.feed_max]),
        "Observed body feed range; the independent byte audit separately enforces captured hard axis limits",
    );
    r.accelerations.sort_by(f64::total_cmp);
    n.accelerations.sort_by(f64::total_cmp);
    check(
        "acceleration_policy",
        json!(r.accelerations),
        json!(n.accelerations),
        "Explicit M204 acceleration values, not a measured motion response",
    );
    check(
        "extrusion_reset_policy",
        json!(
            r.resets
                .iter()
                .map(|v| v["parameters"].clone())
                .collect::<Vec<_>>()
        ),
        json!(
            n.resets
                .iter()
                .map(|v| v["parameters"].clone())
                .collect::<Vec<_>>()
        ),
        "Retain reset frequency and values; no inferred equivalence across different chronology",
    );
    checks.push(print_start_row);
    let mode_row = mode_comparison(&r.mode_trace, &n.mode_trace);
    if mode_row["state"] != "equivalent" {
        unresolved.push(unqualified_reference_reason("coordinate_extrusion_modes"));
    }
    checks.push(mode_row);
    let bounds = plan.machine.motion_bounds();
    let mut native_outside = 0usize;
    for (e, o) in plan.events.iter().zip(&plan.origins).filter(|(_, o)| {
        matches!(
            o.phase,
            Phase::Travel | Phase::Deposition | Phase::Wipe | Phase::Lift
        )
    }) {
        let _ = o;
        for s in &e.spans {
            for p in [s.start, s.end] {
                if (0..3).any(|i| p.0[i] < bounds.min.0[i] || p.0[i] > bounds.max.0[i]) {
                    native_outside += 1;
                }
            }
        }
    }
    checks.push(json!({"id":"motion_bounds","state":if native_outside==0{"within_captured_limits"}else{"failed"},"native_outside_count":native_outside,"limits":bounds,"reference_unresolved_motion_commands":r.unknown_motion,"scope":"Changed model bounds are allowed inside captured limits; unknown reference macro motion is not qualified"}));
    if native_outside > 0 {
        unresolved.push(
            "reference_difference/motion_bounds: native motion exceeds captured machine limits"
                .into(),
        );
    }
    Ok((
        json!({"reference_sha256":plan.machine.reference_sha256,"reference_profile_sha256":plan.machine.reference_profile_sha256,"snapshot_sha256":plan.machine.snapshot_sha256,
        "checks":checks,"reference":r.evidence(),"native":n.evidence(),"macro_effects":plan.machine.macro_evidence(),
        "body_machine_actions":{"reference":reference_actions.evidence(&native_actions),"native":native_actions.evidence(&reference_actions),"scope":"Located non-motion commands and file-local transitions; motion/extrusion excluded (see reference.unresolved_motion_commands). Cross-file presence is not per-layer equivalence or resolved macro execution"},
        "terminal_retraction_conformance":operating["terminal_retraction"],
        "terminal_shutdown_conformance":operating["terminal_shutdown"],
        "object_marker_conformance":object_markers,
        "qualification":"Nominal offline command comparison; every unqualified operating difference blocks completeness.",
        "travel_scope":"Centerline and feed bounds only; not swept-head or physical foundation qualification.","firmware_scope":"Historical capture with unknown software version; no live or dispatch authorization."}),
        unresolved,
    ))
}

/// A deliberately narrower result than reference equivalence or print readiness.
/// Called only after the independent audit has reopened every emitted command.
/// Donor path-count/feed/reset differences and unknown firmware effects remain
/// in `checks`/`unresolved`; this records which machine command envelope was
/// actually checked for the exact output hash.
pub(super) fn bounded_machine_scope(
    comparison: &Value,
    machine: &super::MachineProfile,
    gcode_sha256: &str,
) -> Value {
    let rows = comparison["checks"].as_array();
    let mut issues = Vec::new();
    if comparison["reference_sha256"].as_str() != Some(machine.reference_sha256.as_str())
        || comparison["reference_profile_sha256"].as_str()
            != Some(machine.reference_profile_sha256.as_str())
        || comparison["snapshot_sha256"].as_str() != Some(machine.snapshot_sha256.as_str())
        || machine.reference_sha256 != super::machine::Q2_REFERENCE_SHA256
    {
        issues.push("reference_identity".to_string());
    }
    let mut states = Vec::new();
    for (id, allowed) in [
        (
            "startup_and_prime",
            &["equivalent", "source_rule_conformant"][..],
        ),
        ("ending", &["equivalent", "source_rule_conformant"][..]),
        ("fan_policy", &["equivalent", "source_rule_conformant"][..]),
        (
            "temperature_policy",
            &["equivalent", "source_rule_conformant"][..],
        ),
        ("first_layer", &["equivalent"][..]),
        (
            "feed_policy",
            &[
                "equivalent",
                "source_rule_conformant",
                "unqualified_difference",
            ][..],
        ),
        (
            "acceleration_policy",
            &[
                "equivalent",
                "source_rule_conformant",
                "unqualified_difference",
            ][..],
        ),
        ("coordinate_extrusion_modes", &["equivalent"][..]),
        (
            "extrusion_reset_policy",
            &[
                "equivalent",
                "source_rule_conformant",
                "unqualified_difference",
            ][..],
        ),
        ("motion_bounds", &["within_captured_limits"][..]),
    ] {
        let found = rows
            .into_iter()
            .flatten()
            .filter(|row| row["id"] == id)
            .collect::<Vec<_>>();
        let state = found.first().and_then(|row| row["state"].as_str());
        if found.len() != 1 || !state.is_some_and(|s| allowed.contains(&s)) {
            issues.push(id.to_string());
        }
        states.push(json!({"id":id,"state":state}));
    }
    let feed = &comparison["native"]["feed_mm_s"];
    let minimum = feed["minimum"].as_f64();
    let maximum = feed["maximum"].as_f64();
    if !matches!((minimum, maximum), (Some(a), Some(b)) if a.is_finite() && b.is_finite() && a > 0. && a <= b && b <= machine.max_feed_mm_s())
    {
        issues.push("native_feed_bound".into());
    }
    let accelerations = comparison["native"]["acceleration_mm_s2"].as_array();
    if !accelerations.is_some_and(|values| {
        !values.is_empty()
            && values.iter().all(|v| {
                v.as_f64().is_some_and(|a| {
                    a.is_finite() && a > 0. && a <= machine.max_acceleration_mm_s2()
                })
            })
    }) {
        issues.push("native_acceleration_bound".into());
    }
    let resets = comparison["native"]["e_resets"].as_array();
    if !resets.is_some_and(|values| {
        !values.is_empty()
            && values.iter().all(|v| {
                v["parameters"]
                    .as_object()
                    .is_some_and(|p| p.len() == 1 && p.get("E").and_then(Value::as_f64) == Some(0.))
            })
    }) {
        issues.push("native_extrusion_reset".into());
    }
    let first = &comparison["native"]["first_layer"];
    if !matches!((first["z_mm"].as_f64(), first["stratum_height_mm"].as_f64()), (Some(z), Some(h)) if z.is_finite() && h.is_finite() && z > 0. && h > 0.)
    {
        issues.push("native_first_layer".into());
    }
    let differences = rows
        .into_iter()
        .flatten()
        .filter(|row| row["state"] == "unqualified_difference")
        .filter_map(|row| row["id"].as_str())
        .collect::<Vec<_>>();
    json!({
        "schema":"3dp/native-machine-consequential-scope/1",
        "state":if issues.is_empty(){"checked_selected_fields"}else{"unverified"},
        "gcode_sha256":gcode_sha256,
        "reference_sha256":machine.reference_sha256,
        "reference_profile_sha256":machine.reference_profile_sha256,
        "snapshot_sha256":machine.snapshot_sha256,
        "reference_field_states":states,
        "native_feed_mm_s":feed,
        "captured_feed_max_mm_s":machine.max_feed_mm_s(),
        "captured_z_feed_max_mm_s":machine.max_z_feed_mm_s(),
        "captured_acceleration_max_mm_s2":machine.max_acceleration_mm_s2(),
        "native_e_resets":resets,
        "issues":issues,
        "unqualified_reference_differences":differences,
        "scope":"Exact audited output: source-rule or equivalent start/end including macro arguments, fan, temperature, first-layer Z/height, explicit modes, captured motion bounds and native feed/acceleration/reset limits. Donor feed/reset chronology and other differences are retained as unresolved, not qualified by these bounds.",
        "firmware":"Historical Q2 capture only; macro execution and installed firmware remain unverified.",
        "prusa":"Pinned Prusa output is a separate behavioral comparator, not a Q2 machine adapter or print qualification."
    })
}

/// Qualify only the three native command policies proven by the historical Q2
/// caps and the fresh independent exact-byte audit. Different donor values and
/// chronology stay in each row; other reference differences remain unresolved.
pub(super) fn qualify_bounded_policy_rows(
    comparison: &mut Value,
    unresolved: &mut Vec<String>,
    machine: &super::MachineProfile,
    gcode_sha256: &str,
) -> Value {
    let scope = bounded_machine_scope(comparison, machine, gcode_sha256);
    if scope["state"] != "checked_selected_fields" {
        return scope;
    }
    let native = comparison["native"].clone();
    let rows = comparison["checks"].as_array_mut().expect("Compared rows");
    for (id, rule, measured, rule_limit) in [
        (
            "feed_policy",
            "captured_q2_native_feed_cap/v1",
            native["feed_mm_s"].clone(),
            json!({"max_feed_mm_s":machine.max_feed_mm_s(),"max_z_feed_mm_s":machine.max_z_feed_mm_s()}),
        ),
        (
            "acceleration_policy",
            "captured_q2_m204_cap/v1",
            native["acceleration_mm_s2"].clone(),
            json!({"max_acceleration_mm_s2":machine.max_acceleration_mm_s2()}),
        ),
        (
            "extrusion_reset_policy",
            "native_g92_e0_reset/v1",
            native["e_resets"].clone(),
            json!({"required_command":"G92 E0"}),
        ),
    ] {
        let reason = unqualified_reference_reason(id);
        if unresolved.iter().filter(|r| *r == &reason).count() != 1 {
            continue;
        }
        let row = rows
            .iter_mut()
            .find(|row| row["id"] == id)
            .expect("Scope checked unique row");
        if row["state"] != "unqualified_difference" {
            continue;
        }
        row["state"] = json!("source_rule_conformant");
        row["qualification"] = json!({
            "state":"source_rule_conformant",
            "rule":rule,
            "exact_output_sha256":gcode_sha256,
            "captured_snapshot_sha256":machine.snapshot_sha256,
            "native_observed":measured,
            "rule_limit":rule_limit,
            "donor_equivalent":false,
            "scope":"Nominal command rule checked after exact-byte audit; changed duration, thermal response, pressure and firmware behavior are not qualified."
        });
        unresolved.retain(|r| r != &reason);
    }
    bounded_machine_scope(comparison, machine, gcode_sha256)
}

#[cfg(test)]
mod bounded_machine_scope_tests {
    use super::*;
    use std::path::PathBuf;

    fn imported_donor(machine: &super::super::MachineProfile) -> (Vec<Event>, Policy) {
        let options = ImportOptions {
            dialect: deposition::Dialect::Qidi,
            filament_diameter_mm: BTreeMap::from([(0, machine.filament_diameter_mm())]),
            limits: Limits::default(),
            ..ImportOptions::default()
        };
        let imported = deposition::import_reader(machine.reference_gcode.as_bytes(), &options)
            .expect("pinned QIDI donor imports");
        let start_end = machine.startup().last().unwrap().0;
        let ending_begin = machine.ending().first().unwrap().0;
        let mut policy = Policy::default();
        for event in &imported.events {
            if event.source_line.is_some_and(|line| line >= ending_begin) {
                break;
            }
            policy.observe(
                event,
                event.source_line.is_some_and(|line| line > start_end),
            );
        }
        assert_eq!(
            policy
                .temperatures
                .iter()
                .map(|row| row["at"]["line"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![27, 28, 29, 189]
        );
        assert_eq!(
            policy.temperature_policy(),
            vec![
                json!({"heater":"bed","target_c":45.0,"wait":false}),
                json!({"heater":"nozzle","target_c":220.0,"wait":false}),
                json!({"heater":"chamber","target_c":0.0,"wait":false}),
                json!({"heater":"bed","target_c":45.0,"wait":false}),
            ]
        );
        assert!(imported.events.iter().any(|event| {
            event
                .source_line
                .is_some_and(|line| line > 29 && line < 189)
                && event
                    .volumes
                    .deposited_command_mm3
                    .is_some_and(|volume| volume > 0.)
        }));
        (imported.events, policy)
    }

    fn imported_native_startup(
        machine: &super::super::MachineProfile,
        bed_replacement: Option<&str>,
        body_command: Option<&str>,
    ) -> (Vec<Event>, Vec<super::super::CommandOrigin>, Policy) {
        // startup::commands copies this captured template, excluding only
        // definitions/progress and substituting layer count. Import the actual
        // machine commands, then place any adverse after the startup phase.
        let mut commands = machine
            .startup()
            .into_iter()
            .map(|(_, command)| command)
            .collect::<Vec<_>>();
        assert_eq!(
            commands
                .iter()
                .filter(|command| {
                    command.starts_with("M140 ")
                        || command.starts_with("M104 ")
                        || command.starts_with("M141 ")
                })
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["M140 S45", "M104 S220", "M141 S0"]
        );
        if let Some(replacement) = bed_replacement {
            *commands
                .iter_mut()
                .find(|command| *command == "M140 S45")
                .unwrap() = replacement.into();
        }
        let startup_len = commands.len();
        if let Some(command) = body_command {
            commands.push(command.into());
        }
        let options = ImportOptions {
            dialect: deposition::Dialect::Qidi,
            filament_diameter_mm: BTreeMap::from([(0, machine.filament_diameter_mm())]),
            limits: Limits::default(),
            ..ImportOptions::default()
        };
        let gcode = format!("{}\n", commands.join("\n"));
        let imported = deposition::import_reader(gcode.as_bytes(), &options).unwrap();
        let origins = imported
            .events
            .iter()
            .map(|event| super::super::CommandOrigin {
                phase: if event.source_line.unwrap() > startup_len {
                    Phase::Deposition
                } else {
                    Phase::Startup
                },
                native_path: None,
                native_span: None,
                reference_line: None,
            })
            .collect::<Vec<_>>();
        let mut policy = Policy::default();
        for (event, origin) in imported.events.iter().zip(&origins) {
            policy.observe(event, origin.phase != Phase::Startup);
        }
        (imported.events, origins, policy)
    }

    #[test]
    fn imported_donor_and_native_temperature_history_refuses_changed_body_or_wait() {
        let machine = machine();
        let (reference, donor) = imported_donor(&machine);
        let (events, origins, native) = imported_native_startup(&machine, None, None);
        let captured = captured_arguments(&machine);
        let rule = repeated_bed_set_rule(
            &machine, &events, &origins, &reference, &donor, &native, &captured,
        );
        assert_eq!(
            temperature_policy_row(
                json!(donor.temperature_policy()),
                json!(native.temperature_policy()),
                rule.as_ref(),
            )["state"],
            "source_rule_conformant"
        );
        let rule = rule.unwrap();
        assert_eq!(rule["reference_lines"], json!([27, 189]));
        assert_eq!(rule["native_startup_command"], "M140 S45");
        assert_eq!(rule["rule"], "captured_redundant_bed_setpoint/v1");
        assert_eq!(rule["declared_bed_equals_captured"], true);
        assert_eq!(rule["donor_equivalent"], false);

        // A declared hot plate: native carries M140 S60 once, the donor keeps
        // its own 45/45 pair; the rule holds with the difference recorded.
        let hot = declared_arguments(&machine, 60.);
        let (events, origins, native) = imported_native_startup(&machine, Some("M140 S60"), None);
        let rule = repeated_bed_set_rule(
            &machine, &events, &origins, &reference, &donor, &native, &hot,
        )
        .expect("declared bed target is the native startup target");
        assert_eq!(rule["native_startup_command"], "M140 S60");
        assert_eq!(rule["declared_bed_c"], 60.);
        assert_eq!(rule["captured_reference_bed_c"], 45.);
        assert_eq!(rule["declared_bed_equals_captured"], false);
        assert_eq!(rule["donor_equivalent"], false);
        // Declared 60 while the file still says 45: no rule (the byte audit
        // blocks this file as temperature_mismatch before any qualification).
        let (events, origins, native) = imported_native_startup(&machine, None, None);
        assert!(
            repeated_bed_set_rule(
                &machine, &events, &origins, &reference, &donor, &native, &hot
            )
            .is_none()
        );

        for (replacement, body) in [
            (None, Some("M140 S45")),
            (Some("M140 S50"), None),
            (Some("M190 S45"), None),
        ] {
            let (events, origins, native) = imported_native_startup(&machine, replacement, body);
            let changed_command = body.or(replacement).unwrap();
            let changed_index = events
                .iter()
                .rposition(|event| event.raw_command.as_deref() == Some(changed_command))
                .unwrap();
            let expected_target = if replacement == Some("M140 S50") {
                50.0
            } else {
                45.0
            };
            let expected_wait = replacement == Some("M190 S45");
            assert!(matches!(
                &events[changed_index].kind,
                EventKind::Temperature { heater, target_c, wait, .. }
                    if heater == "bed"
                        && *target_c == expected_target
                        && *wait == expected_wait
            ));
            if body.is_some() {
                assert_eq!(origins[changed_index].phase, Phase::Deposition);
            }
            let rule = repeated_bed_set_rule(
                &machine, &events, &origins, &reference, &donor, &native, &captured,
            );
            assert!(rule.is_none(), "replacement={replacement:?}, body={body:?}");
            let row = temperature_policy_row(
                json!(donor.temperature_policy()),
                json!(native.temperature_policy()),
                rule.as_ref(),
            );
            assert_eq!(row["state"], "unqualified_difference");
            assert!(row["qualification"].is_null());
            if body.is_some() {
                // The observed failure: four equal heater entries still put
                // the repeated bed command at an unbound native body point.
                assert_eq!(row["reference"], row["native"]);
            }
            if body.is_some() || replacement == Some("M140 S50") {
                let mut comparison = valid_comparison(&machine);
                comparison["checks"].as_array_mut().unwrap()[3] = row;
                issue(&machine, &comparison, "temperature_policy");
            }
        }
    }

    fn captured_arguments(machine: &super::super::MachineProfile) -> StartupArguments {
        super::super::startup::captured_arguments(machine, "test-material", &"b".repeat(64))
            .unwrap()
    }

    fn declared_arguments(machine: &super::super::MachineProfile, bed_c: f64) -> StartupArguments {
        let mut a = captured_arguments(machine);
        a.source = StartupArgumentSource::DeclaredProfile;
        a.plate_kind = Some(super::super::PlateKind::Hot);
        a.bed_c = bed_c;
        a
    }

    #[test]
    fn only_the_pinned_nonwaiting_bed_reassertion_is_redundant() {
        let captured = heater_triple(45., 220., 0.);
        let native = captured.to_vec();
        let mut donor = native.clone();
        donor.push(native[0].clone());
        assert!(one_repeated_bed_setpoint(
            &donor, &native, &captured, &captured
        ));
        for replacement in [
            json!({"heater":"bed","target_c":46.0,"wait":false}),
            json!({"heater":"bed","target_c":45.0,"wait":true}),
            json!({"heater":"nozzle","target_c":45.0,"wait":false}),
        ] {
            let mut changed = donor.clone();
            changed[3] = replacement;
            assert!(!one_repeated_bed_setpoint(
                &changed, &native, &captured, &captured
            ));
        }
        let mut changed = donor.clone();
        changed.swap(1, 3);
        assert!(!one_repeated_bed_setpoint(
            &changed, &native, &captured, &captured
        ));
        assert!(!one_repeated_bed_setpoint(
            &donor[..3],
            &native,
            &captured,
            &captured
        ));
        let mut native_repeat = native.clone();
        native_repeat.push(native[0].clone());
        assert!(!one_repeated_bed_setpoint(
            &donor,
            &native_repeat,
            &captured,
            &captured
        ));
        let mut changed_native = native.clone();
        changed_native[1]["target_c"] = json!(225.0);
        assert!(!one_repeated_bed_setpoint(
            &donor,
            &changed_native,
            &captured,
            &captured
        ));
        // A declared hot plate: the native triple is the declared one, the
        // donor's own triple stays captured; a native file still at 45 or a
        // donor that does not repeat its own target is not the rule.
        let declared = heater_triple(60., 220., 0.);
        assert!(one_repeated_bed_setpoint(
            &donor, &declared, &declared, &captured
        ));
        assert!(!one_repeated_bed_setpoint(
            &donor, &native, &declared, &captured
        ));
        let mut donor_hot = declared.to_vec();
        donor_hot.push(declared[0].clone());
        assert!(!one_repeated_bed_setpoint(
            &donor_hot, &declared, &declared, &captured
        ));
    }

    fn mode_trace(prelude: &[&str], later: &[&str]) -> ModeTrace {
        let mut trace = ModeTrace::default();
        for command in prelude {
            trace.command(command);
        }
        trace.motion(json!({"line":42}));
        for command in later {
            trace.command(command);
        }
        trace
    }

    #[test]
    fn imported_e_only_movement_before_m83_refuses_file_mode_equivalence() {
        fn imported_trace(commands: &str) -> ModeTrace {
            let options = ImportOptions {
                dialect: deposition::Dialect::Qidi,
                ..ImportOptions::default()
            };
            let imported = deposition::import_reader(commands.as_bytes(), &options).unwrap();
            let e_only = imported
                .events
                .iter()
                .find(|event| event.raw_command.as_deref() == Some("G1 E-.8 F1800"))
                .expect("the actual E-only command must be imported");
            assert!(matches!(e_only.kind, EventKind::Extruder { .. }));
            let mut policy = Policy::default();
            for event in &imported.events {
                policy.observe(event, true);
            }
            assert_eq!(
                policy.mode_trace.first_motion.as_ref().unwrap()["line"].as_u64(),
                e_only.source_line.map(|line| line as u64)
            );
            policy.mode_trace
        }

        // The importer must classify this actual four-line G-code as a body
        // movement before M83. A constructed EventKind alone does not prove it.
        let late = imported_trace("G21\nG90\nG1 E-.8 F1800\nM83\n");
        assert_eq!(late.prelude, vec![String::from("G21"), String::from("G90")]);
        assert_eq!(late.after_first_motion, vec![String::from("M83")]);
        assert!(!late.stable_q2_body());

        let before = imported_trace("G21\nG90\nM83\nG1 E-.8 F1800\n");
        assert_eq!(
            before.prelude,
            vec![
                String::from("G21"),
                String::from("G90"),
                String::from("M83")
            ]
        );
        assert!(before.after_first_motion.is_empty());
        assert!(before.stable_q2_body());
        assert_eq!(mode_comparison(&before, &before)["state"], "equivalent");
        assert_eq!(
            mode_comparison(&before, &late)["state"],
            "unqualified_difference"
        );
    }

    #[test]
    fn body_modes_require_one_stable_pre_motion_setting_per_domain() {
        assert!(is_body_movement(&EventKind::Motion));
        assert!(is_body_movement(&EventKind::Extruder {
            filament_delta_mm: Some(-0.8),
            recovered_mm: None,
        }));
        let mut e_only_first = ModeTrace::default();
        e_only_first.command("G21");
        e_only_first.command("G90");
        if is_body_movement(&EventKind::Extruder {
            filament_delta_mm: Some(-0.8),
            recovered_mm: None,
        }) {
            e_only_first.motion(json!({"line":69,"command":"G1 E-.8"}));
        }
        e_only_first.command("M83");
        assert!(!e_only_first.stable_q2_body());
        for prelude in [["G90", "G21", "M83"], ["G21", "G90", "M83"]] {
            assert!(mode_trace(&prelude, &[]).stable_q2_body());
        }
        for (prelude, later) in [
            (vec!["G21", "M83"], vec!["G90"]),
            (vec!["G21", "G90"], vec!["M83"]),
            (vec!["G21", "G90", "M83"], vec!["G90"]),
            (vec!["G21", "G90", "M83"], vec!["M83"]),
            (vec!["G21", "G91", "M83"], vec!["G90"]),
            (vec!["G21", "G90", "M82"], vec!["M83"]),
            (vec!["G21", "G90", "M83", "G90"], vec![]),
        ] {
            assert!(!mode_trace(&prelude, &later).stable_q2_body());
        }
        // A set comparison would call these two histories equal.
        let stable = mode_trace(&["G21", "G90", "M83"], &[]);
        let changed = mode_trace(&["G21", "G91", "M83"], &["G90"]);
        assert!(!changed.stable_q2_body());
        assert_ne!(stable.evidence(), changed.evidence());

        let row = mode_comparison(&stable, &changed);
        assert_eq!(row["state"], "unqualified_difference");
        let machine = machine();
        let mut comparison = valid_comparison(&machine);
        let mode_check = comparison["checks"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|check| check["id"] == "coordinate_extrusion_modes")
            .unwrap();
        *mode_check = row;
        issue(&machine, &comparison, "coordinate_extrusion_modes");
        let mut unresolved = [
            "feed_policy",
            "acceleration_policy",
            "extrusion_reset_policy",
            "coordinate_extrusion_modes",
        ]
        .iter()
        .map(|id| unqualified_reference_reason(id))
        .collect::<Vec<_>>();
        let report = qualify_bounded_policy_rows(
            &mut comparison,
            &mut unresolved,
            &machine,
            &"c".repeat(64),
        );
        assert_eq!(report["state"], "unverified");
        for id in [
            "feed_policy",
            "acceleration_policy",
            "extrusion_reset_policy",
        ] {
            assert!(unresolved.contains(&unqualified_reference_reason(id)));
        }
    }

    fn machine() -> super::super::MachineProfile {
        let reference = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode");
        super::super::MachineProfile::captured_q2(
            &reference,
            super::super::machine::Q2_REFERENCE_SHA256,
            &Limits::default(),
        )
        .unwrap()
    }

    fn valid_comparison(machine: &super::super::MachineProfile) -> Value {
        json!({
            "reference_sha256":machine.reference_sha256,
            "reference_profile_sha256":machine.reference_profile_sha256,
            "snapshot_sha256":machine.snapshot_sha256,
            "checks":[
                {"id":"startup_and_prime","state":"source_rule_conformant"},
                {"id":"ending","state":"source_rule_conformant"},
                {"id":"fan_policy","state":"source_rule_conformant"},
                {"id":"temperature_policy","state":"equivalent"},
                {"id":"first_layer","state":"equivalent"},
                {"id":"feed_policy","state":"unqualified_difference"},
                {"id":"acceleration_policy","state":"unqualified_difference"},
                {"id":"coordinate_extrusion_modes","state":"equivalent"},
                {"id":"extrusion_reset_policy","state":"unqualified_difference"},
                {"id":"motion_bounds","state":"within_captured_limits"}
            ],
            "native":{
                "feed_mm_s":{"minimum":1.0,"maximum":machine.max_feed_mm_s()/2.0},
                "acceleration_mm_s2":[machine.max_acceleration_mm_s2()/2.0],
                "e_resets":[{"parameters":{"E":0.0}}],
                "first_layer":{"z_mm":0.2,"stratum_height_mm":0.2}
            }
        })
    }

    fn issue(machine: &super::super::MachineProfile, comparison: &Value, expected: &str) {
        let report = bounded_machine_scope(comparison, machine, &"a".repeat(64));
        assert_eq!(report["state"], "unverified");
        assert_eq!(report["issues"], json!([expected]));
    }

    #[test]
    fn selected_field_scope_refuses_each_missing_or_changed_authority() {
        let machine = machine();
        let valid = valid_comparison(&machine);
        let passed = bounded_machine_scope(&valid, &machine, &"a".repeat(64));
        assert_eq!(passed["state"], "checked_selected_fields");
        assert_eq!(passed["issues"], json!([]));
        assert!(
            passed["unqualified_reference_differences"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row.as_str() == Some("feed_policy")))
        );

        let mut changed = valid.clone();
        changed["checks"][3]["state"] = json!("unqualified_difference");
        issue(&machine, &changed, "temperature_policy");

        let mut missing = valid.clone();
        missing["checks"]
            .as_array_mut()
            .unwrap()
            .retain(|row| row["id"] != "first_layer");
        issue(&machine, &missing, "first_layer");
        let mut duplicate = valid.clone();
        duplicate["checks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"first_layer","state":"equivalent"}));
        issue(&machine, &duplicate, "first_layer");

        let mut changed = valid.clone();
        changed["native"]["feed_mm_s"]["maximum"] = json!(machine.max_feed_mm_s() + 1.0);
        issue(&machine, &changed, "native_feed_bound");
        let mut changed = valid.clone();
        changed["native"]["acceleration_mm_s2"] = json!([machine.max_acceleration_mm_s2() + 1.0]);
        issue(&machine, &changed, "native_acceleration_bound");
        let mut changed = valid.clone();
        changed["native"]["acceleration_mm_s2"] = json!([]);
        issue(&machine, &changed, "native_acceleration_bound");

        for parameters in [json!({"E":0.0,"X":0.0}), json!({"E":1.0})] {
            let mut changed = valid.clone();
            changed["native"]["e_resets"][0]["parameters"] = parameters;
            issue(&machine, &changed, "native_extrusion_reset");
        }
        let mut changed = valid.clone();
        changed["checks"][9]["state"] = json!("failed");
        issue(&machine, &changed, "motion_bounds");
        let mut changed = valid;
        changed["reference_sha256"] = json!("0".repeat(64));
        issue(&machine, &changed, "reference_identity");
    }

    #[test]
    fn only_cap_bounded_feed_acceleration_and_e0_reset_differences_are_qualified() {
        let machine = machine();
        let mut comparison = valid_comparison(&machine);
        for id in [
            "retraction_policy",
            "body_machine_actions",
            "terminal_body_actions",
        ] {
            comparison["checks"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"state":"unqualified_difference"}));
        }
        let original = [
            "feed_policy",
            "acceleration_policy",
            "extrusion_reset_policy",
            "retraction_policy",
            "body_machine_actions",
            "terminal_body_actions",
        ];
        let mut unresolved = original
            .iter()
            .map(|id| unqualified_reference_reason(id))
            .collect::<Vec<_>>();
        let scope = qualify_bounded_policy_rows(
            &mut comparison,
            &mut unresolved,
            &machine,
            &"a".repeat(64),
        );
        assert_eq!(scope["state"], "checked_selected_fields");
        for (id, rule) in [
            ("feed_policy", "captured_q2_native_feed_cap/v1"),
            ("acceleration_policy", "captured_q2_m204_cap/v1"),
            ("extrusion_reset_policy", "native_g92_e0_reset/v1"),
        ] {
            let row = comparison["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["state"], "source_rule_conformant");
            assert_eq!(row["qualification"]["rule"], rule);
            assert_eq!(row["qualification"]["donor_equivalent"], false);
            assert!(!unresolved.contains(&unqualified_reference_reason(id)));
        }
        for id in [
            "retraction_policy",
            "body_machine_actions",
            "terminal_body_actions",
        ] {
            let row = comparison["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["state"], "unqualified_difference");
            assert!(unresolved.contains(&unqualified_reference_reason(id)));
        }
        assert_eq!(unresolved.len(), 3);

        for (field, value, issue) in [
            (
                "feed_mm_s",
                json!({"minimum":1.0,"maximum":machine.max_feed_mm_s()+1.0}),
                "native_feed_bound",
            ),
            (
                "e_resets",
                json!([{"parameters":{"E":1.0}}]),
                "native_extrusion_reset",
            ),
        ] {
            let mut adverse = valid_comparison(&machine);
            adverse["native"][field] = value;
            let mut reasons = [
                "feed_policy",
                "acceleration_policy",
                "extrusion_reset_policy",
            ]
            .iter()
            .map(|id| unqualified_reference_reason(id))
            .collect::<Vec<_>>();
            let result =
                qualify_bounded_policy_rows(&mut adverse, &mut reasons, &machine, &"b".repeat(64));
            assert_eq!(result["state"], "unverified");
            assert_eq!(result["issues"], json!([issue]));
            assert_eq!(reasons.len(), 3);
            for id in [
                "feed_policy",
                "acceleration_policy",
                "extrusion_reset_policy",
            ] {
                let row = adverse["checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["id"] == id)
                    .unwrap();
                assert_eq!(row["state"], "unqualified_difference");
                assert!(row["qualification"].is_null());
            }
        }
    }
}
