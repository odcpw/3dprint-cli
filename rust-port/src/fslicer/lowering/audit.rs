//! Deliberately separate, small interpreter for the emitted linear subset.
//! It does not call the emitter or FS02's parser to compute XYZ/E/feed behavior.
use super::fail;
use super::*;
use crate::deposition::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Fresh final-byte audit tied to these exact immutable inputs. This capability
/// cannot be deserialized, cloned, sent to another thread, or built from a
/// persisted AuditReport. It authorizes only the checked consuming FS09 path;
/// source files are NOT frozen by its lifetime and must be revalidated at use.
pub struct AuditedOutput<'a> {
    plan: &'a ExecutionPlan,
    output: &'a LoweredOutput,
    limits: &'a Limits,
    report: AuditReport,
    local: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Observational route selection, not part of any prepared/simulation identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditReuseDisposition {
    ReusedImmutableAudit,
    ColdAudit,
}

pub fn audit_output<'a>(
    plan: &'a ExecutionPlan,
    output: &'a LoweredOutput,
    limits: &'a Limits,
) -> Result<AuditedOutput<'a>, LoweringFailure> {
    plan.validate(limits)?;
    let report = if immutable_audit_tail(&plan.options) {
        without_tail_source_reads(|| {
            audit_tail(plan, output.gcode.as_bytes(), &output.sidecar, limits)
        })?
    } else {
        audit_tail(plan, output.gcode.as_bytes(), &output.sidecar, limits)?
    };
    Ok(AuditedOutput {
        plan,
        output,
        limits,
        report,
        local: std::marker::PhantomData,
    })
}

impl<'a> AuditedOutput<'a> {
    pub fn report(&self) -> &AuditReport {
        &self.report
    }

    pub(crate) fn for_emitted(
        self,
        limits: &Limits,
    ) -> Result<
        (
            &'a ExecutionPlan,
            &'a LoweredOutput,
            AuditReport,
            AuditReuseDisposition,
        ),
        LoweringFailure,
    > {
        let Self {
            plan,
            output,
            limits: audited_limits,
            report,
            local: _,
        } = self;
        if limits == audited_limits && immutable_audit_tail(&plan.options) {
            // REQUIRED at use, exactly as at the start of the cold audit. This
            // reopens manufacturing/profile sources and regenerates the plan.
            // MachineProfile::validate also rehashes the owned reference_gcode
            // consumed by comparison::compare; no external reference path is
            // read there. lift/park effective settings are compiled hash-checked
            // bytes. No filesystem-dependent audit-tail work is reused here.
            plan.validate(limits)?;
            Ok((
                plan,
                output,
                report,
                AuditReuseDisposition::ReusedImmutableAudit,
            ))
        } else {
            // Contact's rounded-geometry foundation replay is source-dependent.
            // Changed limits also require the full original audit. Release the
            // first report BEFORE allocating its cold replacement.
            drop(report);
            let report = audit(plan, output.gcode.as_bytes(), &output.sidecar, limits)?;
            Ok((plan, output, report, AuditReuseDisposition::ColdAudit))
        }
    }
}

// Preserve ordinary LoweringFailure values byte-for-byte inside the guarded
// result. A zero-read violation is a distinct failure, NEVER a retry of the
// audit or a replenishment of an existing aggregate allowance.
fn without_tail_source_reads<T>(
    action: impl FnOnce() -> Result<T, LoweringFailure>,
) -> Result<T, LoweringFailure> {
    use crate::manufacturing::validation_reads as reads;
    let guarded = || {
        reads::without_source_reads(|| {
            reads::require_zero_read_guard()?;
            Ok(action())
        })
    };
    let result = if reads::is_active() {
        // Share the caller's allowance and sticky failure state verbatim.
        guarded()
    } else {
        // with_limit requires a nonzero sentinel. The nested arena is ZERO
        // before any tail work, so this scope authorizes zero source bytes;
        // it encloses neither plan.validate nor any cold retry.
        reads::with_limit(1, guarded)
            .map_err(|e| fail("resource_budget", e.to_string()))?
            .0
    };
    result.map_err(|e| fail(&e.code, e.message))?
}

fn immutable_audit_tail(options: &ProcessOptions) -> bool {
    // Intentionally exhaustive: adding a process binding MUST review this
    // boundary. In particular future bridge_process: Some(_) must stay cold
    // until every additional source dependency has use-time validation.
    let ProcessOptions {
        // FS07 validation runs again through prepare; tail consumes only the
        // borrowed schedule/command values and its bound clearances.
        native_schedule: _,
        // All scalar controls affect only borrowed events/numeric checks.
        deposition_feed_mm_s: _,
        travel_feed_mm_s: _,
        acceleration_mm_s2: _,
        firmware_pressure_advance: _,
        planner_pressure_compensation: _,
        travel_clearance_mm: _,
        // prepare reopens/rederives these profile policies; tail uses owned
        // values plus immutable compiled effective settings for lift/park.
        operating_policy: _,
        retraction_mode: _,
        cooling_mode: _,
        // Rounded-geometry foundation replay performs additional source work.
        contact_process,
        // Bridge rounded-geometry/source replay remains outside reuse.
        bridge_process,
        // The declared plate kind is resolved by prepare into the plan's
        // startup_arguments; the tail reads only that owned value.
        plate_kind: _,
    } = options;
    contact_process.is_none() && bridge_process.is_none()
}

pub(super) fn parse(line: &str) -> Result<(&str, BTreeMap<char, f64>), LoweringFailure> {
    let mut words = line.split_whitespace();
    let command = words
        .next()
        .ok_or_else(|| fail("invalid_command", "Empty command."))?;
    let mut args = BTreeMap::new();
    for word in words {
        let key = word.chars().next().unwrap();
        if !key.is_ascii_uppercase() || word.len() < 2 {
            return Err(fail("invalid_command", "Invalid linear command word."));
        }
        let n = word[1..]
            .parse::<f64>()
            .map_err(|_| fail("invalid_command", format!("Invalid {word}")))?;
        if !n.is_finite() || args.insert(key, n).is_some() {
            return Err(fail(
                "invalid_command",
                "Nonfinite or repeated command field.",
            ));
        }
    }
    Ok((command, args))
}
fn close(a: f64, b: f64, t: f64, code: &str, location: usize) -> Result<(), LoweringFailure> {
    if !near(a, b, t) {
        Err(fail(
            code,
            format!("Line {location}: observed {a} differs from planned {b} (rounding bound {t})."),
        ))
    } else {
        Ok(())
    }
}

fn single_deposition_span(event: &Event) -> Result<&MotionSpan, LoweringFailure> {
    let [span] = event.spans.as_slice() else {
        return Err(fail(
            "material_accounting",
            "Deposited command must have exactly one source span.",
        ));
    };
    Ok(span)
}

