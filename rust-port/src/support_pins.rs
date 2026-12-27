//! Explicit support contacts and a two-object 3MF; build123d stays in its Python engine.

use crate::engine;
use crate::evidence::{Artifact, artifact, verify, write_json};
use crate::machine::MachineContext;
use crate::repository;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct SupportFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> SupportFailure {
    SupportFailure {
        code,
        message: message.into(),
        exit_code,
    }
}

fn source(path: &Path) -> Result<Artifact, SupportFailure> {
    let path = path
        .canonicalize()
        .map_err(|error| fail("missing_file", error.to_string(), 2))?;
    if !path.is_file() {
        return Err(fail(
            "missing_file",
            format!("Not a file: {}", path.display()),
            2,
        ));
    }
    artifact(&path).map_err(|error| fail("invalid_source", error.to_string(), 2))
}

fn fresh_output(path: &Path) -> Result<PathBuf, SupportFailure> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|error| fail("output_unavailable", error.to_string(), 3))?;
    fs::create_dir(path).map_err(|error| {
        let code = if error.kind() == std::io::ErrorKind::AlreadyExists {
            "output_exists"
        } else {
            "output_unavailable"
        };
        fail(
            code,
            format!("Use a fresh output directory {}: {error}", path.display()),
            if code == "output_exists" { 5 } else { 3 },
        )
    })?;
    path.canonicalize()
        .map_err(|error| fail("output_unavailable", error.to_string(), 3))
}

fn checked_number(
    name: &str,
    number: Option<f64>,
    minimum: f64,
    maximum: f64,
) -> Result<Option<f64>, SupportFailure> {
    if number.is_some_and(|value| !value.is_finite() || value < minimum || value > maximum) {
        return Err(fail(
            "invalid_argument",
            format!("{name} must be between {minimum} and {maximum}."),
            2,
        ));
    }
    Ok(number)
}

fn checked_coordinates(label: &str, text: &str, count: usize) -> Result<(), SupportFailure> {
    let values: Vec<_> = text.split(',').collect();
    if values.len() != count
        || values
            .iter()
            .any(|value| !value.parse::<f64>().is_ok_and(|n| n.is_finite()))
    {
        return Err(fail(
            "invalid_argument",
            format!("{label} needs {count} finite comma-separated millimetre values."),
            2,
        ));
    }
    Ok(())
}

fn interpreter() -> Result<(PathBuf, PathBuf), SupportFailure> {
    let root =
        repository::root().map_err(|error| fail(error.code, error.message, error.exit_code))?;
    let python = MachineContext::from_process(&root)
        .resolve("interpreters", "cad", None, true)
        .map_err(|error| fail(error.code, error.message, error.exit_code))?
        .ok_or_else(|| fail("environment_unavailable", "Missing CAD interpreter.", 3))?;
    Ok((root, python))
}

fn run(output: &Path, argv: &[String], timeout: u64) -> Result<Value, SupportFailure> {
    let execution = engine::run_engine(argv, output, "support", timeout, 6.0)
        .map_err(|error| fail(error.code, error.message, error.exit_code))?;
    write_json(&output.join("execution.json"), &execution)
        .map_err(|error| fail("output_unavailable", error.to_string(), 3))?;
    Ok(execution)
}

fn require_success(execution: &Value) -> Result<(), SupportFailure> {
    engine::require_engine(execution, &[0])
        .map_err(|error| fail(error.code, error.message, error.exit_code))?;
    Ok(())
}

fn report(path: &Path) -> Result<Value, SupportFailure> {
    serde_json::from_slice(
        &fs::read(path).map_err(|error| fail("missing_report", error.to_string(), 4))?,
    )
    .map_err(|error| fail("invalid_report", error.to_string(), 4))
}

fn unchanged(source: &Artifact) -> Result<(), SupportFailure> {
    verify(source).map_err(|error| fail("changed_artifact", error.to_string(), 5))?;
    Ok(())
}

