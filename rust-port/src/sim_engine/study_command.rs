//! File-backed simulation studies. Physical predictions come from the same Rust engine as `run`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::capture::store::stamp;
use crate::evidence::{Artifact, artifact, verify, write_json};
use crate::simulation::{SimFailure, study};

use super::{
    input,
    run::{self, SimOptions},
};

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> SimFailure {
    SimFailure::new(code, message, exit_code)
}

fn output_fresh(path: &Path, kind: &str) -> Result<(), SimFailure> {
    if path.exists() {
        let mut entries = path
            .read_dir()
            .map_err(|e| fail("output_exists", e.to_string(), 5))?;
        if entries.next().is_some() {
            return Err(fail(
                "output_exists",
                format!("Choose a fresh {kind} directory."),
                5,
            ));
        }
    }
    Ok(())
}

fn create_output(path: &Path) -> Result<(), SimFailure> {
    std::fs::create_dir_all(path).map_err(|e| fail("output_unavailable", e.to_string(), 3))
}

fn write(path: &Path, value: &Value) -> Result<Artifact, SimFailure> {
    write_json(path, value).map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    artifact(path).map_err(|e| fail("output_unavailable", e.to_string(), 3))
}

fn file_artifact(path: &Path) -> Result<Artifact, SimFailure> {
    artifact(path).map_err(|e| fail("missing_file", e.to_string(), 2))
}

fn verified_reference(value: &Value) -> Result<Artifact, SimFailure> {
    let reference: Artifact = serde_json::from_value(value.clone()).map_err(|_| {
        fail(
            "missing_artifact",
            "Expected a path and SHA-256 reference.",
            2,
        )
    })?;
    verify(&reference).map_err(|_| {
        fail(
            "artifact_changed",
            format!("Artifact changed: {}", reference.path.display()),
            5,
        )
    })?;
    Ok(reference)
}

fn model(options: &SimOptions, context: &Value, spec: Option<&str>) -> Result<Value, SimFailure> {
    input::load_model(
        &options.root,
        spec.or(options.model.as_deref()),
        options.calibration.as_deref(),
        context,
        &run::implementation_signature(),
        &run::calibration_policy(&options.root)?,
    )
}

fn apply_simulation_options(options: &mut SimOptions, overrides: &Value) -> Result<(), SimFailure> {
    if let Some(keys) = overrides.as_object() {
        for key in keys.keys() {
            if !matches!(
                key.as_str(),
                "element_mm"
                    | "raster_mm"
                    | "ambient_c"
                    | "printer_state"
                    | "dynamics"
                    | "thermal"
                    | "allow_partial_parse"
                    | "region"
                    | "max_elements"
                    | "max_lines"
                    | "thresholds"
                    | "loads"
            ) {
                return Err(fail(
                    "invalid_argument",
                    format!("Unsupported simulation option: {key}"),
                    2,
                ));
            }
        }
    } else if !overrides.is_null() {
        return Err(fail(
            "invalid_argument",
            "Study simulation options must be an object.",
            2,
        ));
    }
    if let Some(value) = overrides.get("element_mm") {
        options.element_mm = value
            .as_f64()
            .ok_or_else(|| fail("invalid_argument", "element_mm must be numeric.", 2))?;
    }
    if let Some(value) = overrides.get("raster_mm") {
        options.raster_mm = value
            .as_f64()
            .ok_or_else(|| fail("invalid_argument", "raster_mm must be numeric.", 2))?;
    }
    if let Some(value) = overrides.get("ambient_c").filter(|value| !value.is_null()) {
        options.ambient_c = Some(
            value
                .as_f64()
                .ok_or_else(|| fail("invalid_argument", "ambient_c must be numeric.", 2))?,
        );
    }
    if let Some(value) = overrides
        .get("printer_state")
        .filter(|value| !value.is_null())
    {
        options.printer_state =
            Some(PathBuf::from(value.as_str().ok_or_else(|| {
                fail("invalid_argument", "printer_state must be a path.", 2)
            })?));
    }
    if let Some(value) = overrides.get("thresholds").filter(|value| !value.is_null()) {
        options.thresholds =
            Some(PathBuf::from(value.as_str().ok_or_else(|| {
                fail("invalid_argument", "thresholds must be a path.", 2)
            })?));
    }
    if let Some(value) = overrides.get("loads").filter(|value| !value.is_null()) {
        options.loads = Some(value.clone());
    }
    if let Some(value) = overrides.get("dynamics") {
        options.dynamics = value
            .as_bool()
            .ok_or_else(|| fail("invalid_argument", "dynamics must be a boolean.", 2))?;
    }
    if let Some(value) = overrides.get("thermal") {
        options.thermal = value
            .as_str()
            .ok_or_else(|| fail("invalid_argument", "thermal must be text.", 2))?
            .to_owned();
    }
    if let Some(value) = overrides.get("allow_partial_parse") {
        options.allow_partial_parse = value.as_bool().ok_or_else(|| {
            fail(
                "invalid_argument",
                "allow_partial_parse must be a boolean.",
                2,
            )
        })?;
    }
    if let Some(value) = overrides.get("region").filter(|value| !value.is_null()) {
        options.region = serde_json::from_value(value.clone())
            .map_err(|_| fail("invalid_region", "Expected two XYZ corners for region.", 2))?;
    }
    if let Some(value) = overrides.get("max_elements") {
        options.max_elements = value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| {
                fail(
                    "invalid_argument",
                    "max_elements must be a positive integer.",
                    2,
                )
            })?;
    }
    if let Some(value) = overrides.get("max_lines") {
        options.max_lines = value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| {
                fail(
                    "invalid_argument",
                    "max_lines must be a positive integer.",
                    2,
                )
            })?;
    }
    Ok(())
}