/// Account only deposition commands independently reopened below. Source
/// memberships have already been re-clipped against their actual rounded XYZ.
/// Feature volumes are coverage measures and may overlap; object totals do not.
fn material_accounting(
    plan: &ExecutionPlan,
    recovered: &[Event],
    gcode_sha256: &str,
    deposited_command_mm3: f64,
    l: &Limits,
) -> Result<Value, LoweringFailure> {
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(fail(
            "material_accounting",
            "Native material source is missing.",
        ));
    };
    let declared = intent.manufacturing.profiles()?.material;
    // The exact captured material profile SHA is already source-verified by
    // plan.validate. Its retained effective settings carry density; an absent
    // or unsupported conversion leaves nominal grams unknown.
    let density = if let Some(process) = &plan.material_process {
        if process.profile_sha256.get("material") != Some(&declared.profile.sha256)
            || process.effective_settings_sha256 != machine::Q2_REFERENCE_PROFILE_SHA256
        {
            return Err(fail(
                "material_accounting",
                "Captured material/profile conversion changed.",
            ));
        }
        let settings = super::park::effective(l)?;
        match settings.pointer("/values/filament_density/0") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .or_else(|| value.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.)
                    .ok_or_else(|| {
                        fail(
                            "material_accounting",
                            "Captured profile density is invalid.",
                        )
                    })?,
            ),
        }
    } else {
        None
    };
    #[derive(Default)]
    struct ObjectVolume {
        deposited_mm3: f64,
        features: BTreeMap<String, f64>,
    }
    let mut objects = BTreeMap::<(String, u32, String), ObjectVolume>::new();
    let mut tools = BTreeMap::<u32, String>::new();
    let mut total = 0.;
    for event in recovered {
        let object = event.object_id.as_deref().ok_or_else(|| {
            fail(
                "material_accounting",
                "Deposited object identity is missing.",
            )
        })?;
        let tool = event
            .tool
            .ok_or_else(|| fail("material_accounting", "Deposited tool identity is missing."))?;
        let material = event.material_id.as_deref().ok_or_else(|| {
            fail(
                "material_accounting",
                "Deposited material identity is missing.",
            )
        })?;
        if material != declared.id.as_str() {
            return Err(fail(
                "material_accounting",
                "Emitted material differs from the bound source declaration.",
            ));
        }
        match tools.entry(tool) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(material.to_owned());
            }
            std::collections::btree_map::Entry::Occupied(slot)
                if slot.get().as_str() != material =>
            {
                return Err(fail(
                    "material_accounting",
                    "One emitted tool has conflicting declared materials.",
                ));
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
        let volume = event
            .volumes
            .deposited_command_mm3
            .filter(|v| v.is_finite() && *v > 0.)
            .ok_or_else(|| {
                fail(
                    "material_accounting",
                    "Deposited command volume is invalid.",
                )
            })?;
        let span = single_deposition_span(event)?;
        let entry = objects
            .entry((object.to_owned(), tool, material.to_owned()))
            .or_default();
        entry.deposited_mm3 += volume;
        total += volume;
        for membership in &span.memberships {
            let fraction = membership.end_fraction - membership.start_fraction;
            if !fraction.is_finite() || fraction <= 0. || fraction > 1. {
                return Err(fail(
                    "material_accounting",
                    "Reopened feature coverage fraction is invalid.",
                ));
            }
            *entry
                .features
                .entry(membership.feature_id.clone())
                .or_default() += volume * fraction;
        }
    }
    if !total.is_finite()
        || objects.values().any(|row| {
            !row.deposited_mm3.is_finite() || row.features.values().any(|v| !v.is_finite())
        })
        || total.to_bits() != deposited_command_mm3.to_bits()
    {
        return Err(fail(
            "material_accounting",
            "Per-object command volumes do not reconstruct the audited total.",
        ));
    }
    let grams = |mm3: f64| density.map(|d| mm3 * d / 1000.);
    if grams(total).is_some_and(|v| !v.is_finite())
        || objects
            .values()
            .any(|row| grams(row.deposited_mm3).is_some_and(|v| !v.is_finite()))
    {
        return Err(fail(
            "material_accounting",
            "Nominal command mass overflow.",
        ));
    }
    let rows = objects
        .into_iter()
        .map(|((object, tool, material), entry)| {
            json!({"object_id":object,"tool":tool,"declared_material_id":material,
                "deposited_command_mm3":entry.deposited_mm3,
                "nominal_command_grams":grams(entry.deposited_mm3),
                "feature_coverage_mm3":entry.features})
        })
        .collect::<Vec<_>>();
    let density_source = density.map(|_| {
        json!({
            "profile_sha256":declared.profile.sha256.as_str(),
            "profile_pointer":"/filament_density/0",
            "effective_settings_sha256":machine::Q2_REFERENCE_PROFILE_SHA256
        })
    });
    Ok(json!({"schema":"3dp/native-material-accounting/1",
        "gcode_sha256":gcode_sha256,"execution_sha256":plan.sha256.as_str(),
        "source_material_profile":{"id":declared.id.as_str(),"sha256":declared.profile.sha256.as_str()},
        "declared_tool_material":tools,
        "loaded_tool_material":null,"physical_delivered_grams":null,
        "density_g_cm3":density,"density_source":density_source,"deposited_command_mm3":total,
        "nominal_command_grams":grams(total),"objects":rows,
        "scope":"Exact reimported model/support deposition commands only. Feature coverage is nonexclusive; startup, purge, wipe, retract, end-template and physical delivery are outside this volume. Declared tool/material is not loaded-spool verification."}))
}

