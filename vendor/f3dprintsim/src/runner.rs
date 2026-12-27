//! Standalone offline entry point over the extracted production engine.
use crate::{
    sim_engine::{
        engine::Engine,
        input,
        process::{self, MotionMachine, Parser, TimedStepper},
    },
    simulation::{SUPPORT_CODES, SimFailure, SimView, analysis, mesh},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn fail(code: &'static str, message: impl Into<String>, exit: i32) -> SimFailure {
    SimFailure::new(code, message, exit)
}
fn number(value: &Value, path: &[&str], default: f64) -> f64 {
    path.iter()
        .fold(value, |v, k| &v[*k])
        .as_f64()
        .unwrap_or(default)
}
include!("runner_shared.rs");

pub struct Options {
    pub ambient_c: f64,
    pub element_mm: f64,
    pub raster_mm: f64,
    pub max_elements: usize,
    pub thermal: String,
    pub allow_partial_parse: bool,
    pub playback: bool,
    pub pa_smooth_time_s: Option<f64>,
    pub extruder_max_step_s: f64,
    pub timelapse: String,
    /// Hypothetical fixed thermal boundary, not a printer heater command.
    pub bed_c: Option<f64>,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            ambient_c: 35.0,
            element_mm: 0.5,
            raster_mm: 0.1,
            max_elements: 3_000_000,
            thermal: "field".into(),
            allow_partial_parse: false,
            playback: false,
            pa_smooth_time_s: None,
            extruder_max_step_s: 0.0025,
            timelapse: "unresolved".into(),
            bed_c: None,
        }
    }
}

pub struct Prediction {
    pub view: SimView,
    pub report: Value,
    pub playback: Option<crate::playback::Recording>,
}

/// Native deposited thermal state at a completed source-line boundary. Future
/// commands remain available to pressure-advance lookahead, but no future heat
/// or the usual post-print cooling tail is applied.
pub struct FieldSnapshot {
    pub field: crate::physics::thermal::Field,
    pub view: SimView,
    pub report: Value,
}

enum RunResult {
    Prediction(Prediction),
    Snapshot(FieldSnapshot),
}

pub fn simulate(source: &Path, options: &Options) -> Result<Prediction, SimFailure> {
    match run(source, options, None)? {
        RunResult::Prediction(p) => Ok(p),
        RunResult::Snapshot(_) => unreachable!(),
    }
}

pub fn snapshot(
    source: &Path,
    options: &Options,
    through_line: usize,
) -> Result<FieldSnapshot, SimFailure> {
    if through_line == 0 || options.thermal != "field" || options.playback {
        return Err(fail(
            "invalid_snapshot",
            "Snapshot requires a positive source line, field thermal mode and playback disabled.",
            2,
        ));
    }
    match run(source, options, Some(through_line))? {
        RunResult::Snapshot(s) => Ok(s),
        RunResult::Prediction(_) => unreachable!(),
    }
}

