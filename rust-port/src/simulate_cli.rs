//! JSON command adapter for the native physical simulator.

use std::path::{Path, PathBuf};
use std::{fs, io::Write};

use serde_json::{Value, json};
use threedp_rs::engine;
use threedp_rs::evidence::{JobLock, artifact};
use threedp_rs::machine::MachineContext;
use threedp_rs::native_slice;
use threedp_rs::sim_engine::{
    direct::DirectOptions,
    input, plate,
    run::{self, OutputOptions, SimOptions},
    study_command,
};
use threedp_rs::simulation::{self, SimFailure};

use super::SimulateAction;

pub struct Outcome {
    pub payload: Value,
    pub warnings: Vec<Value>,
    pub exit_code: i32,
    pub gate_error: Option<(&'static str, String)>,
}

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> SimFailure {
    SimFailure::new(code, message, exit_code)
}

fn done(payload: Value) -> Outcome {
    Outcome {
        payload,
        warnings: Vec::new(),
        exit_code: 0,
        gate_error: None,
    }
}

fn read_json(path: &Path) -> Result<Value, SimFailure> {
    let bytes = fs::read(path).map_err(|e| fail("invalid_input", e.to_string(), 2))?;
    serde_json::from_slice(&bytes).map_err(|e| fail("invalid_input", e.to_string(), 2))
}

fn base_options(
    model: Option<String>,
    context: Option<PathBuf>,
    features: Option<PathBuf>,
    region: Option<String>,
) -> Result<SimOptions, SimFailure> {
    let context = context
        .as_deref()
        .map(read_json)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    let features = features.as_deref().map(read_json).transpose()?;
    Ok(SimOptions {
        root: threedp_rs::repository::root()
            .map_err(|e| fail(e.code, e.message, e.exit_code))?,
        model,
        context,
        features,
        region: input::parse_region(region.as_deref())?,
        ..SimOptions::default()
    })
}

#[allow(clippy::too_many_arguments)]
fn run_command(
    source: Option<PathBuf>,
    output: Option<PathBuf>,
    region: Option<String>,
    ambient_c: Option<f64>,
    printer_state: Option<PathBuf>,
    model: Option<String>,
    calibration: Option<PathBuf>,
    context: Option<PathBuf>,
    features: Option<PathBuf>,
    colour: Option<String>,
    no_mesh: bool,
    ply: bool,
    no_dynamics: bool,
    fail_on: Option<String>,
    element_mm: f64,
    raster_mm: f64,
    max_elements: usize,
    mesh_max_elements: usize,
    allow_partial_parse: bool,
    thermal: String,
    force: bool,
) -> Result<Outcome, SimFailure> {
    let source = source.ok_or_else(|| fail("missing_input", "Name the G-code to simulate.", 2))?;
    let output =
        output.ok_or_else(|| fail("missing_input", "Name a fresh --output directory.", 2))?;
    if output.exists() && !output.is_dir() {
        return Err(fail(
            "not_a_directory",
            format!("{} exists and is not a directory.", output.display()),
            2,
        ));
    }
    if output.is_dir()
        && !force
        && fs::read_dir(&output)
            .map_err(|e| fail("output_unavailable", e.to_string(), 3))?
            .next()
            .is_some()
    {
        return Err(fail(
            "output_exists",
            format!(
                "{} already holds files; outputs are never overwritten.",
                output.display()
            ),
            5,
        ));
    }
    if max_elements == 0 || mesh_max_elements == 0 {
        return Err(fail(
            "invalid_argument",
            "Element budgets must be positive.",
            2,
        ));
    }
    if colour.as_deref().is_some_and(|v| {
        v.len() != 7 || !v.starts_with('#') || !v[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Err(fail("invalid_argument", "--colour must be #RRGGBB.", 2));
    }
    let mut options = base_options(model, context, features, region)?;
    options.calibration = calibration;
    options.ambient_c = ambient_c;
    options.printer_state = printer_state;
    options.element_mm = element_mm;
    options.raster_mm = raster_mm;
    options.max_elements = max_elements;
    options.dynamics = !no_dynamics;
    options.allow_partial_parse = allow_partial_parse;
    options.thermal = thermal;
    let mut simulated = run::run(&source, &options)?;
    let output_result = simulated.write_output(&OutputOptions {
        directory: output,
        force,
        no_mesh,
        ply,
        colour,
        mesh_max_elements,
    })?;
    let mut result = done(output_result.payload);
    result.warnings = output_result.warnings;
    if let Some(level) = fail_on {
        let verdict = simulated.report["summary"]["verdict"]
            .as_str()
            .unwrap_or("incomplete");
        let rank = match verdict {
            "ok" => 0,
            "warn" | "incomplete" => 1,
            _ => 2,
        };
        let threshold = if level == "warn" { 1 } else { 2 };
        if rank >= threshold {
            result.exit_code = 1;
            result.gate_error = Some((
                "simulation_gate",
                format!(
                    "Verdict {verdict} reaches --fail-on {level}: {} failing and {} warning hotspots.",
                    simulated.report["summary"]["fail"], simulated.report["summary"]["warn"]
                ),
            ));
        }
    }
    Ok(result)
}

fn native_failure(
    code: &str,
    message: impl Into<String>,
    exit_code: i32,
) -> native_slice::NativeFailure {
    native_slice::NativeFailure {
        code: code.into(), message: message.into(), exit_code,
        hint: "Inspect the exact package and declared bounds; use a new output path after correcting the input.".into(),
        attempt: None,
    }
}

fn native_sim(error: SimFailure) -> native_slice::NativeFailure {
    native_failure(error.code, error.message, error.exit_code)
}

/// A post-claim refusal retains its own evidence without masking the original
/// typed error if the filesystem itself can no longer write.
fn native_failure_record(output: &Path, error: &native_slice::NativeFailure) {
    let path = output.join("failure.json");
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        let value = json!({"schema":"3dp/native-plate-physics-failure/1",
            "code":error.code,"message":error.message,"exit_code":error.exit_code,
            "hint":error.hint,
            "scope":"No completed two-route prediction; inspect retained .pending directory. No selection or print authorization."});
        let _ = serde_json::to_writer_pretty(&mut file, &value);
        let _ = file.flush();
        let _ = file.sync_all();
    }
}

fn native_output_path(result: &mut run::OutputResult, directory: &Path) {
    result.payload["directory"] = json!(directory);
    result.payload["report"]["path"] = json!(directory.join("simulation.json"));
    result.payload["physics_scope"]["path"] = json!(directory.join("physics-scope.json"));
}

#[allow(clippy::too_many_arguments)]
pub fn native_plate_command(
    package: PathBuf,
    sha256: String,
    output: PathBuf,
    limits_path: Option<PathBuf>,
    resources_path: Option<PathBuf>,
    model: Option<String>,
    calibration: Option<PathBuf>,
    context: Option<PathBuf>,
    features: Option<PathBuf>,
    max_elements: usize,
    element_mm: f64,
    raster_mm: f64,
    no_dynamics: bool,
    thermal: String,
) -> native_slice::Result<Outcome> {
    if max_elements == 0
        || max_elements > SimOptions::default().max_elements
        || !(0.05..=5.).contains(&element_mm)
        || !(0.02..=0.25).contains(&raster_mm)
    {
        return Err(native_failure(
            "invalid_argument",
            "Use 1..=3000000 elements, 0.05..=5 mm element size and 0.02..=0.25 mm raster spacing.",
            2,
        ));
    }
    let limits = limits_path
        .as_deref()
        .map(native_slice::read_limits)
        .transpose()?
        .unwrap_or_default();
    let resources = resources_path
        .as_deref()
        .map(native_slice::read_reader_resources)
        .transpose()?
        .unwrap_or_default();
    let mut options = base_options(model, context, features, None).map_err(native_sim)?;
    options.calibration = calibration;
    options.thermal = thermal;
    options.max_elements = max_elements;
    options.max_lines = options.max_lines.min(limits.max_lines);
    options.element_mm = element_mm;
    options.raster_mm = raster_mm;
    options.dynamics = !no_dynamics;
    fs::create_dir(&output).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            native_failure(
                "output_exists",
                format!(
                    "{} already exists; choose a fresh prediction directory.",
                    output.display()
                ),
                5,
            )
        } else {
            native_failure("output_failed", format!("{}: {e}", output.display()), 4)
        }
    })?;
    let result = (|| -> native_slice::Result<Outcome> {
        let output = output
            .canonicalize()
            .map_err(|e| native_failure("output_failed", e.to_string(), 4))?;
        let pending = output.join(format!(".pending-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&pending).map_err(|e| native_failure("output_failed", e.to_string(), 4))?;
        let mut prediction = plate::predict_package(
            &package,
            &sha256,
            &options,
            &DirectOptions {
                limits: limits.clone(),
                ..Default::default()
            },
            &resources,
        )?;
        let mut direct = prediction
            .direct
            .write_output(&OutputOptions {
                directory: pending.join("direct"),
                force: false,
                no_mesh: true,
                ply: false,
                colour: None,
                mesh_max_elements: 1,
            })
            .map_err(native_sim)?;
        let mut emitted = prediction
            .emitted
            .write_output(&OutputOptions {
                directory: pending.join("emitted"),
                force: false,
                no_mesh: true,
                ply: false,
                colour: None,
                mesh_max_elements: 1,
            })
            .map_err(native_sim)?;
        for name in [
            "direct/simulation.json",
            "direct/physics-scope.json",
            "emitted/simulation.json",
            "emitted/physics-scope.json",
        ] {
            let bytes = fs::metadata(pending.join(name))
                .map_err(|e| native_failure("output_failed", e.to_string(), 4))?
                .len();
            if bytes > limits.max_document_bytes {
                return Err(native_failure(
                    "resource_budget",
                    format!("{name} exceeds caller document allowance."),
                    1,
                ));
            }
        }
        let reconciliation_bytes = serde_json::to_vec_pretty(&prediction.reconciliation)
            .map_err(|e| native_failure("output_failed", e.to_string(), 4))?;
        if reconciliation_bytes.len() as u64 > limits.max_document_bytes {
            return Err(native_failure(
                "resource_budget",
                "Reconciliation exceeds caller document allowance.",
                1,
            ));
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(pending.join("reconciliation.json"))
            .map_err(|e| native_failure("output_failed", e.to_string(), 4))?;
        file.write_all(&reconciliation_bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| native_failure("output_failed", e.to_string(), 4))?;
        let complete = output.join("complete");
        native_output_path(&mut direct, &complete.join("direct"));
        native_output_path(&mut emitted, &complete.join("emitted"));
        fs::rename(&pending, &complete)
            .map_err(|e| native_failure("output_failed", e.to_string(), 4))?;
        let selection_eligible = prediction.package["selection_eligible"] == true;
        let eligible = prediction.reconciliation["optimizer_eligible"] == true;
        let matches = prediction.reconciliation["matches"] == true;
        let mut result = done(json!({"package":prediction.package,
            "direct":direct.payload,"emitted":emitted.payload,
            "reconciliation":prediction.reconciliation,
            "reconciliation_file":complete.join("reconciliation.json"),
            "pipeline_completed":true,"selection_eligible":selection_eligible,
            "optimizer_eligible":eligible,
            "limits":limits,"reader_resources":resources,
            "simulation_options":{"max_elements":max_elements,"max_lines":options.max_lines,
                "element_mm":element_mm,"raster_mm":raster_mm,"dynamics":!no_dynamics,
                "thermal":options.thermal},
            "scope":"Complete local two-route numerical comparison; no selection or print authorization."}));
        result.warnings = direct
            .warnings
            .into_iter()
            .chain(emitted.warnings)
            .collect();
        if !eligible {
            result.warnings.push(json!({"code":"native_plate_ineligible",
                "message":"Native plate physics remains diagnostic; package or report gates withhold optimizer eligibility."}));
        }
        if !matches {
            result.exit_code = 1;
            result.gate_error = Some(("physics_reconciliation",
                "Direct native and audited emitted predictions exceed the declared integration bounds.".into()));
        } else if !eligible {
            result.exit_code = 1;
            result.gate_error = Some(("physics_gates_pending",
                "Both complete routes agree, but native package or physics qualification gates remain pending.".into()));
        }
        Ok(result)
    })();
    result.map_err(|mut error| {
        error.attempt = Some(output.clone());
        error.hint = format!(
            "{} Inspect {}/failure.json and retained partial evidence; use a new output path.",
            error.hint,
            output.display()
        );
        native_failure_record(&output, &error);
        error
    })
}

fn fit_command(
    report_path: Option<PathBuf>,
    measured_path: Option<PathBuf>,
) -> Result<Outcome, SimFailure> {
    let report_path = report_path.ok_or_else(|| {
        fail(
            "missing_input",
            "Name the simulation.json and --measured observations.",
            2,
        )
    })?;
    let measured_path = measured_path.ok_or_else(|| {
        fail(
            "missing_input",
            "Name the simulation.json and --measured observations.",
            2,
        )
    })?;
    let report = read_json(&report_path)?;
    let measured = read_json(&measured_path)?;
    if report["schema"] != "3dp/simulation/1" {
        return Err(fail(
            "wrong_schema",
            format!(
                "{} is not a 3dp/simulation/1 report.",
                report_path.display()
            ),
            2,
        ));
    }
    let mut fitted = simulation::study::fit_observations(&report, &measured)?;
    let mut warnings = fitted["warnings"].as_array().cloned().unwrap_or_default();
    fitted
        .as_object_mut()
        .expect("fit object")
        .remove("warnings");
    let mut lines = String::new();
    if let Some(fields) = fitted["fitted"].as_object() {
        for (key, value) in fields {
            lines.push_str(&format!("{key} = {value}\n"));
        }
    }
    let calibration_toml = if lines.is_empty() {
        warnings.push(json!({"code":"nothing_fitted","message":"No observation fitted a constant; the comparisons are recorded in compared only."}));
        Value::Null
    } else {
        let report = report_path
            .canonicalize()
            .map_err(|e| fail("invalid_input", e.to_string(), 2))?;
        let measured = measured_path
            .canonicalize()
            .map_err(|e| fail("invalid_input", e.to_string(), 2))?;
        json!(format!(
            "[simulation]\n{lines}evidence = [{:?}, {:?}]\n",
            measured.to_string_lossy(),
            report.to_string_lossy()
        ))
    };
    fitted["calibration_toml"] = calibration_toml;
    fitted["report"] = json!({"path":report_path.canonicalize().map_err(|e| fail("invalid_input",e.to_string(),2))?});
    fitted["measured"] =
        json!(artifact(&measured_path).map_err(|e| fail("invalid_input", e.to_string(), 2))?);
    let mut result = done(fitted);
    result.warnings = warnings;
    Ok(result)
}

pub fn execute(action: SimulateAction) -> Result<Outcome, SimFailure> {
    match action {
        SimulateAction::Preview {
            source,
            output,
            design,
            region,
            context,
            ambient_c,
            printer_state,
            model,
            calibration,
            features,
            views,
            supports,
            light,
            size,
            samples,
            detail_mm,
            focus,
            direction,
            colour,
            thermal,
        } => {
            if !design.is_file() {
                return Err(fail(
                    "missing_file",
                    format!("Design is missing: {}", design.display()),
                    2,
                ));
            }
            let simulated = run_command(
                Some(source),
                Some(output.clone()),
                region,
                ambient_c,
                printer_state,
                model,
                calibration,
                context,
                features,
                colour,
                false,
                false,
                false,
                None,
                0.5,
                0.1,
                3_000_000,
                1_500_000,
                false,
                thermal,
                false,
            )?;
            let no_removed_mesh =
                supports == "removed" && !output.join("print-removed.mesh").is_file();
            let supports = if no_removed_mesh {
                "kept".to_owned()
            } else {
                supports
            };
            let rendered = render_command(
                Some(output.clone()),
                Some(design),
                views,
                supports,
                "filament".to_owned(),
                light,
                size,
                samples,
                detail_mm,
                focus,
                direction,
                0.0,
                false,
            )
            .map_err(|error| {
                fail(
                    error.code,
                    format!(
                        "Simulation remains in {}; render failed: {}",
                        output.display(),
                        error.message
                    ),
                    error.exit_code,
                )
            })?;
            let mut result =
                done(json!({"simulation":simulated.payload,"render":rendered.payload}));
            result.warnings = simulated
                .warnings
                .into_iter()
                .chain(rendered.warnings)
                .collect();
            if no_removed_mesh {
                result.warnings.push(json!({"code":"no_removed_mesh",
                    "message":"No separate support-removed mesh was produced; preview rendered print.mesh."}));
            }
            Ok(result)
        }
        SimulateAction::Run {
            source,
            output,
            region,
            ambient_c,
            printer_state,
            model,
            calibration,
            context,
            features,
            colour,
            no_mesh,
            ply,
            no_dynamics,
            fail_on,
            element_mm,
            raster_mm,
            max_elements,
            mesh_max_elements,
            allow_partial_parse,
            thermal,
            force,
        } => run_command(
            source,
            output,
            region,
            ambient_c,
            printer_state,
            model,
            calibration,
            context,
            features,
            colour,
            no_mesh,
            ply,
            no_dynamics,
            fail_on,
            element_mm,
            raster_mm,
            max_elements,
            mesh_max_elements,
            allow_partial_parse,
            thermal,
            force,
        ),
        SimulateAction::NativePlate { .. } => Err(fail(
            "invalid_dispatch",
            "Use the typed native plate command entry point.",
            4,
        )),
        SimulateAction::Fit { report, measured } => fit_command(report, measured),
        SimulateAction::Study { source, output } => {
            let value = study_command::study_command(&source, &output, &SimOptions::default())?;
            Ok(done(json!({"study":value})))
        }
        SimulateAction::Convergence {
            source,
            output,
            features,
            model,
            context,
            region,
            jobs,
        } => {
            let options = base_options(model, context, features, region)?;
            let value =
                study_command::convergence_command(&source, &output, &options, usize::from(jobs))?;
            Ok(done(json!({"convergence":value})))
        }
        SimulateAction::Uncertainty {
            source,
            parameters,
            output,
            features,
            model,
            context,
            region,
            jobs,
        } => {
            let options = base_options(model, context, features, region)?;
            let parameters = study_command::load_parameters(&parameters)?;
            let value = study_command::uncertainty_command(
                &source,
                &parameters,
                &output,
                &options,
                usize::from(jobs),
            )?;
            Ok(done(json!({"uncertainty":value})))
        }
        SimulateAction::Render {
            directory,
            design,
            views,
            supports,
            colour_mode,
            light,
            size,
            samples,
            detail_mm,
            focus,
            direction,
            design_remesh_mm,
            force,
        } => render_command(
            directory,
            design,
            views,
            supports,
            colour_mode,
            light,
            size,
            samples,
            detail_mm,
            focus,
            direction,
            design_remesh_mm,
            force,
        ),
        SimulateAction::SelfTest => {
            let result = threedp_rs::sim_engine::self_test::run(&SimOptions::default().root);
            let mut output = done(json!({"self_test":result}));
            if result["failed"].as_array().is_some_and(|v| !v.is_empty()) {
                output.exit_code = 1;
                output.gate_error = Some((
                    "self_test_failed",
                    format!(
                        "{} of {} checks failed.",
                        result["failed"].as_array().map_or(0, Vec::len),
                        result["checks"]
                    ),
                ));
            }
            Ok(output)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_command(
    directory: Option<PathBuf>,
    design: Option<PathBuf>,
    views: String,
    supports: String,
    colour_mode: String,
    light: String,
    size: u32,
    samples: u32,
    detail_mm: f64,
    focus: Option<String>,
    direction: Option<String>,
    design_remesh_mm: f64,
    force: bool,
) -> Result<Outcome, SimFailure> {
    let directory = directory
        .ok_or_else(|| fail("missing_input", "Name the directory simulate run wrote.", 2))?;
    let mesh = directory.join(if supports == "kept" {
        "print.mesh"
    } else {
        "print-removed.mesh"
    });
    if !mesh.is_file() {
        return Err(fail(
            "missing_file",
            format!(
                "No {} in {}.",
                mesh.file_name().unwrap().to_string_lossy(),
                directory.display()
            ),
            2,
        ));
    }
    let selected = views
        .split(',')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if selected.is_empty()
        || selected
            .iter()
            .any(|v| !["iso", "detail", "side", "top", "under"].contains(v))
    {
        return Err(fail(
            "invalid_argument",
            "Unknown --views; choose iso,detail,side,top,under.",
            2,
        ));
    }
    if !(64..=4096).contains(&size)
        || !(1..=4096).contains(&samples)
        || !detail_mm.is_finite()
        || detail_mm < 0.0
        || !design_remesh_mm.is_finite()
        || design_remesh_mm < 0.0
    {
        return Err(fail(
            "invalid_argument",
            "Render size, samples or millimetre dimensions are out of range.",
            2,
        ));
    }
    if design.as_ref().is_some_and(|p| !p.is_file()) {
        return Err(fail("missing_file", "Design mesh is missing.", 2));
    }
    let _lock = JobLock::acquire_named(&directory, &format!(".render-{supports}.lock"))
        .map_err(|e| fail("render_locked", e.to_string(), 5))?;
    let target = directory.join("photo").join(&supports);
    if target.exists() && !force {
        return Err(fail(
            "output_exists",
            format!(
                "{} exists; use --force to replace only the {supports} photographs.",
                target.display()
            ),
            5,
        ));
    }
    let repo = SimOptions::default().root;
    let blender = MachineContext::from_process(&repo)
        .resolve("engines", "blender", None, true)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?
        .ok_or_else(|| fail("environment_unavailable", "Blender is unavailable.", 3))?;
    let before = artifact(&mesh).map_err(|e| fail("missing_file", e.to_string(), 2))?;
    // A shared frame keeps the camera and lighting fixed when support geometry disappears.
    let frame_mesh = if directory.join("print.mesh").is_file() {
        directory.join("print.mesh")
    } else {
        mesh.clone()
    };
    let frame_before = if frame_mesh == mesh {
        before.clone()
    } else {
        artifact(&frame_mesh).map_err(|e| fail("missing_file", e.to_string(), 2))?
    };
    let report_path = directory.join("simulation.json");
    let report_before = if report_path.is_file() {
        Some((
            artifact(&report_path).map_err(|e| fail("invalid_input", e.to_string(), 2))?,
            read_json(&report_path)?,
        ))
    } else {
        None
    };
    if report_before.as_ref().is_some_and(|(_, report)| {
        report["meshes"][&supports]["sha256"].as_str() != Some(before.sha256.as_str())
            || (frame_mesh != mesh
                && report["meshes"]["kept"]["sha256"].as_str()
                    != Some(frame_before.sha256.as_str()))
    }) {
        return Err(fail(
            "artifact_changed",
            "The simulation report names a different print mesh.",
            5,
        ));
    }
    let design_before = design
        .as_deref()
        .map(artifact)
        .transpose()
        .map_err(|e| fail("missing_file", e.to_string(), 2))?;
    let photo = directory.join("photo");
    fs::create_dir_all(&photo).map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    let photo = photo
        .canonicalize()
        .map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    let target = photo.join(&supports);
    let pending = photo.join(format!(".{supports}-{}.pending", uuid::Uuid::new_v4()));
    fs::create_dir(&pending).map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    let mut argv = vec![
        blender.to_string_lossy().into_owned(),
        "--factory-startup".into(),
        "-b".into(),
        "-t".into(),
        "4".into(),
        "--python-exit-code".into(),
        "1".into(),
        "--python".into(),
        repo.join("kernel/blender/render_print.py")
            .to_string_lossy()
            .into_owned(),
        "--".into(),
        "--mesh".into(),
        mesh.canonicalize()
            .map_err(|e| fail("missing_file", e.to_string(), 2))?
            .to_string_lossy()
            .into_owned(),
        "--output-dir".into(),
        pending.to_string_lossy().into_owned(),
        "--frame-mesh".into(),
        frame_before.path.to_string_lossy().into_owned(),
        "--views".into(),
        selected.join(","),
        "--size".into(),
        size.to_string(),
        "--samples".into(),
        samples.to_string(),
        "--colour-mode".into(),
        colour_mode,
        "--light".into(),
        light,
        "--detail-mm".into(),
        detail_mm.to_string(),
    ];
    if let Some(design) = &design {
        argv.extend([
            "--design".into(),
            design
                .canonicalize()
                .map_err(|e| fail("missing_file", e.to_string(), 2))?
                .to_string_lossy()
                .into_owned(),
            "--design-remesh-mm".into(),
            design_remesh_mm.to_string(),
        ]);
    }
    if let Some(focus) = focus {
        argv.extend(["--focus".into(), focus]);
    }
    if let Some(direction) = direction {
        argv.extend(["--direction".into(), direction]);
    }
    let mut execution = engine::run_engine(&argv, &pending, "blender", 3600, 8.0)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    engine::require_engine(&execution, &[0]).map_err(|e| fail(e.code, e.message, e.exit_code))?;
    if artifact(&mesh)
        .map_err(|e| fail("artifact_changed", e.to_string(), 5))?
        .sha256
        != before.sha256
        || (frame_mesh != mesh
            && artifact(&frame_mesh).map_or(true, |after| after.sha256 != frame_before.sha256))
        || design_before.as_ref().is_some_and(|before| {
            artifact(&before.path).map_or(true, |after| after.sha256 != before.sha256)
        })
        || report_before.as_ref().is_some_and(|(before, _)| {
            artifact(&before.path).map_or(true, |after| after.sha256 != before.sha256)
        })
    {
        return Err(fail(
            "artifact_changed",
            "The print mesh or design changed while Blender rendered it.",
            5,
        ));
    }
    let mut record = read_json(&pending.join("render.json"))
        .map_err(|e| fail("invalid_engine_report", e.message, 4))?;
    let images = record["images"]
        .as_array()
        .ok_or_else(|| fail("invalid_engine_report", "render.json lacks images.", 4))?
        .iter()
        .map(|image| {
            let path = PathBuf::from(image["path"].as_str().unwrap_or(""));
            let relative = path.strip_prefix(&pending).map_err(|_| {
                fail(
                    "invalid_engine_report",
                    "Rendered image is outside its output directory.",
                    4,
                )
            })?;
            if relative.components().count() != 1 || relative.file_name().is_none() {
                return Err(fail(
                    "invalid_engine_report",
                    "Rendered image must be a file in its output directory.",
                    4,
                ));
            }
            let published = target.join(relative);
            artifact(&path)
                .map(|reference| {
                    json!({"path":published,"sha256":reference.sha256,
                "view":image["view"],"kind":image["kind"]})
                })
                .map_err(|e| fail("invalid_engine_report", e.to_string(), 4))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if images.is_empty() {
        return Err(fail(
            "invalid_engine_report",
            "Blender produced no images.",
            4,
        ));
    }
    record["images"] = json!(images);
    record["supports"] = json!(supports);
    record["mesh_sha256"] = json!(before.sha256);
    record["frame_mesh_sha256"] = json!(frame_before.sha256);
    execution["log"] = json!(target.join("blender.log"));
    for (name, value) in [
        ("render.json", &record),
        ("blender-execution.json", &execution),
    ] {
        fs::write(
            pending.join(name),
            serde_json::to_vec_pretty(value).unwrap(),
        )
        .map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    }
    // Keep the previous successful render until every new image has been verified.
    let backup = photo.join(format!(".{supports}-{}.previous", uuid::Uuid::new_v4()));
    let replaced = target.exists();
    if replaced && !force {
        return Err(fail(
            "output_exists",
            format!(
                "{} appeared during rendering; completed images remain in {}.",
                target.display(),
                pending.display()
            ),
            5,
        ));
    }
    if replaced {
        fs::rename(&target, &backup).map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    }
    if let Err(error) = fs::rename(&pending, &target) {
        let previous = if replaced {
            match fs::rename(&backup, &target) {
                Ok(()) => format!("Previous images restored to {}.", target.display()),
                Err(restore) => {
                    format!("Previous images remain in {}: {restore}.", backup.display())
                }
            }
        } else {
            String::new()
        };
        return Err(fail(
            "output_unavailable",
            format!(
                "Cannot publish render: {error}; completed images remain in {}. {previous}",
                pending.display()
            ),
            3,
        ));
    }
    let source = report_before.as_ref().map(|(_, report)| report);
    let design_source_status = if let Some(design) = design_before.as_ref() {
        if source
            .as_ref()
            .and_then(|report| report["slice_source"]["model"]["sha256"].as_str())
            == Some(design.sha256.as_str())
        {
            "exact_source"
        } else if source
            .as_ref()
            .is_some_and(|report| report["slice_source"]["status"] == "verified")
        {
            "different_asset"
        } else {
            "unverified"
        }
    } else {
        "no_design"
    };
    let mut result = done(json!({"directory":target,"supports":supports,
        "mesh":before,"frame_mesh":frame_before,"cameras":record["cameras"],"design":design_before,
        "design_source_status":design_source_status,
        "design_alignment":record["design_alignment"],
        "images":images,"execution":{"exit_code":execution["exit_code"],"seconds":execution["seconds"],
        "limits":execution["limits"],"log":execution["log"]}}));
    if replaced && let Err(error) = fs::remove_dir_all(&backup) {
        result.warnings.push(json!({"code":"previous_render_retained",
            "message":format!("New render published; previous images remain in {}: {error}", backup.display())}));
    }
    if design_source_status == "different_asset" {
        result.warnings.push(json!({"code":"design_source_differs",
            "message":"The rendered design differs from the hash-bound sliced model; check the conversion and selected object."}));
    } else if design_source_status == "unverified" {
        result
            .warnings
            .push(json!({"code":"design_source_unverified",
            "message":"The design-to-slice identity could not be verified."}));
    }
    if record["design_alignment"]["extent_mismatch"] == true {
        result.warnings.push(json!({"code":"design_extent_mismatch",
            "message":"Design and print extents differ by more than 1.8 on an axis; inspect the model selection, units or simulation crop."}));
    }
    Ok(result)
}