/// Fit bounded parameters to measured prints and save an unadopted candidate profile.
pub fn study_command(
    spec_path: &Path,
    output: &Path,
    options: &SimOptions,
) -> Result<Value, SimFailure> {
    output_fresh(output, "study")?;
    let raw = std::fs::read(spec_path).map_err(|e| fail("missing_file", e.to_string(), 2))?;
    let spec: Value =
        serde_json::from_slice(&raw).map_err(|e| fail("invalid_study", e.to_string(), 2))?;
    if spec["schema"] != "3dp/sim-study/1" {
        return Err(fail("invalid_study", "Use schema 3dp/sim-study/1.", 2));
    }
    let policy = run::calibration_policy(&options.root)?;
    let cases = spec["cases"].as_array().ok_or_else(|| {
        fail(
            "study_budget",
            "Invalid case/parameter count for the configured study budget.",
            2,
        )
    })?;
    let params = spec["parameters"].as_array().ok_or_else(|| {
        fail(
            "study_budget",
            "Invalid case/parameter count for the configured study budget.",
            2,
        )
    })?;
    if cases.is_empty()
        || cases.len() > policy["max_cases"].as_u64().unwrap_or(0) as usize
        || params.is_empty()
        || params.len() > policy["max_parameters"].as_u64().unwrap_or(0) as usize
    {
        return Err(fail(
            "study_budget",
            "Invalid case/parameter count for the configured study budget.",
            2,
        ));
    }
    let base = model(options, &cases[0]["context"], spec["model"].as_str())?;
    let mut evidence = Vec::<Artifact>::new();
    for case in cases {
        evidence.push(verified_reference(&case["gcode"])?);
        if let Some(refs) = case["evidence"].as_array() {
            for reference in refs {
                evidence.push(verified_reference(reference)?);
            }
        }
        for key in [
            "capture_record",
            "prepared_input",
            "before_print_prediction",
        ] {
            if let Some(reference) = case.get(key).filter(|v| !v.is_null()) {
                evidence.push(verified_reference(reference)?);
            }
        }
    }
    let mut sim_options = options.clone();
    apply_simulation_options(&mut sim_options, &spec["simulation"])?;
    sim_options.model_value = None;
    sim_options.calibration = None;
    // A fit model evaluation runs every case. Exact baseline/candidate replay
    // costs two more full-case passes under the original evaluation ceiling.
    let case_count = u64::try_from(cases.len())
        .map_err(|_| fail("study_budget", "Study case count overflow.", 2))?;
    let original_limit = policy["max_evaluations"].as_u64().unwrap_or(0);
    let case_simulation_ceiling = original_limit
        .checked_mul(case_count)
        .ok_or_else(|| fail("study_budget", "Study case-run ceiling overflow.", 2))?;
    let fit_limit = original_limit
        .checked_sub(2)
        .filter(|remaining| *remaining > 0)
        .ok_or_else(|| {
            fail(
                "study_budget",
                "Original evaluation budget cannot cover fitting and exact replay.",
                2,
            )
        })?;
    let mut fit_policy = policy.clone();
    fit_policy["max_evaluations"] = json!(fit_limit);
    let mut result = study::fit(
        &spec,
        &base,
        &fit_policy,
        |model, case| {
            let mut case_options = sim_options.clone();
            case_options.model_value = Some(model.clone());
            case_options.calibration = None;
            case_options.context = case["context"].clone();
            case_options.features = case.get("features").cloned();
            run::run(
                Path::new(case["gcode"]["path"].as_str().unwrap_or("")),
                &case_options,
            )
            .map(|simulation| simulation.report)
        },
        study::prospective_case,
    )?;
    let fit_model_evaluations = result["evaluations"]
        .as_u64()
        .ok_or_else(|| fail("study_budget", "Fit evaluation count missing.", 2))?;
    let fit_case_simulations = fit_model_evaluations
        .checked_mul(case_count)
        .ok_or_else(|| fail("study_budget", "Fit case-run count overflow.", 2))?;
    let replay_case_simulations = case_count
        .checked_mul(2)
        .ok_or_else(|| fail("study_budget", "Replay case-run count overflow.", 2))?;
    let total_case_simulations = fit_case_simulations
        .checked_add(replay_case_simulations)
        .ok_or_else(|| fail("study_budget", "Total case-run count overflow.", 2))?;
    if total_case_simulations > case_simulation_ceiling {
        return Err(fail(
            "study_budget",
            "Fitting and exact replay exceed the original case-run ceiling.",
            2,
        ));
    }
    result["policy"] = policy.clone();
    // Keep `evaluations` in its original fit-model-evaluation unit.
    result["fit_model_evaluations"] = json!(fit_model_evaluations);
    result["fit_case_simulations"] = json!(fit_case_simulations);
    result["replay_case_simulations"] = json!(replay_case_simulations);
    result["total_case_simulations"] = json!(total_case_simulations);
    result["case_simulation_ceiling"] = json!(case_simulation_ceiling);
    create_output(output)?;
    let mut inputs = spec.clone();
    inputs["meta"] = stamp();
    let input_ref = write(&output.join("study-input.json"), &inputs)?;
    let replay_baseline_model = result["evaluated_baseline_model"].clone();
    let mut candidate_model = base.clone();
    for item in result["parameters"].as_array().into_iter().flatten() {
        let path = item["path"]
            .as_str()
            .ok_or_else(|| fail("invalid_study", "Fitted parameter lacks a path.", 2))?;
        study::put(&mut candidate_model, path, item["value"].clone())?;
    }
    let threshold_path = sim_options
        .thresholds
        .clone()
        .unwrap_or_else(|| sim_options.root.join("profiles/thresholds-default.toml"));
    let thresholds = file_artifact(&threshold_path)?;
    let printer_state = sim_options
        .printer_state
        .as_deref()
        .map(file_artifact)
        .transpose()?;
    let replay_dir = output.join("replay");
    std::fs::create_dir(&replay_dir).map_err(|e| fail("output_unavailable", e.to_string(), 3))?;
    let mut replay_cases = Vec::with_capacity(cases.len());
    for (index, case) in cases.iter().enumerate() {
        let run_case = |model: &Value| -> Result<Value, SimFailure> {
            let mut case_options = sim_options.clone();
            case_options.model_value = Some(model.clone());
            case_options.context = case["context"].clone();
            case_options.features = case.get("features").cloned();
            let source = Path::new(case["gcode"]["path"].as_str().unwrap_or(""));
            let report = run::run(source, &case_options)?.report;
            Ok(study::replay_projection(&report))
        };
        let baseline = run_case(&replay_baseline_model)?;
        let candidate = run_case(&candidate_model)?;
        let baseline_ref = write(
            &replay_dir.join(format!("{index:04}-baseline.json")),
            &baseline,
        )?;
        let candidate_ref = write(
            &replay_dir.join(format!("{index:04}-candidate.json")),
            &candidate,
        )?;
        replay_cases.push(json!({"gcode":case["gcode"],
            "baseline_report":baseline_ref,"candidate_report":candidate_ref}));
    }
    result["replay"] = json!({"schema":"3dp/sim-study-replay/1",
        "options":serde_json::to_value(&sim_options).map_err(|e|fail("invalid_study",e.to_string(),2))?,
        "thresholds":thresholds,"printer_state":printer_state,"cases":replay_cases,
        "scope":"Exact source and software feature-report lineage; physical measurements require independent review."});
    result["evidence"] = json!(evidence);
    result["input"] = json!(input_ref);
    result["meta"] = stamp();
    result["implementation"] = run::implementation_signature();
    let study_ref = write(&output.join("study.json"), &result)?;
    let mut parameters = serde_json::Map::new();
    for item in result["parameters"].as_array().into_iter().flatten() {
        if let Some(path) = item["path"].as_str() {
            parameters.insert(path.to_owned(), item["value"].clone());
        }
    }
    let calibration = json!({"schema":"3dp/sim-calibration/1","scope":result["scope"],
        "parameters":parameters,"validation":study_ref,"model":base["_sources"]["model"],"meta":stamp()});
    let calibration_ref = write(&output.join("calibration.json"), &calibration)?;
    Ok(json!({"study":study_ref,"calibration":calibration_ref,
        "status":result["status"],"adopted":false,"reasons":result["reasons"],
        "parameters":result["parameters"],"validation":result["candidate_validation"]}))
}