fn run(
    source: &Path,
    options: &Options,
    through_line: Option<usize>,
) -> Result<RunResult, SimFailure> {
    if !options.ambient_c.is_finite()
        || !(-20.0..=120.0).contains(&options.ambient_c)
        || !options.element_mm.is_finite()
        || options.element_mm <= 0.0
        || !options.raster_mm.is_finite()
        || options.raster_mm <= 0.0
        || options.max_elements == 0
        || options
            .pa_smooth_time_s
            .is_some_and(|v| !v.is_finite() || !(0.0..=0.2).contains(&v))
        || !options.extruder_max_step_s.is_finite()
        || !(0.00001..=0.0025).contains(&options.extruder_max_step_s)
        || !["unresolved", "disabled"].contains(&options.timelapse.as_str())
        || options
            .bed_c
            .is_some_and(|v| !v.is_finite() || v < options.ambient_c || v > 300.)
    {
        return Err(fail(
            "invalid_options",
            "Use positive resolutions/budget, ambient -20..120 C, PA window 0..0.2 s, extruder step 0.00001..0.0025 s, timelapse unresolved|disabled and optional hypothetical bed between ambient and 300 C.",
            2,
        ));
    }
    let meta = fs::metadata(source).map_err(|e| fail("missing_file", e.to_string(), 2))?;
    if meta.len() > 256 * 1024 * 1024 {
        return Err(fail(
            "input_too_large",
            "G-code exceeds the 256 MiB input budget.",
            2,
        ));
    }
    let text = fs::read_to_string(source).map_err(|e| fail("invalid_input", e.to_string(), 2))?;
    let (settings, estimate) = input::gcode_settings(&text);
    let profile: toml::Value = toml::from_str(include_str!("../profiles/sim/q2-pla-generic.toml"))
        .map_err(|e| fail("invalid_model", e.to_string(), 4))?;
    let model =
        serde_json::to_value(profile).map_err(|e| fail("invalid_model", e.to_string(), 4))?;
    if let Some(material) = settings.get("filament_type") {
        if material
            .split(';')
            .any(|s| !s.trim().trim_matches('"').eq_ignore_ascii_case("PLA"))
        {
            return Err(fail(
                "material_model_mismatch",
                "The bundled model is PLA. Other materials require a qualified model.",
                2,
            ));
        }
    }
    let thresholds: toml::Value = toml::from_str(include_str!("../profiles/thresholds.toml"))
        .map_err(|e| fail("invalid_thresholds", e.to_string(), 4))?;
    let limits = serde_json::to_value(&thresholds["simulate"]).unwrap();
    let mut parser = Parser::new(0.25, 0.01, 5_000_000).map_err(|e| fail("invalid_input", e, 2))?;
    if options.timelapse == "disabled" {
        parser.no_op_macros.insert("TIMELAPSE_TAKE_FRAME".into());
    }
    let mut stepper = TimedStepper::new(&machine(&model));
    // Settle the complete motion plan before applying the firmware's symmetric
    // extruder lookahead. Future *commands* are available; future heat is not.
    let mut moves = Vec::new();
    for (line, raw) in text.lines().enumerate() {
        for movement in parser
            .consume(line + 1, raw)
            .map_err(|e| fail("invalid_gcode", e, 2))?
        {
            moves.extend(stepper.push(movement));
            if moves.len() > 2_000_000 {
                return Err(fail(
                    "motion_budget",
                    "Offline motor plan exceeds 2 million moves.",
                    2,
                ));
            }
        }
    }
    moves.extend(stepper.finish());
    if parser.issue_count > 0 && !options.allow_partial_parse {
        return Err(fail(
            "incomplete_parse",
            format!(
                "{} parser issues; inspect the G-code or explicitly use --allow-partial-parse.",
                parser.issue_count
            ),
            1,
        ));
    }
    // Startup hints must precede motion. Scanning the whole file here would
    // initialize early material from a future M140 target. Ordered later
    // commands reach the engine through advance_commanded instead.
    let first_motion_line = moves
        .iter()
        .find(|m| {
            matches!(
                m.move_data.kind,
                process::Kind::Extrude | process::Kind::Travel | process::Kind::Extruder
            )
        })
        .map_or(0, |m| m.move_data.line.saturating_sub(1));
    let startup = text
        .lines()
        .take(first_motion_line)
        .collect::<Vec<_>>()
        .join("\n");
    let facts = input::print_start_facts(&startup);
    let mut engine = Engine::new(
        model.clone(),
        limits.clone(),
        options.ambient_c,
        options.bed_c.or(facts["bed_c"]
            .as_f64()
            .map(|t| commanded_bed_boundary(t, options.ambient_c))),
        &settings,
        None,
        options.element_mm,
        options.raster_mm,
        options.max_elements,
        true,
        &options.thermal,
    )?;
    let smooth_s = options
        .pa_smooth_time_s
        .unwrap_or_else(|| number(&model, &["extrusion", "pressure_advance_smooth_time_s"], 0.));
    let motor_guard = if smooth_s > 0. {
        pad_motor_schedule(
            &mut moves,
            smooth_s,
            number(&model, &["extrusion", "pressure_advance_default_s"], 0.034),
        )
    } else {
        [0., 0.]
    };
    if let Some(bed) = options.bed_c {
        for timed in &mut moves {
            timed.move_data.bed_c = Some(bed);
        }
    }
    // An explicit zero is the historical unsmoothed diagnostic, not Klipper's
    // PA-off mode (which is controlled by ADVANCE=0 in G-code).
    if smooth_s > 0. {
        engine.plan_extrusion(&moves, smooth_s, options.extruder_max_step_s);
    }
    if through_line.is_some_and(|line| !moves.iter().any(|m| m.move_data.line == line)) {
        return Err(fail(
            "invalid_snapshot",
            "Snapshot source line must identify a parsed timed move.",
            2,
        ));
    }
    let mut end = 0.0;
    let mut consumed = 0;
    let mut playback = options.playback.then(crate::playback::Recording::default);
    for timed in &moves {
        if through_line.is_some_and(|line| timed.move_data.line > line) {
            break;
        }
        end = timed.started_s + timed.duration_s;
        if let Some(p) = &mut playback {
            p.before_move(&mut engine, &timed)?;
        }
        let first = engine.view.len();
        advance_commanded(&mut engine, &timed)?;
        consumed += 1;
        if let Some(p) = &mut playback {
            p.motion(&timed, &engine, first);
            if p.due(end) {
                p.capture(&mut engine, end)?;
            }
        }
    }
    if parser.issue_count > 0 && !options.allow_partial_parse {
        return Err(fail(
            "incomplete_parse",
            format!(
                "{} parser issues; inspect the G-code or explicitly use --allow-partial-parse.",
                parser.issue_count
            ),
            1,
        ));
    }
    if engine.view.is_empty() {
        return Err(fail(
            "empty_simulation",
            "No deposited material was simulated.",
            1,
        ));
    }
    if let Some(line) = through_line {
        let mut field = engine
            .field
            .as_ref()
            .ok_or_else(|| fail("missing_field", "No native thermal field was produced.", 4))?
            .clone();
        field
            .finish(end, 0.)
            .map_err(|e| fail("thermal_snapshot", e, 4))?;
        let mut gaps = stepper
            .timing_gaps()
            .iter()
            .filter(|g| g.line <= line)
            .cloned()
            .collect::<Vec<_>>();
        for gap in &mut gaps {
            gap.known_time_before_s += motor_guard[0];
        }
        let digest = |bytes: &[u8]| {
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let report = json!({
            "schema":"f3dprintsim/native-field-snapshot/1",
            "source":{"path":source.canonicalize().map_err(|e| fail("missing_file",e.to_string(),2))?,"sha256":digest(text.as_bytes()),"through_line":line},
            "timing":{"known_time_s":end,"complete":gaps.is_empty(),"gaps":gaps,"clock_basis":"known motion time; unresolved macro durations are preserved"},
            "motion":{"consumed_moves":consumed,"planned_moves":moves.len(),"future_commands_used_for_pa":true,"future_heat_applied":false,"post_print_cooling_s":0.,"last_position_mm":moves[consumed-1].move_data.end},
            "numerics":{"element_mm":options.element_mm,"raster_mm":options.raster_mm,"thermal_cell_mm":field.config.cell_mm,"pressure_advance_smooth_time_s":smooth_s,"extruder_max_step_s":options.extruder_max_step_s,"motor_guard_s":motor_guard,"timelapse":options.timelapse},
            "boundary":{"ambient_c":engine.ambient_c,"bed_c":engine.bed_c,"fan":moves[consumed-1].move_data.fan[0],"first_bottom_mm":field.config.first_bottom_mm},
            "parser":{"issue_count":parser.issue_count,"issues":parser.issues,"ignored_macros":parser.ignored_macros},
            "deposited_elements":engine.view.len(),"field_columns":field.cols.len(),
            "model":{"profile":model,"profile_sha256":digest(include_bytes!("../profiles/sim/q2-pla-generic.toml")),"calibrated":false},
            "provenance":{"runner_sha256":digest(include_bytes!("runner.rs")),"field_sha256":digest(include_bytes!("physics/thermal.rs")),"field_solver_sha256":digest(include_bytes!("physics/thermal/solve.rs"))}
        });
        return Ok(RunResult::Snapshot(FieldSnapshot {
            field,
            view: engine.view,
            report,
        }));
    }
    if let Some(p) = &mut playback {
        p.finish(&mut engine, end)?;
    }
    engine.finish(end)?;
    engine
        .view
        .validate_lengths()
        .map_err(|e| fail("invalid_simulation", e, 4))?;
    let trajectories = engine
        .trajectories
        .iter()
        .map(|v| [v.theta_inf, v.b, v.mu, v.c, v.lambda])
        .collect::<Vec<_>>();
    let result = analysis::analyse(analysis::AnalysisInput {
        view: &mut engine.view,
        limits: &limits,
        thermal_mode: &options.thermal,
        first_bottom: engine.first_bottom_mm.unwrap_or(0.0),
        max_flow: engine.max_flow,
        density_kg_m3: engine.density_kg_m3,
        compliance_scale: engine.compliance_scale,
        trajectories: &trajectories,
    })?;
    let timing_complete = stepper.timing_gaps().is_empty();
    let mut warnings = vec![
        json!({"code":"uncalibrated_model","message":"Generic PLA coefficients; numerical predictions are not physical print acceptance."}),
        json!({"code":"bed_inertia_unresolved","message":"Commanded bed targets are floored at ambient. Heater-off uses an ambient-temperature fast-cooling bound; passive plate cooldown is not resolved."}),
        json!({"code":"ambient_assumed","message":format!("Chamber air is an input assumption: {} C.",options.ambient_c)}),
    ];
    warnings.push(json!({"code":"timelapse_session_assumption","message":if options.timelapse == "disabled" {
        "Timelapse explicitly disabled for this simulation: frame commands do not pause or invalidate position."
    } else { "Timelapse state is unknown. No historical job-duration fit is applied as a camera delay." }}));
    if options.bed_c.is_some() {
        warnings.push(json!({"code":"hypothetical_bed_boundary","message":"Fixed bed boundary override, including after print end; not a Q2 hardware command. Bulk remelt flow/collapse is not modelled, so hot geometry is not a shape prediction."}));
    }
    if !timing_complete {
        warnings.push(json!({"code":"unresolved_timing","message":"Unknown waits/macros make elapsed time a lower bound and later thermal predictions conditional."}));
    }
    if parser.issue_count > 0 {
        warnings.push(json!({"code":"partial_parse","count":parser.issue_count}));
    }
    let mut report = analysis::report_sections(
        &engine.view,
        &result,
        analysis::ReportInput {
            limits: &limits,
            thermal_mode: &options.thermal,
            field_active: engine.field.is_some(),
            first_bottom: engine.first_bottom_mm.unwrap_or(0.0),
            clock_end_s: end,
            slicer_estimate_s: estimate,
            warnings: &warnings,
            removal: None,
        },
    );
    report["schema"] = json!("f3dprintsim/prediction/1");
    report["source"] = json!({"path":source.canonicalize().map_err(|e|fail("missing_file",e.to_string(),2))?,
        "sha256":Sha256::digest(text.as_bytes()).iter().map(|b|format!("{b:02x}")).collect::<String>()});
    report["model"] = json!({"name":"q2-pla-generic","calibrated":false,
        "profile_sha256":Sha256::digest(include_bytes!("../profiles/sim/q2-pla-generic.toml")).iter().map(|b|format!("{b:02x}")).collect::<String>()});
    report["numerics"] = json!({"thermal_mode":options.thermal,"element_mm":options.element_mm,
        "raster_mm":options.raster_mm,"ambient_c":options.ambient_c,
        "support_partition":"footprint_grid_transitions",
        "bed_boundary":"heater_target_floored_at_ambient_no_inertia",
        "bed_override_c":options.bed_c,
        "pressure_advance_smooth_time_s":smooth_s,
        "motor_guard_s":motor_guard,
        "extruder_max_step_s":if smooth_s > 0. {Some(options.extruder_max_step_s)} else {None},
        "timelapse":options.timelapse,
        "thermal_cell_mm":engine.field.as_ref().map(|field|field.config.cell_mm),
        "post_print_cooling_s":if engine.field.is_some(){Some(240.)}else{None}});
    // Retain exact element identities from the analysis; the viewer must not
    // reconstruct bridge topology from rounded report coordinates.
    report["inspection_targets"] = crate::inspection::targets(&engine.view, &result.spans);
    if let Ok(executable) = std::env::current_exe().and_then(fs::read) {
        report["runtime_executable_sha256"] = json!(
            Sha256::digest(executable)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }
    let mut gaps = stepper.timing_gaps().to_vec();
    for gap in &mut gaps {
        gap.known_time_before_s += motor_guard[0];
    }
    report["timing"] = json!({"known_time_s":end,"complete":timing_complete,"gaps":gaps});
    report["parser"] = json!({"issue_count":parser.issue_count,"issues":parser.issues,"ignored_macros":parser.ignored_macros});
    report["warnings"] = json!(warnings);
    report["physics_scope"] =
        serde_json::from_str(include_str!("sim_engine/physics_scope.json")).unwrap();
    report["phenomena"] = serde_json::from_str(include_str!("physics/capabilities.json")).unwrap();
    Ok(RunResult::Prediction(Prediction {
        view: engine.view,
        report,
        playback,
    }))
}

/// Explicit motor scheduling guards only when the known plan lacks room for
/// the symmetric filter's start/end tails. Existing idle/travel time is reused.
fn pad_motor_schedule(
    moves: &mut Vec<process::TimedMove>,
    smooth_s: f64,
    default_pa: f64,
) -> [f64; 2] {
    let active = |m: &&process::TimedMove| {
        m.move_data.tool.is_some() && m.move_data.e_cmd_mm != 0. && m.duration_s > 0.
    };
    let (Some(first), Some(last)) = (
        moves.iter().find(active).cloned(),
        moves.iter().rfind(active).cloned(),
    ) else {
        return [0., 0.];
    };
    let half_window = |m: &process::TimedMove| {
        if m.move_data.pressure_advance.unwrap_or(default_pa) == 0. {
            0.
        } else {
            m.move_data.pressure_advance_smooth_time.unwrap_or(smooth_s) * 0.5
        }
    };
    let end = moves.last().map_or(0., |m| m.started_s + m.duration_s);
    let leading = (half_window(&first) - first.started_s).max(0.);
    let trailing = (half_window(&last) - (end - last.started_s - last.duration_s)).max(0.);
    let guard = |source: &process::TimedMove, at: f64, duration: f64, role: &str, position| {
        let mut g = source.clone();
        g.started_s = at;
        g.duration_s = duration;
        g.profile = None;
        g.direction = [0.; 3];
        let m = &mut g.move_data;
        m.kind = process::Kind::Dwell;
        m.seconds = duration;
        m.start = position;
        m.end = position;
        m.length_mm = 0.;
        m.e_cmd_mm = 0.;
        m.extrusion_mm = 0.;
        m.macro_name = None;
        m.role = role.into();
        g
    };
    if leading > 0. {
        for m in moves.iter_mut() {
            m.started_s += leading;
        }
        moves.insert(
            0,
            guard(
                &first,
                0.,
                leading,
                "PA motor lead-in",
                first.move_data.start,
            ),
        );
    }
    if trailing > 0. {
        let tail = moves.last().unwrap();
        let position = tail.move_data.end;
        let mut g = guard(
            &last,
            end + leading,
            trailing,
            "PA motor settling",
            position,
        );
        g.move_data.bed_c = tail.move_data.bed_c;
        g.move_data.nozzle_c = tail.move_data.nozzle_c;
        g.move_data.fan = tail.move_data.fan;
        moves.push(g);
    }
    [leading, trailing]
}

impl Prediction {
    pub fn write(&mut self, directory: &Path) -> Result<(), SimFailure> {
        if mesh::count_rendered_elements(&self.view, mesh::Supports::Keep) > 300_000 {
            return Err(fail(
                "mesh_budget",
                "The standalone surface export is limited to 300,000 visible elements. Use a coarser --element-mm or the conductor's region export.",
                1,
            ));
        }
        fs::create_dir(directory)
            .map_err(|e| fail("output_exists_or_unavailable", e.to_string(), 5))?;
        for supports in [mesh::Supports::Keep, mesh::Supports::Removed] {
            if supports == mesh::Supports::Removed
                && !self.view.cls.iter().any(|c| SUPPORT_CODES.contains(c))
            {
                continue;
            }
            let name = if supports == mesh::Supports::Keep {
                "print.mesh"
            } else {
                "print-removed.mesh"
            };
            let header = mesh::write_print_mesh(
                &self.view,
                &directory.join(name),
                None,
                supports,
                false,
                6,
                false,
                None,
                None,
            )?;
            self.report["meshes"][supports.as_str()] =
                json!({"path":name,"vertices":header["vertices"]});
        }
        crate::inspection::write(directory, &self.view)?;
        if let Some(playback) = &self.playback {
            playback.write(directory, &self.report)?;
            self.report["playback"] = json!({"path":"playback.json","frames":playback.frames.len(),"state":"causal_history"});
        }
        self.report["inspection"] = json!({"page":"index.html","data":"inspection.json",
            "state":"final_prediction","physical_match_validated":false});
        fs::write(
            directory.join("simulation.json"),
            serde_json::to_vec_pretty(&self.report).unwrap(),
        )
        .map_err(|e| fail("output_failed", e.to_string(), 4))?;
        Ok(())
    }
}