/// The FS03 blocking byte audit as an explicit list (PLAN-AMENDMENTS §5, I10
/// third verdict; ROADMAP FS03 "Deliver"). Each entry is a refusal code this
/// audit family raises, or a blocking row family a package carries, with what
/// it covers. A refusal is an error from `audit`, so nothing in this list can
/// be reported as advisory; `FS03_ADVISORY_ROWS` is the whole advisory set.
pub const FS03_BLOCKING_AUDIT: &[(&str, &str)] = &[
    (
        "geometry_mismatch",
        "generated geometry: every emitted move end against the planned span",
    ),
    (
        "state_reset",
        "extrusion/reset modes: G90/M83/G92 E0/M221 exactly as planned",
    ),
    (
        "extrusion_mismatch|missing_extrusion|bead_volume_mismatch|retraction_mismatch|recovery_mismatch|missing_recovery|wipe_extrusion|material_accounting",
        "E accounting: per-command extrusion, retraction/recovery pairs, wipe and terminal outstanding filament",
    ),
    (
        "fan_mismatch|fan_source_mismatch|terminal_shutdown",
        "fan channels: M106 P<channel> S<target> per transition and the terminal shutdown",
    ),
    (
        "object_markers|object_association|object_definition|object_footprint",
        "object marker bytes: EXCLUDE_OBJECT_DEFINE/START/END names, balance and order",
    ),
    (
        "profile_mismatch|missing_profile|layer_metadata|reference_difference/first_layer",
        "first-layer Z/height and per-subspan width/height annotations",
    ),
    (
        "feed_mismatch|reference_difference/feed_policy|reference_difference/acceleration_policy",
        "feed and acceleration against the plan and the captured machine profile caps",
    ),
    (
        "out_of_bounds|reference_difference/motion_bounds",
        "travel and deposition bounds against the captured motion limits",
    ),
    (
        "print_start_argument_mismatch|temperature_mismatch|temperature_before_print_start",
        "every temperature command and PRINT_START argument equal to the declared values; no heater M-code before PRINT_START (L-24)",
    ),
    (
        "temperature_layer_schedule",
        "the declared profile's other-layer bed/nozzle target differs from its initial-layer target, and native lowering emits no layer-change heater command: the file would hold the initial-layer value on every layer",
    ),
    (
        "native_startup|startup_profile|park_conformance|wipe_conformance|terminal_retraction|terminal_lift_order",
        "fixed startup and ending actions byte-exact against the captured reference outside the templated heater lines",
    ),
    (
        "command_count|subspan_mismatch|stale_hash|invalid_command|invalid_metadata|process_attribution|purpose_attribution|empty_plan",
        "exact-file identity: command count, sidecar binding and hashes of the exact bytes",
    ),
    (
        "reference_difference/*",
        "every other unqualified machine-consequential comparison row (startup_and_prime, ending, temperature_policy, coordinate_extrusion_modes, extrusion_reset_policy, terminal_body_actions, body_machine_actions, retraction_policy)",
    ),
    (
        "plate_kind_undeclared",
        "no declared plate kind: captured reference start arguments carried, never selection-eligible",
    ),
    (
        "operating_policy/*|contact_process/*|bridge_process/scope|material_process|native_schedule/*|coverage",
        "plan-time blocking rows: unqualified operating differences, contact/bridge scope, unbound material conversion/cap, schedule rows, feature-mapping reclip",
    ),
    (
        "material_process (bound)|object_exclusion_execution",
        "unconditional pre-I10 rows on every package (bound-material donor-parity scope; installed exclude_object runtime behaviour): not checks, kept blocking under PLAN-AMENDMENTS §5 'nothing else is demoted'; named here so the decision is visible",
    ),
    (
        "machine_inventory/inventory_findings",
        "capture-integrity findings of the lexical macro inventory (inventory_budget_exceeded, invalid_configuration, ambiguous_macro_name, missing_macro_body, unsupported_template, unterminated_*): the macro text could not be bounded, so its effects are not even enumerable",
    ),
    (
        "(any macro-effect row without an FS03_ADVISORY_ROWS prefix)",
        "fail-closed default of fs03_advisory_family: a runtime-effect row this table does not name stays blocking",
    ),
];

/// The whole advisory set, as the EXACT leading text of each row family (the
/// row a package carries starts with it). These are the captured macro
/// runtime effects of PLAN-AMENDMENTS §5 (effects.rs barriers: G28,
/// Z_TILT_ADJUST, BED_MESH_CALIBRATE, overridden macros, opaque PRINT_END
/// branches) and the rows the same macro expansion attaches to the macros it
/// calls. The file bytes of every such call are still audited exactly
/// (startup/ending byte checks, temperature rows); what is advisory is only
/// the runtime effect behind the call. Reported with every package; never a
/// selection blocker. A row that matches no entry is blocking.
pub const FS03_ADVISORY_ROWS: &[(&str, &str)] = &[
    (
        "Captured PRINT_START/PRINT_END and Box binary-extension effects are unresolved;",
        "the captured macro blanket row: macro text emitted verbatim as opaque events with declared timing uncertainty",
    ),
    (
        "Unresolved captured runtime macro/geometry effects: ",
        "effects.rs barrier: G28, Z_TILT_ADJUST, BED_MESH_CALIBRATE, captured gcode_macro overrides and {-templated calls; an opaque event with Timing::Barrier and execution_uncertain",
    ),
    (
        "PRINT_START actions expanded from captured source;",
        "overridden macro PRINT_START: the runtime guards (Box presence/enabled, saved variables) of its verbatim body",
    ),
    (
        "PRINT_END has runtime idle-timeout/offset/Box branches;",
        "opaque PRINT_END branches",
    ),
    (
        "Captured runtime inputs are explicit offline assumptions",
        "runtime saved-variable inputs read by the captured macros (PRINT_START, PRINT_END, T0, UNLOAD_FILAMENT, G29, BEEP, set_zoffset, save_zoffset)",
    ),
    (
        "BED_MESH_CLEAR installed firmware behavior is unverified;",
        "bed_mesh module effect of a captured macro call, the sibling of the BED_MESH_CALIBRATE barrier",
    ),
    (
        "BEEP conditional runtime assumption:",
        "overridden macro BEEP: dwell conditional on a saved variable",
    ),
    (
        "set_zoffset assumes historical ",
        "overridden macro set_zoffset: historical homing_origin.z runtime state",
    ),
    (
        "Missing installed extension semantics: ",
        "Box binary-extension command with no FS02 semantics (the command bytes are audited exactly)",
    ),
    (
        "Missing machine implementation: ",
        "lexical inventory: a command called by a captured macro with no captured implementation (binary extension)",
    ),
    (
        "machine_inventory/unresolved_template_calls: ",
        "lexical inventory: a captured macro calls a command whose name is resolved only at runtime",
    ),
];

/// The advisory family of one row, by exact leading text, or None. None is
/// blocking: classification is fail-closed, so a new or reworded runtime row
/// is never demoted by omission.
pub fn fs03_advisory_family(row: &str) -> Option<&'static str> {
    FS03_ADVISORY_ROWS
        .iter()
        .find(|(prefix, _)| row.starts_with(prefix))
        .map(|(prefix, _)| *prefix)
}

/// The inventory above as report data, published in every audit report's
/// `native_process.fs03_row_severity`.
pub fn fs03_row_severity() -> Value {
    let table = |rows: &[(&str, &str)]| {
        rows.iter()
            .map(|(code, covers)| json!({"code":code,"covers":covers}))
            .collect::<Vec<_>>()
    };
    json!({
        "blocking": table(FS03_BLOCKING_AUDIT),
        "advisory": table(FS03_ADVISORY_ROWS),
        "rule": "complete iff no blocking row; a row is advisory only if it starts with an advisory prefix (fs03_advisory_family), otherwise it is blocking"
    })
}