/// Re-run one G-code at three spatial resolutions and save discretization comparisons.
pub fn convergence_command(
    source: &Path,
    output: &Path,
    options: &SimOptions,
    jobs: usize,
) -> Result<Value, SimFailure> {
    output_fresh(output, "convergence")?;
    let path = input::resolve_source(source)?;
    let gcode = file_artifact(&path)?;
    let base = if let Some(model) = &options.model_value {
        model.clone()
    } else {
        model(options, &options.context, None)?
    };
    let mut report = study::convergence(&base, jobs, |model, element_mm, raster_mm| {
        let mut configured = options.clone();
        configured.model_value = Some(model.clone());
        configured.element_mm = element_mm;
        configured.raster_mm = raster_mm;
        run::run(&path, &configured).map(|simulation| simulation.report)
    })?;
    report["gcode"] = json!(gcode);
    report["meta"] = stamp();
    create_output(output)?;
    let reference = write(&output.join("convergence.json"), &report)?;
    Ok(json!({"report":reference,"comparison":report["comparison"]}))
}

/// Run bounded deterministic parameter scenarios and save their measured feature range.
pub fn uncertainty_command(
    source: &Path,
    parameters: &Value,
    output: &Path,
    options: &SimOptions,
    jobs: usize,
) -> Result<Value, SimFailure> {
    output_fresh(output, "uncertainty")?;
    let path = input::resolve_source(source)?;
    let gcode = file_artifact(&path)?;
    let seed = u64::from_str_radix(&gcode.sha256[..16], 16)
        .map_err(|e| fail("invalid_input", e.to_string(), 2))?;
    let base = if let Some(model) = &options.model_value {
        model.clone()
    } else {
        model(options, &options.context, None)?
    };
    let policy = run::calibration_policy(&options.root)?;
    let mut report = study::uncertainty(&base, parameters, &policy, seed, jobs, |model| {
        let mut configured = options.clone();
        configured.model_value = Some(model.clone());
        run::run(&path, &configured).map(|simulation| simulation.report)
    })?;
    report["gcode"] = json!(gcode);
    report["meta"] = stamp();
    let features = report["features"].clone();
    let simulations = report["runs"].as_array().map_or(0, Vec::len);
    create_output(output)?;
    let reference = write(&output.join("uncertainty.json"), &report)?;
    Ok(json!({"report":reference,"features":features,"simulations":simulations}))
}

pub fn load_parameters(path: &Path) -> Result<Value, SimFailure> {
    let raw = std::fs::read(path).map_err(|e| fail("missing_file", e.to_string(), 2))?;
    serde_json::from_slice(&raw).map_err(|e| fail("invalid_argument", e.to_string(), 2))
}