pub struct SuggestOptions {
    pub mesh: PathBuf,
    pub output: PathBuf,
    pub min_z: Option<f64>,
    pub radius: Option<f64>,
    pub exclude_boxes: Vec<String>,
}

pub fn suggest(options: &SuggestOptions) -> Result<Value, SupportFailure> {
    let mesh = source(&options.mesh)?;
    checked_number("--min-z", options.min_z, 0.0, 1000.0)?;
    checked_number("--radius", options.radius, 0.1, 100.0)?;
    for box_mm in &options.exclude_boxes {
        checked_coordinates("--exclude-box", box_mm, 6)?;
    }
    let (root, python) = interpreter()?;
    let output = fresh_output(&options.output)?;
    let candidates = output.join("candidates.json");
    let mut argv = vec![
        python.display().to_string(),
        root.join("kernel/mesh/pin_supports.py")
            .display()
            .to_string(),
        "suggest".into(),
        "--mesh".into(),
        mesh.path.display().to_string(),
        "--out".into(),
        candidates.display().to_string(),
    ];
    if let Some(value) = options.min_z {
        argv.extend(["--min-z".into(), value.to_string()]);
    }
    if let Some(value) = options.radius {
        argv.extend(["--radius".into(), value.to_string()]);
    }
    for box_mm in &options.exclude_boxes {
        argv.extend(["--exclude-box".into(), box_mm.clone()]);
    }
    let execution = run(&output, &argv, 180)?;
    require_success(&execution)?;
    unchanged(&mesh)?;
    let result = report(&candidates)?;
    if result["schema"] != "pin-supports/candidates/1" || result["mesh_sha256"] != mesh.sha256 {
        return Err(fail(
            "invalid_report",
            "Support candidates do not match the source mesh.",
            5,
        ));
    }
    Ok(
        json!({"directory":output,"mesh":mesh,"candidates":artifact(&candidates).map_err(|error| fail("missing_report",error.to_string(),4))?,
        "candidate_count":result["candidates"].as_array().map(Vec::len),"execution":execution,
        "next":["Inspect contact sites against fragile features, then run support build with selected contacts."]}),
    )
}

pub struct BuildOptions {
    pub mesh: PathBuf,
    pub contacts: PathBuf,
    pub output: PathBuf,
    pub tip: Option<f64>,
    pub gap: Option<f64>,
    pub stem: Option<f64>,
    pub base_diam: Option<f64>,
    pub arm_max: Option<f64>,
    pub index_max_edge: Option<f64>,
    pub bed_centre: Option<String>,
    pub bed_mast: bool,
    pub drop_refused: bool,
    pub exclude_boxes: Vec<String>,
}