pub fn audit(
    plan: &ExecutionPlan,
    bytes: &[u8],
    sidecar: &Sidecar,
    l: &Limits,
) -> Result<AuditReport, LoweringFailure> {
    plan.validate(l)?;
    audit_tail(plan, bytes, sidecar, l)
}

pub(super) fn audit_tail(
    plan: &ExecutionPlan,
    bytes: &[u8],
    sidecar: &Sidecar,
    l: &Limits,
) -> Result<AuditReport, LoweringFailure> {
    if bytes.len() as u64 > l.max_input_bytes {
        return Err(fail("budget_exceeded", "Output exceeds read budget."));
    }
    if sidecar.schema != "3dp/command-subspans/1"
        || sidecar.sha256 != sidecar.content_hash()?
        || sidecar.execution_sha256 != plan.sha256
        || sidecar.gcode_sha256 != evidence::digest_bytes(bytes)
    {
        return Err(fail(
            "stale_hash",
            "Output, execution or sidecar binding changed.",
        ));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| fail("invalid_command", "G-code is not UTF-8."))?;
    // Keep a CR before LF visible to exact marker-byte checks. Native emission
    // uses LF; str::lines would silently normalize a changed CRLF command.
    let lines: Vec<_> = text.split_terminator('\n').collect();
    if lines.len() > l.max_lines
        || lines.iter().any(|s| s.len() > l.max_line_bytes)
        || sidecar.commands.len() > l.max_events
    {
        return Err(fail(
            "budget_exceeded",
            "Output exceeds command/line budget.",
        ));
    }
    let executable: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, s)| machine::clean(s).map(|s| (i + 1, s)))
        .collect();
    // FS03 blocking temperature rows: no heater M-code before PRINT_START
    // (L-24), every heater target and PRINT_START argument equal to the
    // declared values, shutdown zeros in the end template. This lexical pass
    // runs on the raw executable lines before the per-command integrity loop
    // so a planted thermal difference is named as such.
    let temperature_conformance = temperature_audit(plan, &executable)?;
    if executable.len() != plan.events.len() || sidecar.commands.len() != plan.events.len() {
        return Err(fail("command_count", "Missing or added physical commands."));
    }
    let area = plan.machine.filament_area_mm2();
    let mut sum = 0.;
    let mut desired = 0.;
    let mut position = PointMm([158., 2.5, 1.]);
    let mut unit = false;
    let mut absolute = false;
    let mut relative_e = false;
    let mut reset = false;
    let mut speed = false;
    let mut flow = false;
    let mut acceleration = false;
    let mut pressure = false;
    let bounds = plan.machine.motion_bounds();
    let mut recovered = Vec::new();
    let mut native_seen = false;
    let mut retracted_mm = 0.;
    let mut retract_total_mm = 0.;
    let mut recover_total_mm = 0.;
    let mut retract_count = 0usize;
    let mut recover_count = 0usize;
    let mut fan_transitions = Vec::new();
    let mut observed = plan.events.clone();
    let mut retracted_units = 0i64;
    let mut stationary_seen = false;
    let mut wipe_total_mm = 0.;
    let mut wipe_commands = 0usize;
    let mut ending_extrusion = Vec::new();
    let mut lift_plane = None;
    let mut lift_report = Value::Null;
    for (i, ((line, raw), mapped)) in executable.iter().zip(&sidecar.commands).enumerate() {
        let expected = &plan.events[i];
        let origin = &plan.origins[i];
        observed[i].raw_command = Some(raw.clone());
        observed[i].source_line = Some(*line);
        if mapped.line != *line
            || mapped.event_index != i
            || mapped.event_id != expected.id
            || mapped.event != *expected
            || mapped.origin != *origin
            || mapped.process != super::contact::attribution(&plan.options, origin)
            || mapped.native_purpose.as_ref() != super::purpose::native_purpose(plan, origin)
        {
            return Err(fail(
                "subspan_mismatch",
                format!("Line {line}: source-map event/command span shifted or altered."),
            ));
        }
        if matches!(origin.phase, Phase::Startup | Phase::Ending) {
            if origin.phase == Phase::Ending
                && retracted_mm != 0.
                && plan.options.retraction_mode != RetractionMode::PathBackedWipe
            {
                return Err(fail(
                    "missing_recovery",
                    "Native travel retraction is still outstanding at the end sequence.",
                ));
            }
            if expected.raw_command.as_deref() != Some(raw.as_str()) {
                return Err(fail(
                    "machine_difference",
                    format!("Line {line}: reference machine command/arguments changed."),
                ));
            }
            if origin.phase == Phase::Ending && raw.starts_with("G1 E") {
                ending_extrusion.push(
                    json!({"line":line,"reference_line":origin.reference_line,"command":raw}),
                );
            }
            continue;
        }
        if origin.phase == Phase::Reset {
            if expected.raw_command.as_deref() != Some(raw.as_str()) {
                return Err(fail(
                    "state_reset",
                    format!("Line {line}: required reset or process control changed."),
                ));
            }
            match raw.as_str() {
                "G21" => unit = true,
                "G90" => absolute = true,
                "M83" => relative_e = true,
                "G92 E0" => reset = true,
                "M220 S100" => speed = true,
                "M221 S100" => flow = true,
                s if s.starts_with("M204 S") => acceleration = true,
                s if s.starts_with("SET_PRESSURE_ADVANCE ") => {
                    if pressure {
                        return Err(fail(
                            "double_compensation",
                            "Pressure advance applied more than once.",
                        ));
                    }
                    pressure = true;
                }
                _ => {}
            }
            continue;
        }
        if origin.phase == Phase::Layer {
            if expected.raw_command.as_deref() != Some(raw.as_str()) {
                return Err(fail(
                    "layer_metadata",
                    "Native current-layer command changed.",
                ));
            }
            continue;
        }
        if !(unit && absolute && relative_e && reset && speed && flow && acceleration && pressure) {
            return Err(fail(
                "state_reset",
                "Native motion precedes explicit mm/XYZ/E/flow/feed/acceleration/pressure state establishment.",
            ));
        }
        native_seen = true;
        // Each motion has fresh metadata; no searching backwards across another
        // command, inheriting height, or trusting sidecar span bounds.
        let prior_commands = executable
            .get(i.wrapping_sub(1))
            .map(|(n, _)| *n)
            .unwrap_or(0);
        let comments = &lines[prior_commands..*line - 1];
        let metadata: Vec<_> = comments
            .iter()
            .filter_map(|s| s.strip_prefix("; FSLICER_META "))
            .collect();
        if metadata.len() != 1 {
            return Err(fail(
                "missing_metadata",
                format!("Line {line}: one fresh metadata reset is required."),
            ));
        }
        let mut meta: Value = serde_json::from_str(metadata[0])
            .map_err(|_| fail("invalid_metadata", "Invalid subspan metadata JSON."))?;
        let process = meta.as_object_mut().and_then(|m| m.remove("process"));
        let process: Option<ProcessAttribution> =
            process
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| fail("process_attribution", "Malformed process attribution."))?;
        if process != super::contact::attribution(&plan.options, origin) {
            return Err(fail(
                "process_attribution",
                "Reopened process identity/kind differs from re-derived native intent.",
            ));
        }
        let purpose = meta
            .as_object_mut()
            .and_then(|m| m.remove("native_purpose"));
        let purpose: Option<crate::deposition::NativePurposeAttribution> = purpose
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| fail("purpose_attribution", "Malformed generator purpose."))?;
        if purpose.as_ref() != super::purpose::native_purpose(plan, origin) {
            return Err(fail(
                "purpose_attribution",
                "Reopened purpose differs from source replay.",
            ));
        }
        if origin.phase == Phase::Deposition {
            let features: Vec<_> = comments
                .iter()
                .filter_map(|s| s.strip_prefix("; FEATURE: "))
                .collect();
            let expected_feature = super::purpose::feature(plan, origin, expected);
            if features != expected_feature.into_iter().collect::<Vec<_>>() {
                return Err(fail(
                    "purpose_attribution",
                    "Missing, duplicated or forged fresh process FEATURE.",
                ));
            }
        }
        if meta != prepare::metadata(expected) {
            return Err(fail(
                "subspan_mismatch",
                format!("Line {line}: command metadata differs from native attribution."),
            ));
        }
        if origin.phase == Phase::ObjectBoundary {
            // Preserve the original line, including whitespace/comments removed
            // by machine::clean. The object checker verifies exact declared bytes
            // as well as independently derived identity and source ordering.
            observed[i].raw_command = Some(lines[*line - 1].to_string());
            continue;
        }
        let (command, args) = parse(raw)?;
        if origin.phase == Phase::Lift {
            if origin.reference_line == Some(5407) {
                if command != "G17"
                    || !args.is_empty()
                    || lift_plane.is_some()
                    || !matches!(&expected.kind,EventKind::State {command,..} if command=="G17")
                    || expected.timing != Timing::OrderedState
                    || !expected.spans.is_empty()
                {
                    return Err(fail(
                        "terminal_lift_plane",
                        "Expected one explicit terminal G17 before its arc.",
                    ));
                }
                lift_plane = Some(i);
            } else {
                let plane_index = lift_plane.ok_or_else(|| {
                    fail("terminal_lift_order", "Terminal arc lacks preceding G17.")
                })?;
                if !lift_report.is_null() || retracted_units <= 0 || !stationary_seen {
                    return Err(fail(
                        "terminal_lift_order",
                        "Terminal lift must retain the final unrecovered retraction.",
                    ));
                }
                let (end, mut report) = super::lift_audit::reopen(
                    plan,
                    position,
                    plane_index,
                    i,
                    observed[plane_index].raw_command.as_deref().unwrap(),
                    raw,
                    l,
                )?;
                report["plane_line"] = json!(observed[plane_index].source_line);
                report["arc_line"] = json!(*line);
                report["command"] = json!(raw);
                lift_report = report;
                position = end;
            }
            continue;
        }
        if origin.phase == Phase::Cooling {
            let EventKind::Fan { channel, fraction } = expected.kind else {
                return Err(fail(
                    "fan_mismatch",
                    "Cooling event lacks its declared channel and target.",
                ));
            };
            if command != "M106"
                || args.len() != 2
                || !args.contains_key(&'P')
                || !args.contains_key(&'S')
            {
                return Err(fail(
                    "fan_mismatch",
                    format!("Line {line}: expected explicit M106 P/S."),
                ));
            }
            close(args[&'P'], f64::from(channel), 0., "fan_mismatch", *line)?;
            close(
                args[&'S'] / 255.,
                fraction,
                0.51e-9 / 255.,
                "fan_mismatch",
                *line,
            )?;
            fan_transitions.push(json!({"line":line,"channel":channel,"fraction":args[&'S']/255.,"layer":expected.layer,"stratum":expected.stratum,"reference_line":origin.reference_line}));
            observed[i].kind = EventKind::Fan {
                channel,
                fraction: args[&'S'] / 255.,
            };
            continue;
        }
        if matches!(origin.phase, Phase::Retract | Phase::Recover) {
            let EventKind::Extruder {
                filament_delta_mm: Some(delta),
                ..
            } = expected.kind
            else {
                return Err(fail(
                    "retraction_mismatch",
                    "Stationary control lacks explicit filament length.",
                ));
            };
            if command != "G1"
                || args.len() != 2
                || !args.contains_key(&'E')
                || !args.contains_key(&'F')
            {
                return Err(fail(
                    "retraction_mismatch",
                    format!("Line {line}: expected an E-only G1 with explicit F."),
                ));
            }
            let actual = args[&'E'];
            close(actual, delta, 0.51e-9, "retraction_mismatch", *line)?;
            close(
                args[&'F'] / 60.,
                expected.feed_mm_s.unwrap(),
                9e-9,
                "feed_mismatch",
                *line,
            )?;
            if origin.phase == Phase::Retract {
                if actual >= 0. || stationary_seen {
                    return Err(fail(
                        "retraction_mismatch",
                        "A native retract must be negative and cannot overlap an outstanding retract.",
                    ));
                }
                retracted_units += (-actual * 1e9).round() as i64;
                retracted_mm = retracted_units as f64 / 1e9;
                stationary_seen = true;
                retract_total_mm -= actual;
                retract_count += 1;
            } else {
                if actual <= 0. || retracted_mm == 0. {
                    return Err(fail(
                        "recovery_mismatch",
                        "Recovery has no outstanding matching retract.",
                    ));
                }
                // Both commands round the same declared length. Require exact
                // cancellation; positive excess would be a stationary deposit.
                if (actual * 1e9).round() as i64 != retracted_units {
                    return Err(fail(
                        "recovery_mismatch",
                        format!(
                            "Line {line}: recovery does not cancel emitted retraction at nanometre command precision."
                        ),
                    ));
                }
                retracted_mm = 0.;
                retracted_units = 0;
                stationary_seen = false;
                recover_total_mm += actual;
                recover_count += 1;
            }
            observed[i].kind = EventKind::Extruder {
                filament_delta_mm: Some(actual),
                recovered_mm: Some(actual.max(0.)),
            };
            observed[i].feed_mm_s = Some(args[&'F'] / 60.);
            observed[i].volumes.commanded_mm3 = Some(actual * area);
            continue;
        }
        if command != "G1"
            || args
                .keys()
                .any(|k| !matches!(k, 'X' | 'Y' | 'Z' | 'E' | 'F'))
            || !['X', 'Y', 'Z', 'F'].iter().all(|k| args.contains_key(k))
        {
            return Err(fail(
                "unsupported_motion",
                format!("Line {line}: expected an explicit linear XYZ/F command."),
            ));
        }
        let end = PointMm([args[&'X'], args[&'Y'], args[&'Z']]);
        let feed = args[&'F'] / 60.;
        let span = &expected.spans[0];
        for axis in 0..3 {
            close(
                position.0[axis],
                span.start.0[axis],
                0.00000051,
                "geometry_mismatch",
                *line,
            )?;
            close(
                end.0[axis],
                span.end.0[axis],
                0.00000051,
                "geometry_mismatch",
                *line,
            )?;
            if end.0[axis] < bounds.min.0[axis] || end.0[axis] > bounds.max.0[axis] {
                return Err(fail(
                    "out_of_bounds",
                    format!("Line {line}: travel/deposition exceeds captured bounds."),
                ));
            }
        }
        close(
            feed,
            expected.feed_mm_s.unwrap(),
            0.000000009,
            "feed_mismatch",
            *line,
        )?;
        let length = distance(position, end);
        if feed <= 0.
            || feed > plan.machine.max_feed_mm_s()
            || length > 0.
                && feed * (end.0[2] - position.0[2]).abs() / length
                    > plan.machine.max_z_feed_mm_s() + 1e-8
        {
            return Err(fail(
                "machine_limit",
                format!("Line {line}: feed exceeds captured motion limit."),
            ));
        }
        observed[i].spans[0].start = position;
        observed[i].spans[0].end = end;
        observed[i].feed_mm_s = Some(feed);
        if origin.phase == Phase::Deposition {
            if retracted_mm != 0. {
                return Err(fail(
                    "missing_recovery",
                    "Model/support deposition begins with unrecovered travel retraction.",
                ));
            }
            for (name, value) in [
                ("WIDTH", expected.profile.width.as_ref().unwrap().value_mm),
                (
                    "HEIGHT",
                    expected.profile.extrusion_height.as_ref().unwrap().value_mm,
                ),
                (
                    "LAYER_HEIGHT",
                    expected.profile.stratum_height.as_ref().unwrap().value_mm,
                ),
            ] {
                let key = format!("; {name}:");
                let found: Vec<_> = comments
                    .iter()
                    .filter_map(|s| s.strip_prefix(&key))
                    .collect();
                if found.len() != 1 {
                    return Err(fail(
                        "missing_profile",
                        format!("Line {line}: missing or duplicated fresh {name}."),
                    ));
                }
                let actual = found[0]
                    .parse::<f64>()
                    .map_err(|_| fail("invalid_profile", "Malformed dimension annotation."))?;
                close(actual, value, 1e-12, "profile_mismatch", *line)?;
            }
            let e = args
                .get(&'E')
                .copied()
                .ok_or_else(|| fail("missing_extrusion", "Depositing command has no E."))?;
            if e <= 0. {
                return Err(fail(
                    "extrusion_mismatch",
                    "Native deposition requires positive relative extrusion.",
                ));
            }
            let commanded = e * area;
            let target = expected.volumes.desired_mm3.unwrap();
            // Independent bead integral from native cross-section, not inverse
            // emitter E conversion. Geometry rounding contributes explicitly.
            let ScheduleSource::Native { intent } = &plan.schedule.source else {
                unreachable!()
            };
            let path = &intent.paths[origin.native_path.as_ref().unwrap()];
            let bead_area = match path.bead.cross_section {
                CrossSection::RoundedRectangle => {
                    path.bead.height_mm * (path.bead.width_mm - path.bead.height_mm)
                        + std::f64::consts::PI * path.bead.height_mm * path.bead.height_mm / 4.
                }
                CrossSection::DeclaredArea { area_mm2 } => area_mm2,
            };
            let material_ratio = plan
                .material_process
                .as_ref()
                .map_or(1., |p| p.filament_flow_ratio);
            close(
                commanded,
                target * material_ratio,
                area * 1.01e-9,
                "extrusion_mismatch",
                *line,
            )?;
            close(
                commanded,
                length * bead_area * material_ratio,
                area * 1.01e-9 + bead_area * material_ratio * 0.0000018,
                "bead_volume_mismatch",
                *line,
            )?;
            let mut e = expected.clone();
            e.spans[0].start = position;
            e.spans[0].end = end;
            e.volumes.commanded_mm3 = Some(commanded);
            e.volumes.deposited_command_mm3 = Some(commanded);
            e.spans[0].volumes = e.volumes.clone();
            recovered.push(e);
            observed[i].volumes.commanded_mm3 = Some(commanded);
            observed[i].volumes.deposited_command_mm3 = Some(commanded);
            sum += commanded;
            desired += target;
        } else if origin.phase == Phase::Wipe {
            let delta = args
                .get(&'E')
                .copied()
                .ok_or_else(|| fail("wipe_extrusion", "Wipe lacks signed extrusion."))?;
            if delta >= 0. || stationary_seen {
                return Err(fail(
                    "wipe_extrusion",
                    "Wipe must retract before stationary remainder and recovery.",
                ));
            }
            close(
                delta * area,
                expected.volumes.commanded_mm3.unwrap(),
                area * 1.01e-9,
                "wipe_extrusion",
                *line,
            )?;
            retracted_units += (-delta * 1e9).round() as i64;
            retracted_mm = retracted_units as f64 / 1e9;
            wipe_total_mm -= delta;
            wipe_commands += 1;
            observed[i].volumes.commanded_mm3 = Some(delta * area);
        } else if args.contains_key(&'E') {
            return Err(fail(
                "travel_extrusion",
                "Travel acquired unplanned extrusion.",
            ));
        }
        observed[i].spans[0].volumes = observed[i].volumes.clone();
        position = end;
    }
    if !native_seen {
        return Err(fail("empty_plan", "No native motion was audited."));
    }
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    // FS02 derives selectors from the verified FS01 origin. Re-clipping the
    // actual rounded geometry rejects swapped same-object feature membership.
    let coverage = validate_feature_mapping(&recovered, &intent.objects, &intent.features, l)?;
    let mut unresolved = plan.unresolved.clone();
    unresolved.extend(coverage.unresolved.clone());
    let emitted_contact = super::contact::reopen_foundation(plan, &observed, l)?;
    let emitted_bridge = super::bridge::reopen_foundation(plan, &observed, l)?;
    let operating = super::conformance::operating(plan, &observed)?;
    if plan.terminal_lift.is_some() != !lift_report.is_null() {
        return Err(fail(
            "terminal_lift_order",
            "Missing or unexpected terminal spiral command pair.",
        ));
    }
    if !lift_report.is_null() {
        unresolved.push(format!("operating_policy/terminal_lift_execution: requested {} mm/s gives ideal Z component {} mm/s versus captured {} mm/s; arc/P semantics, executed feed, timing and FS07 clearance remain unqualified.",
            lift_report["requested_feed_mm_s"],lift_report["ideal_z_component_mm_s"],lift_report["captured_max_z_feed_mm_s"]));
    }
    for divergence in operating["wipe_feed_divergences"]
        .as_array()
        .into_iter()
        .flatten()
    {
        unresolved.push(format!("operating_policy/wipe_feed_cap: {divergence}; bounded native wipe feed differs from the uncapped donor rule and has no operating qualification."));
    }
    let terminal_outstanding = operating["terminal_retraction"]["outstanding_filament_mm"]
        .as_f64()
        .unwrap_or(0.);
    if retracted_units != (terminal_outstanding * 1e9).round() as i64 {
        return Err(fail(
            "missing_recovery",
            "Outstanding extrusion differs from the independently checked terminal retraction; travel pairs must cancel.",
        ));
    }
    let object_markers = super::objects::audit(plan, &observed)?;
    let startup = super::startup::audit(plan, &observed, l)?;
    let (mut comparison, mut differences) =
        super::comparison::compare(plan, &observed, l, &operating, &startup, &object_markers)?;
    comparison["terminal_lift_conformance"] = lift_report.clone();
    let gcode_sha256 = evidence::digest_bytes(bytes);
    let bounded_scope = super::comparison::qualify_bounded_policy_rows(
        &mut comparison,
        &mut differences,
        &plan.machine,
        &gcode_sha256,
    );
    comparison["bounded_machine_scope"] = bounded_scope;
    unresolved.extend(differences);
    let material_accounting = material_accounting(plan, &recovered, &gcode_sha256, sum, l)?;
    Ok(AuditReport {
        schema: "3dp/native-output-audit/2".into(),
        implementation_sha256: implementation_sha256(),
        execution_sha256: plan.sha256.clone(),
        gcode_sha256,
        sidecar_sha256: sidecar.sha256.clone(),
        nominal_geometry_verified: true,
        complete: unresolved.is_empty(),
        unresolved,
        advisory: plan.advisory.clone(),
        deposited_command_mm3: sum,
        desired_mm3: desired,
        simulated_delivered_mm3: None,
        checked_commands: executable.len(),
        native_process: json!({"emitted_bridge_foundation":emitted_bridge,"bridge_process":plan.options.bridge_process,"emitted_contact_foundation":emitted_contact,"material_process":plan.material_process,"material_accounting":material_accounting,"contact_process":plan.options.contact_process,"fan_transitions":fan_transitions,"terminal_lift":lift_report,
            "retraction_count":retract_count,"recovery_count":recover_count,
            "retracted_filament_mm":retract_total_mm,"recovered_filament_mm":recover_total_mm,
            "wipe_command_count":wipe_commands,"wipe_retracted_filament_mm":wipe_total_mm,"operating_conformance":operating,
            "startup_conformance":startup,"temperature_conformance":temperature_conformance,"object_marker_conformance":object_markers,"runtime_assumptions":plan.runtime_assumptions,
            "fs03_row_severity":fs03_row_severity(),
            "terminal_outstanding_filament_mm":retracted_mm,"end_template_extrusion_commands":ending_extrusion,
            "extrusion_accounting_scope":"Native controls include the separately checked terminal retraction. End-template commands are retained separately; no end-macro delivered-volume or pressure claim.",
            "wipe_desired_mm3":0.,"wipe_deposited_command_mm3":0.,"wipe_commanded_mm3":-wipe_total_mm*area,
            "retraction_commanded_mm3":-retract_total_mm*area,"recovery_commanded_mm3":recover_total_mm*area,
            "retract_recover_desired_mm3":0.,"retract_recover_deposited_command_mm3":0.,
            "simulated_delivered_mm3":null,"timing":"ordered commands; motion, spin-up and thermal response durations remain unknown"}),
        coverage: serde_json::to_value(coverage)
            .map_err(|e| fail("invalid_document", e.to_string()))?,
        machine_comparison: comparison,
    })
}