pub fn build(options: &BuildOptions) -> Result<Value, SupportFailure> {
    let mesh = source(&options.mesh)?;
    let contacts = source(&options.contacts)?;
    for (name, value, min, max) in [
        ("--tip", options.tip, 0.1, 10.0),
        ("--gap", options.gap, 0.0, 5.0),
        ("--stem", options.stem, 0.2, 20.0),
        ("--base-diam", options.base_diam, 0.5, 50.0),
        ("--arm-max", options.arm_max, 0.0, 100.0),
        ("--index-max-edge", options.index_max_edge, 0.05, 5.0),
    ] {
        checked_number(name, value, min, max)?;
    }
    if options
        .tip
        .zip(options.stem)
        .is_some_and(|(tip, stem)| tip > stem)
    {
        return Err(fail("invalid_argument", "--tip must not exceed --stem.", 2));
    }
    if let Some(centre) = &options.bed_centre {
        checked_coordinates("--bed-centre", centre, 2)?;
    }
    for box_mm in &options.exclude_boxes {
        checked_coordinates("--exclude-box", box_mm, 6)?;
    }
    let (root, python) = interpreter()?;
    let output = fresh_output(&options.output)?;
    let support_stl = output.join("supports.stl");
    let combined = output.join("combined.3mf");
    let report_path = output.join("report.json");
    let mut argv = vec![
        python.display().to_string(),
        root.join("kernel/mesh/pin_supports.py")
            .display()
            .to_string(),
        "build".into(),
        "--mesh".into(),
        mesh.path.display().to_string(),
        "--contacts".into(),
        contacts.path.display().to_string(),
        "--out-stl".into(),
        support_stl.display().to_string(),
        "--out-3mf".into(),
        combined.display().to_string(),
        "--report".into(),
        report_path.display().to_string(),
    ];
    for (flag, value) in [
        ("--tip", options.tip),
        ("--gap", options.gap),
        ("--stem", options.stem),
        ("--base-diam", options.base_diam),
        ("--arm-max", options.arm_max),
        ("--index-max-edge", options.index_max_edge),
    ] {
        if let Some(value) = value {
            argv.extend([flag.into(), value.to_string()]);
        }
    }
    if let Some(centre) = &options.bed_centre {
        argv.extend(["--bed-centre".into(), centre.clone()]);
    }
    if options.bed_mast {
        argv.push("--bed-mast".into());
    }
    if options.drop_refused {
        argv.push("--drop-refused".into());
    }
    for box_mm in &options.exclude_boxes {
        argv.extend(["--exclude-box".into(), box_mm.clone()]);
    }
    let execution = run(&output, &argv, 900)?;
    if execution["exit_code"] != 0 && report_path.is_file() {
        let blocked = report(&report_path)?;
        if blocked["mesh_sha256"] == mesh.sha256
            && (blocked["schema"] == "pin-supports/refusal/1" || blocked["penetration"] == true)
        {
            let reason = blocked["refused_contacts"]
                .as_array()
                .and_then(|items| items.first())
                .and_then(|item| item["reason"].as_str())
                .unwrap_or("A generated pin penetrates the model.");
            return Err(fail(
                "support_geometry_failed",
                format!("{reason} See {}", report_path.display()),
                1,
            ));
        }
    }
    require_success(&execution)?;
    unchanged(&mesh)?;
    unchanged(&contacts)?;
    let built = report(&report_path)?;
    if built["schema"] != "pin-supports/report/2"
        || built["mesh_sha256"] != mesh.sha256
        || built["penetration"] != false
    {
        return Err(fail(
            "invalid_report",
            "Support report is unbound or shows model penetration.",
            1,
        ));
    }
    let supports =
        artifact(&support_stl).map_err(|error| fail("missing_report", error.to_string(), 4))?;
    let bundle =
        artifact(&combined).map_err(|error| fail("missing_report", error.to_string(), 4))?;
    if built["supports_stl_sha256"] != supports.sha256
        || built["combined_3mf_sha256"] != bundle.sha256
    {
        return Err(fail(
            "invalid_report",
            "Support outputs changed after the clearance report.",
            5,
        ));
    }
    Ok(
        json!({"directory":output,"mesh":mesh,"contacts":contacts,"supports":supports,"combined_3mf":bundle,
        "report":artifact(&report_path).map_err(|error| fail("missing_report",error.to_string(),4))?,
        "pin_count":built["contacts"].as_array().map(Vec::len),"refused_count":built["refused_contacts"].as_array().map(Vec::len),
        "min_clearance_mm":built["min_clearance_mm"],"distance_exact_fraction":built["exact_fraction"],
        "min_clearance_exact":built["contacts"].as_array().is_some_and(|items| items.iter().all(|item| item["min_clearance_exact"]==true)),
        "clearance_scope":"Sampled support-surface distances. The nearest-face sign can misclassify concave edges; inspect geometry and sliced paths before print acceptance.",
        "z_gaps_between_pins":built["z_gaps_between_pins"],"print_ready":false,"execution":execution,
        "next":["Slice the exact 3MF with slicer supports off; inspect actual toolpaths, contact gaps and cutter access."]}),
    )
}