/// The FS03 temperature rows on the raw executable lines. Blocking codes:
/// `temperature_before_print_start` (a heater M-code ahead of PRINT_START,
/// L-24), `print_start_argument_mismatch` (BED/HOTEND/CHAMBER/EXTRUDER not the
/// declared values, or no/duplicate PRINT_START) and `temperature_mismatch`
/// (a heater target after PRINT_START that is not the declared value, or a
/// nonzero target in the end template). Nothing here reads a profile source.
fn temperature_audit(
    plan: &ExecutionPlan,
    executable: &[(usize, String)],
) -> Result<Value, LoweringFailure> {
    let a = &plan.startup_arguments;
    let mut print_start: Option<Value> = None;
    let mut ending = false;
    let mut rows = Vec::new();
    for (line, raw) in executable {
        if raw.starts_with("SET_PRINT_MAIN_STATUS MAIN_STATUS=print_end") {
            ending = true;
        }
        if raw == "PRINT_START" || raw.starts_with("PRINT_START ") {
            if print_start.is_some() {
                return Err(fail(
                    "print_start_argument_mismatch",
                    format!("Line {line}: a second PRINT_START call."),
                ));
            }
            let args = super::startup::parse_print_start(raw)?;
            for (key, expected) in [
                ("BED", a.bed_c),
                ("HOTEND", a.hotend_c),
                ("CHAMBER", a.chamber_c),
                ("EXTRUDER", f64::from(a.extruder)),
            ] {
                let Some(value) = args.get(key) else {
                    return Err(fail(
                        "print_start_argument_mismatch",
                        format!(
                            "Line {line}: PRINT_START lacks {key}=; the declared value {expected} is not carried."
                        ),
                    ));
                };
                if *value != expected {
                    return Err(fail(
                        "print_start_argument_mismatch",
                        format!(
                            "Line {line}: PRINT_START {key}={value} differs from the declared {expected} ({:?}).",
                            a.source
                        ),
                    ));
                }
            }
            if let Some(key) = args
                .keys()
                .find(|k| !matches!(k.as_str(), "BED" | "HOTEND" | "CHAMBER" | "EXTRUDER"))
            {
                return Err(fail(
                    "print_start_argument_mismatch",
                    format!("Line {line}: undeclared PRINT_START argument {key}."),
                ));
            }
            print_start = Some(json!({"line":line,"raw":raw,"arguments":args}));
            continue;
        }
        if let Some(t) = super::startup::thermal_command(raw)? {
            if print_start.is_none() {
                return Err(fail(
                    "temperature_before_print_start",
                    format!(
                        "Line {line}: {raw} precedes PRINT_START; the start macro owns temperatures (L-24)."
                    ),
                ));
            }
            let region = if ending {
                "ending_shutdown"
            } else {
                "after_print_start"
            };
            let expected = if ending { 0. } else { a.declared(t.heater) };
            if t.target_c != expected {
                return Err(fail(
                    "temperature_mismatch",
                    format!(
                        "Line {line}: {raw} targets {} C for the {} heater; the declared value is {} C ({region}).",
                        t.target_c, t.heater, expected
                    ),
                ));
            }
            rows.push(
                json!({"line":line,"command":raw,"heater":t.heater,"wait":t.wait,
                "target_c":t.target_c,"expected_c":expected,"region":region}),
            );
        }
    }
    let print_start = print_start.ok_or_else(|| {
        fail(
            "print_start_argument_mismatch",
            "Native output has no PRINT_START call.",
        )
    })?;
    Ok(json!({
        "state":"declared_conformant",
        "print_start":print_start,
        "temperature_commands":rows,
        "declared":{"source":a.source,"plate_kind":a.plate_kind,"material_id":a.material_id,
            "material_profile_sha256":a.material_profile_sha256,"profile_pointers":a.profile_pointers,
            "bed_c":a.bed_c,"hotend_c":a.hotend_c,"chamber_c":a.chamber_c,"extruder":a.extruder,
            "other_layers_bed_c":a.other_layers_bed_c,"other_layers_hotend_c":a.other_layers_hotend_c},
        "captured_reference":a.captured_reference,
        "reference_differences":a.reference_differences,
        "layer_schedule_differences":a.layer_schedule_differences,
        "rules":["no heater M-code precedes PRINT_START (L-24)",
            "PRINT_START BED/HOTEND/CHAMBER/EXTRUDER equal the declared values",
            "every heater target after PRINT_START equals the declared value; end-template targets are 0"],
        "scope":"Explicit file commands only. Macro-internal heater actions are advisory captured effects; declared values are slicer setpoints, not calibration or plate identity evidence."
    }))
}

/// Standalone FS03 temperature audit of exact bytes against a plan's declared
/// startup arguments. This reparses the file; it does not validate the plan,
/// so tests can check the rule on a tampered declaration or tampered bytes.
pub fn audit_temperatures(plan: &ExecutionPlan, bytes: &[u8]) -> Result<Value, LoweringFailure> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| fail("invalid_command", "G-code is not UTF-8."))?;
    let executable: Vec<_> = text
        .split_terminator('\n')
        .enumerate()
        .filter_map(|(i, s)| machine::clean(s).map(|s| (i + 1, s)))
        .collect();
    temperature_audit(plan, &executable)
}

#[cfg(test)]
mod material_accounting_span_tests {
    use super::*;

    #[test]
    fn multi_span_deposition_refuses_instead_of_ignoring_extra_coverage() {
        let span = MotionSpan {
            start: PointMm([0., 0., 0.2]),
            end: PointMm([1., 0., 0.2]),
            volumes: Volumes {
                deposited_command_mm3: Some(0.1),
                ..Volumes::default()
            },
            memberships: vec![],
        };
        let mut event = Event {
            id: "deposition-1".into(),
            source_line: Some(1),
            raw_command: Some("G1 X1 E0.1".into()),
            kind: EventKind::Motion,
            timing: Timing::Motion { duration_s: None },
            tool: Some(0),
            object_id: Some("object-1".into()),
            donor_object: None,
            donor_role: None,
            extrusion_role: ExtrusionRole::Model,
            layer: 0,
            stratum: None,
            material_id: Some("material-1".into()),
            profile: LocalProfile::default(),
            feed_mm_s: Some(20.),
            volumes: span.volumes.clone(),
            spans: vec![span.clone()],
            geometry_status: GeometryStatus::Known,
            execution_uncertain: false,
            diagnostics: vec![],
        };
        assert_eq!(single_deposition_span(&event).unwrap(), &span);
        event.spans.push(span);
        let error = single_deposition_span(&event).unwrap_err();
        assert_eq!(error.code, "material_accounting");
        assert_eq!(
            error.message,
            "Deposited command must have exactly one source span."
        );
    }
}

#[cfg(test)]
mod reuse_guard_tests {
    use super::*;
    use crate::manufacturing::validation_reads as reads;

    #[test]
    fn tail_guard_preserves_ordinary_errors_and_the_existing_aggregate_allowance() {
        let expected = fail("subspan_mismatch", "Located original audit failure");
        let calls = std::cell::Cell::new(0);
        let (result, used) = reads::with_limit(10, || {
            reads::reserve(3).unwrap();
            let result = without_tail_source_reads(|| {
                calls.set(calls.get() + 1);
                Err::<(), _>(expected.clone())
            });
            // Guard returns its arena without refunding the first three bytes.
            reads::reserve(7).unwrap();
            result
        })
        .unwrap();
        assert_eq!(result.unwrap_err(), expected);
        assert_eq!(calls.get(), 1);
        assert_eq!(used, 10);
        assert!(!reads::is_active());
        assert_eq!(without_tail_source_reads(|| Ok(42)).unwrap(), 42);
        assert!(!reads::is_active());
    }

    #[test]
    fn a_future_tail_document_read_is_sticky_and_never_retried_cold() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/manufacturing/example/request.json");
        let calls = std::cell::Cell::new(0);
        let attempt = || {
            without_tail_source_reads(|| {
                calls.set(calls.get() + 1);
                // Even swallowing the real read failure cannot mint authority.
                let _ = reads::read(&path, 1024 * 1024);
                Ok(())
            })
        };
        assert_eq!(attempt().unwrap_err().code, "resource_budget");
        assert_eq!(calls.get(), 1);
        assert!(!reads::is_active());
        assert!(
            reads::with_limit(1024 * 1024, || {
                assert_eq!(attempt().unwrap_err().code, "resource_budget");
                assert!(
                    reads::reserve(1).is_err(),
                    "Parent poison must survive guard return"
                );
            })
            .is_err()
        );
        assert_eq!(calls.get(), 2);
        assert!(!reads::is_active());
    }
}
