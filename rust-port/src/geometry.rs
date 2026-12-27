//! Artwork geometry orchestration. Blender and the mesh checker remain external engines.

use crate::engine::{self, EngineFailure};
use crate::evidence::{Artifact, artifact, verify, write_json};
use crate::jobs::{self, JobFailure};
use crate::machine::{MachineContext, MachineFailure};
use crate::repository;
use crate::status::{self, StatusFailure};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct GeometryFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl GeometryFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

impl From<EngineFailure> for GeometryFailure {
    fn from(error: EngineFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}

impl From<JobFailure> for GeometryFailure {
    fn from(error: JobFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}

impl From<MachineFailure> for GeometryFailure {
    fn from(error: MachineFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}

impl From<StatusFailure> for GeometryFailure {
    fn from(error: StatusFailure) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}

fn root() -> Result<PathBuf, GeometryFailure> {
    repository::root()
        .map_err(|error| GeometryFailure::new(error.code, error.message, error.exit_code))
}

fn artifact_value(path: &Path) -> Result<Value, GeometryFailure> {
    let item = artifact(path).map_err(|error| {
        GeometryFailure::new(
            "missing_artifact",
            format!("{}: {error}", path.display()),
            2,
        )
    })?;
    serde_json::to_value(item)
        .map_err(|error| GeometryFailure::new("invalid_artifact", error.to_string(), 2))
}

fn read_json(path: &Path) -> Result<Value, GeometryFailure> {
    let bytes = fs::read(path).map_err(|error| {
        GeometryFailure::new("missing_file", format!("{}: {error}", path.display()), 2)
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        GeometryFailure::new(
            "invalid_json",
            format!("Cannot read JSON from {}: {error}", path.display()),
            2,
        )
    })
}

fn engine_path(kind: &str, role: &str, root: &Path) -> Result<PathBuf, GeometryFailure> {
    MachineContext::from_process(root)
        .resolve(kind, role, None, true)?
        .ok_or_else(|| {
            GeometryFailure::new(
                "environment_unavailable",
                format!("Missing {kind}.{role}"),
                3,
            )
        })
}

fn topology_interpreter(root: &Path) -> Option<PathBuf> {
    let machine = MachineContext::from_process(root);
    let profile = machine.load(None).ok()?;
    let provides = profile
        .get("interpreters")?
        .get("cad")?
        .get("provides")?
        .as_array()?;
    if !provides.iter().any(|item| item.as_str() == Some("trimesh")) {
        return None;
    }
    engine_path("interpreters", "cad", root).ok()
}

fn blender(script: &str, args: &[String], root: &Path) -> Result<Vec<String>, GeometryFailure> {
    let mut command = vec![
        engine_path("engines", "blender", root)?
            .display()
            .to_string(),
        "--factory-startup".to_owned(),
        "-b".to_owned(),
        "-t".to_owned(),
        "4".to_owned(),
        "--python-exit-code".to_owned(),
        "1".to_owned(),
        "--python".to_owned(),
        root.join(script).display().to_string(),
        "--".to_owned(),
    ];
    command.extend_from_slice(args);
    Ok(command)
}

fn run(command: &[String], directory: &Path, name: &str) -> Result<(), GeometryFailure> {
    let record = engine::run_engine(command, directory, name, 180, 4.0)?;
    engine::require_engine(&record, &[0])?;
    Ok(())
}

fn source_path(candidate: &Value) -> Result<PathBuf, GeometryFailure> {
    let item: Artifact = serde_json::from_value(candidate["mesh"].clone()).map_err(|_| {
        GeometryFailure::new(
            "invalid_artifact",
            "Candidate mesh needs path and sha256.",
            2,
        )
    })?;
    verify(&item).map_err(|_| {
        GeometryFailure::new(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", item.path.display()),
            5,
        )
    })
}

fn number(value: &Value, field: &str) -> Result<f64, GeometryFailure> {
    value.as_f64().ok_or_else(|| {
        GeometryFailure::new(
            "invalid_engine_report",
            format!("Missing numeric {field}."),
            4,
        )
    })
}

fn affine(transform: &Value) -> Result<Value, GeometryFailure> {
    let scale = number(&transform["scale"], "source_transform.scale")?;
    let translation = transform["translation_mm"].as_array().ok_or_else(|| {
        GeometryFailure::new(
            "invalid_engine_report",
            "Missing source_transform.translation_mm.",
            4,
        )
    })?;
    if translation.len() != 3 {
        return Err(GeometryFailure::new(
            "invalid_engine_report",
            "Expected three translation values.",
            4,
        ));
    }
    let values: Vec<f64> = translation
        .iter()
        .enumerate()
        .map(|(index, value)| number(value, &format!("source_transform.translation_mm[{index}]")))
        .collect::<Result<_, _>>()?;
    Ok(json!([
        [scale, 0.0, 0.0, values[0]],
        [0.0, scale, 0.0, values[1]],
        [0.0, 0.0, scale, values[2]],
        [0.0, 0.0, 0.0, 1.0]
    ]))
}

pub fn inspect(candidate: &Value, height: f64, directory: &Path) -> Result<Value, GeometryFailure> {
    let root = root()?;
    let mut candidate = candidate.clone();
    let source = source_path(&candidate)?;
    let dependencies = jobs::bind(&status::check_inputs(&candidate, &json!(height))?)?;
    let out = directory.join("inspection");
    let command = blender(
        "kernel/blender/check_mesh.py",
        &[
            "--source".to_owned(),
            source.display().to_string(),
            "--height-mm".to_owned(),
            format!("{height:?}"),
            "--out-dir".to_owned(),
            out.display().to_string(),
        ],
        &root,
    )?;
    run(&command, directory, "inspect")?;
    let inspected = read_json(&out.join("inspection.json"))?;
    let independent = directory.join("export-check.json");
    let mesh_interpreter = engine_path("interpreters", "mesh", &root);
    let topology = mesh_interpreter.as_ref().err().and_then(|error| {
        (error.exit_code == 3)
            .then(|| topology_interpreter(&root))
            .flatten()
    });
    match mesh_interpreter.or_else(|error| topology.ok_or(error)) {
        Ok(python) => {
            let command = vec![
                python.display().to_string(),
                root.join("kernel/mesh/check_export.py")
                    .display()
                    .to_string(),
                "--source".to_owned(),
                source.display().to_string(),
                "--report".to_owned(),
                independent.display().to_string(),
            ];
            run(&command, directory, "check-export")?;
        }
        Err(error) if error.exit_code == 3 => {
            write_json(&independent, &json!({"schema":"3dp/1","command":"check-export",
                "ok":false,"status":"unavailable","source_sha256":candidate["mesh"]["sha256"],
                "gates":{"independent_export":null},"reason":error.message,
                "scope":"Blender inspection is available; independent topology and self-intersection checks remain unverified."}))
                .map_err(|io| GeometryFailure::new("os_error", io.to_string(), 4))?;
        }
        Err(error) => return Err(error),
    }
    let exported = read_json(&independent)?;
    if inspected["source_sha256"] != candidate["mesh"]["sha256"]
        || exported["source_sha256"] != candidate["mesh"]["sha256"]
    {
        return Err(GeometryFailure::new(
            "check_binding",
            "Inspection source changed while checking.",
            5,
        ));
    }
    let gates = inspected["gates"].as_object().ok_or_else(|| {
        GeometryFailure::new("invalid_engine_report", "Inspection lacks gates.", 4)
    })?;
    let mut merged_gates: Map<String, Value> = gates.clone();
    let export_gates = exported["gates"].as_object().ok_or_else(|| {
        GeometryFailure::new("invalid_engine_report", "Export check lacks gates.", 4)
    })?;
    merged_gates.extend(export_gates.clone());
    candidate["inspection"] = artifact_value(&out.join("inspection.json"))?;
    candidate["export_check"] = artifact_value(&independent)?;
    candidate["checks_passed"] = json!(inspected["ok"] == true && exported["ok"] == true);
    let mut checks = inspected["checks"].clone();
    if exported["status"] == "unavailable" {
        checks["independent_export"] = json!({"status":"unavailable","reason":exported["reason"]});
    } else if exported["intersections"]["status"] == "unchecked" {
        checks["independent_export"] = json!({"status":"partial",
            "topology_gates":exported["gates"],"intersection_status":"unchecked",
            "reason":exported["intersections"]["error"]});
    }
    candidate["summary"] = json!({"checks":checks,"gates":merged_gates});
    let thin_spots = out.join("thin-spots.glb");
    if thin_spots.is_file() {
        candidate["thin_spots"] = artifact_value(&thin_spots)?;
    } else {
        candidate.as_object_mut().unwrap().remove("thin_spots");
    }
    if let Some(reason) = jobs::stale_reason(
        &dependencies,
        &status::check_inputs(&candidate, &json!(height))?,
    ) {
        return Err(GeometryFailure::new("check_inputs_changed", reason, 5));
    }
    candidate["check_dependencies"] = dependencies;
    Ok(candidate)
}

pub fn normalize(
    source: &Path,
    height: f64,
    directory: &Path,
    identifier: &str,
) -> Result<Value, GeometryFailure> {
    let root = root()?;
    let out = directory.join("normalized");
    let command = blender(
        "kernel/blender/check_mesh.py",
        &[
            "--source".to_owned(),
            source.display().to_string(),
            "--height-mm".to_owned(),
            format!("{height:?}"),
            "--out-dir".to_owned(),
            out.display().to_string(),
            "--normalize".to_owned(),
        ],
        &root,
    )?;
    run(&command, directory, "normalize")?;
    let report = read_json(&out.join("inspection.json"))?;
    let candidate = json!({
        "id":identifier,
        "mesh":artifact_value(&out.join("normalized.stl"))?,
        "source_matrix":affine(&report["source_transform"])?
    });
    inspect(&candidate, height, directory)
}

#[derive(Debug, Clone, Copy)]
pub struct SmoothPolicy {
    pub bounds: [f64; 6],
    pub iterations: i32,
    pub max_move_mm: f64,
    pub bed_band_mm: f64,
}

pub fn smooth(
    candidate: &Value,
    height: f64,
    directory: &Path,
    identifier: &str,
    policy: SmoothPolicy,
) -> Result<Value, GeometryFailure> {
    let SmoothPolicy {
        bounds,
        iterations,
        max_move_mm,
        bed_band_mm,
    } = policy;
    if bounds
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        || (0..3).any(|axis| bounds[axis] >= bounds[axis + 3])
    {
        return Err(GeometryFailure::new(
            "invalid_box",
            "Use minX minY minZ maxX maxY maxZ, increasing within 0..1.",
            2,
        ));
    }
    if !(1..=100).contains(&iterations) {
        return Err(GeometryFailure::new(
            "invalid_iterations",
            "Use 1..100 iterations.",
            2,
        ));
    }
    if !max_move_mm.is_finite()
        || max_move_mm <= 0.0
        || !bed_band_mm.is_finite()
        || bed_band_mm < 0.0
    {
        return Err(GeometryFailure::new(
            "invalid_arguments",
            "Motion limits must be finite and nonnegative; --max-move-mm must be positive.",
            2,
        ));
    }
    let root = root()?;
    let source = source_path(candidate)?;
    let out = directory.join("smooth");
    let mut command = vec![
        engine_path("interpreters", "mesh", &root)?
            .display()
            .to_string(),
        root.join("kernel/mesh/smooth.py").display().to_string(),
        "--source".to_owned(),
        source.display().to_string(),
        "--out-dir".to_owned(),
        out.display().to_string(),
        "--box".to_owned(),
    ];
    command.extend(bounds.iter().map(|value| format!("{value:?}")));
    command.extend([
        "--iterations".to_owned(),
        iterations.to_string(),
        "--max-move-mm".to_owned(),
        format!("{max_move_mm:?}"),
        "--bed-band-mm".to_owned(),
        format!("{bed_band_mm:?}"),
    ]);
    run(&command, directory, "smooth")?;
    let source_matrix = candidate.get("source_matrix").ok_or_else(|| {
        GeometryFailure::new("invalid_candidate", "Candidate lacks source_matrix.", 4)
    })?;
    let edited = json!({
        "id":identifier,
        "mesh":artifact_value(&out.join("smoothed.stl"))?,
        "source_matrix":source_matrix,
        "parent":candidate["id"],
        "parent_mesh":candidate["mesh"],
        "smoothing":artifact_value(&out.join("smooth.json"))?
    });
    inspect(&edited, height, directory)
}

#[derive(Debug, Clone)]
pub struct RepairPolicy {
    pub dilation_mm: f64,
    pub smooth_mm: f64,
    pub pitch_mm: f64,
    pub remesh_mm: Option<f64>,
    pub closing_steps: i32,
    pub fill_enclosed: bool,
    pub components: String,
    pub floor_mm: f64,
    pub rescale_input: bool,
    pub interior: String,
    pub offset_mm: f64,
    pub fit_height: bool,
}

fn matrix(value: &Value, name: &str) -> Result<[[f64; 4]; 4], GeometryFailure> {
    let rows = value.as_array().ok_or_else(|| {
        GeometryFailure::new("invalid_engine_report", format!("{name} must be 4x4."), 4)
    })?;
    if rows.len() != 4 {
        return Err(GeometryFailure::new(
            "invalid_engine_report",
            format!("{name} must be 4x4."),
            4,
        ));
    }
    let mut output = [[0.0; 4]; 4];
    for (index, row) in rows.iter().enumerate() {
        let columns = row
            .as_array()
            .filter(|columns| columns.len() == 4)
            .ok_or_else(|| {
                GeometryFailure::new("invalid_engine_report", format!("{name} must be 4x4."), 4)
            })?;
        for (column, value) in columns.iter().enumerate() {
            output[index][column] = number(value, name)?;
        }
    }
    Ok(output)
}

fn multiply(left: [[f64; 4]; 4], right: [[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut output = [[0.0; 4]; 4];
    for row in 0..4 {
        for column in 0..4 {
            output[row][column] = (0..4)
                .map(|axis| left[row][axis] * right[axis][column])
                .sum();
        }
    }
    output
}

pub fn patch(
    candidate: &Value,
    height: f64,
    directory: &Path,
    identifier: &str,
    request_path: &Path,
) -> Result<Value, GeometryFailure> {
    let request = read_json(request_path)?;
    if request["schema"] != "3dp/primitive-patch/1"
        || request["geometry_sha256"] != candidate["mesh"]["sha256"]
    {
        return Err(GeometryFailure::new(
            "patch_geometry",
            "Primitive request must bind the selected geometry.",
            5,
        ));
    }
    let root = root()?;
    let source = source_path(candidate)?;
    let copied = directory.join("patch-request.json");
    write_json(&copied, &request)
        .map_err(|error| GeometryFailure::new("os_error", error.to_string(), 2))?;
    let mut kernels = vec![
        "kernel/mesh/primitive_patch.py",
        "kernel/blender/solidify.py",
    ];
    if request["kind"] == "curve-assembly" {
        kernels.push("kernel/mesh/curve_assembly.py");
    }
    let mut live = Vec::new();
    let mut implementation = Vec::new();
    for (index, name) in kernels.iter().enumerate() {
        let source = root.join(name);
        let saved = directory.join(format!(
            "implementation-{index}-{}",
            source.file_name().unwrap().to_string_lossy()
        ));
        live.push(
            artifact(&source)
                .map_err(|error| GeometryFailure::new("missing_artifact", error.to_string(), 2))?,
        );
        fs::copy(&source, &saved)
            .map_err(|error| GeometryFailure::new("os_error", error.to_string(), 2))?;
        implementation.push(artifact_value(&saved)?);
    }
    let dependencies = jobs::bind(&json!({
        "geometry":candidate["mesh"],"request":artifact_value(&copied)?,
        "target":request.get("target"),"implementation":implementation
    }))?;
    let out = directory.join("patch");
    let command = vec![
        engine_path("interpreters", "mesh", &root)?
            .display()
            .to_string(),
        root.join(kernels[0]).display().to_string(),
        "--source".to_owned(),
        source.display().to_string(),
        "--request".to_owned(),
        copied.display().to_string(),
        "--output".to_owned(),
        out.display().to_string(),
    ];
    run(&command, directory, "primitive-patch")?;
    for source in live {
        verify(&source).map_err(|_| {
            GeometryFailure::new(
                "artifact_changed",
                "Patch implementation changed while running.",
                5,
            )
        })?;
    }
    jobs::verify_dependencies(&dependencies)?;
    let report_path = out.join("patch.json");
    let report = read_json(&report_path)?;
    let identity = json!([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0]
    ]);
    let transform = matrix(
        report.get("source_to_output_matrix").unwrap_or(&identity),
        "source_to_output_matrix",
    )?;
    let original = matrix(&candidate["source_matrix"], "source_matrix")?;
    let det = transform[0][0]
        * (transform[1][1] * transform[2][2] - transform[1][2] * transform[2][1])
        - transform[0][1] * (transform[1][0] * transform[2][2] - transform[1][2] * transform[2][0])
        + transform[0][2] * (transform[1][0] * transform[2][1] - transform[1][1] * transform[2][0]);
    if transform[3] != [0.0, 0.0, 0.0, 1.0]
        || transform.iter().flatten().any(|value| !value.is_finite())
        || !det.is_finite()
        || det == 0.0
    {
        return Err(GeometryFailure::new(
            "source_transform",
            "Expected a finite affine 4x4 source matrix.",
            2,
        ));
    }
    let updated = json!({
        "id":identifier,"parent":candidate["id"],"parent_mesh":candidate["mesh"],
        "mesh":artifact_value(&out.join("patched.stl"))?,
        "source_matrix":multiply(transform, original),
        "primitive_patch":{"report":artifact_value(&report_path)?,"dependencies":dependencies}
    });
    inspect(&updated, height, directory)
}

fn text_request(request: &Value) -> Result<(), GeometryFailure> {
    let required = [
        "schema",
        "content",
        "geometry_sha256",
        "selection",
        "font",
        "font_license",
        "size_mm",
        "stroke_offset_mm",
        "relief_mm",
        "overlap_mm",
        "text_voxel_mm",
        "frame",
    ];
    let valid = request
        .as_object()
        .is_some_and(|m| m.len() == required.len() && required.iter().all(|k| m.contains_key(*k)));
    if !valid || request["schema"] != "3dp/text-relief/1" {
        return Err(GeometryFailure::new(
            "text_schema",
            "Expected exact 3dp/text-relief/1 fields.",
            2,
        ));
    }
    let content = request["content"].as_str().unwrap_or("");
    if !(1..=128).contains(&content.chars().count())
        || content.trim().is_empty()
        || Regex::new(r"\p{C}").unwrap().is_match(content)
    {
        return Err(GeometryFailure::new(
            "text_content",
            "Use 1–128 visible UTF-8 characters on one line.",
            2,
        ));
    }
    for key in ["size_mm", "relief_mm", "overlap_mm", "stroke_offset_mm"] {
        let value = request[key].as_f64().filter(|v| v.is_finite());
        if value.is_none_or(|v| v < 0.0 || v > 200.0 || (key != "stroke_offset_mm" && v == 0.0)) {
            return Err(GeometryFailure::new(
                "text_dimension",
                format!("Invalid physical text dimension: {key}"),
                2,
            ));
        }
    }
    let pitch = request["text_voxel_mm"].as_f64();
    if pitch.is_none_or(|v| !(0.02..=0.1).contains(&v)) {
        return Err(GeometryFailure::new(
            "text_resolution",
            "Text-only voxel pitch must be 0.02–0.1 mm.",
            2,
        ));
    }
    if request["stroke_offset_mm"].as_f64().unwrap()
        >= (request["relief_mm"].as_f64().unwrap() + request["overlap_mm"].as_f64().unwrap()) / 2.0
    {
        return Err(GeometryFailure::new(
            "text_stroke",
            "Rounded stroke radius must be less than half the total relief/overlap depth.",
            2,
        ));
    }
    for key in ["font", "font_license", "selection"] {
        let item: Artifact = serde_json::from_value(request[key].clone()).map_err(|_| {
            GeometryFailure::new(
                "invalid_artifact",
                format!("{key} must be an exact path/SHA artifact"),
                2,
            )
        })?;
        verify(&item).map_err(|_| {
            GeometryFailure::new(
                "artifact_changed",
                format!("Artifact changed or disappeared: {}", item.path.display()),
                5,
            )
        })?;
        if key == "font"
            && item
                .path
                .metadata()
                .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?
                .len()
                > 32 * 1024 * 1024
        {
            return Err(GeometryFailure::new("text_font", "Font exceeds 32 MiB.", 2));
        }
    }
    let frame = matrix(&request["frame"], "frame").map_err(|_| {
        GeometryFailure::new(
            "text_frame",
            "Placement requires a finite rigid 4×4 millimetre frame.",
            2,
        )
    })?;
    if frame.iter().flatten().any(|v| !v.is_finite()) {
        return Err(GeometryFailure::new(
            "text_frame",
            "Placement requires a finite rigid 4×4 millimetre frame.",
            2,
        ));
    }
    if frame[3] != [0.0, 0.0, 0.0, 1.0] {
        return Err(GeometryFailure::new(
            "text_frame",
            "Frame must be affine.",
            2,
        ));
    }
    let cols = [
        [frame[0][0], frame[1][0], frame[2][0]],
        [frame[0][1], frame[1][1], frame[2][1]],
        [frame[0][2], frame[1][2], frame[2][2]],
    ];
    for i in 0..3 {
        for j in 0..3 {
            let dot = (0..3).map(|k| cols[i][k] * cols[j][k]).sum::<f64>();
            if (dot - f64::from(i == j)).abs() > 1e-5 {
                return Err(GeometryFailure::new(
                    "text_frame",
                    "Frame axes must be orthonormal; scale is specified separately.",
                    2,
                ));
            }
        }
    }
    let [a, b, c] = cols;
    let determinant = a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
        + a[2] * (b[0] * c[1] - b[1] * c[0]);
    if determinant < 0.0 {
        return Err(GeometryFailure::new(
            "text_frame",
            "Reflected lettering frame is not supported.",
            2,
        ));
    }
    Ok(())
}

pub fn text_relief(
    candidate: &Value,
    height: f64,
    directory: &Path,
    identifier: &str,
    request_path: &Path,
) -> Result<Value, GeometryFailure> {
    let request = read_json(request_path)?;
    text_request(&request)?;
    if request["geometry_sha256"] != candidate["mesh"]["sha256"] {
        return Err(GeometryFailure::new(
            "text_geometry",
            "Text request/selection belongs to different geometry.",
            5,
        ));
    }
    let root = root()?;
    let source = source_path(candidate)?;
    let implementation = [
        "kernel/blender/text_relief.py",
        "kernel/shared/text.py",
        "kernel/shared/evidence.py",
        "kernel/blender/select_region.py",
        "kernel/blender/solidify.py",
    ]
    .iter()
    .map(|name| artifact_value(&root.join(name)))
    .collect::<Result<Vec<_>, _>>()?;
    let dependencies = jobs::bind(
        &json!({"candidate":candidate["mesh"],"request":artifact_value(request_path)?,"font":request["font"],"license":request["font_license"],"selection":request["selection"],"implementation":implementation}),
    )?;
    let copied = directory.join("text-request.json");
    write_json(&copied, &request)
        .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?;
    let coverage = directory.join("font-coverage.json");
    let command = vec![
        "env".to_owned(),
        format!("PYTHONPATH={}", root.display()),
        engine_path("interpreters", "mesh", &root)?
            .display()
            .to_string(),
        "-m".to_owned(),
        "kernel.shared.text".to_owned(),
        "--request".to_owned(),
        copied.display().to_string(),
        "--output".to_owned(),
        coverage.display().to_string(),
    ];
    let record = engine::run_engine(&command, directory, "font-coverage", 30, 1.0)?;
    engine::require_engine(&record, &[0])?;
    let out = directory.join("text");
    let command = blender(
        "kernel/blender/text_relief.py",
        &[
            "--source".to_owned(),
            source.display().to_string(),
            "--request".to_owned(),
            copied.display().to_string(),
            "--coverage".to_owned(),
            coverage.display().to_string(),
            "--output".to_owned(),
            out.display().to_string(),
        ],
        &root,
    )?;
    let record = engine::run_engine(&command, directory, "text-relief", 180, 8.0)?;
    engine::require_engine(&record, &[0])?;
    jobs::verify_dependencies(&dependencies)?;
    let updated = json!({"id":identifier,"parent":candidate["id"],"parent_mesh":candidate["mesh"],"mesh":artifact_value(&out.join("prepared.stl"))?,"source_matrix":candidate["source_matrix"],"text_source":{"report":artifact_value(&out.join("text.json"))?,"editable":artifact_value(&out.join("editable.blend"))?,"dependencies":dependencies}});
    inspect(&updated, height, directory)
}

#[derive(Clone, Debug)]
pub struct ColoursOptions {
    pub reclassify: bool,
    pub source_variant: Option<String>,
    pub colour_source: Option<PathBuf>,
    pub source_map: Option<PathBuf>,
    pub palette: Option<String>,
    pub base_colour: Option<String>,
    pub assign: Option<String>,
    pub to: Option<String>,
    pub bounds: Option<[f64; 6]>,
    pub from_colour: Option<String>,
    pub clear_edits: bool,
}

fn checked_affine(value: &Value, label: &str) -> Result<Value, GeometryFailure> {
    let rows = matrix(value, label).map_err(|_| {
        GeometryFailure::new(
            "source_transform",
            format!("Expected a finite affine 4×4 source matrix: {label}"),
            2,
        )
    })?;
    if rows.iter().flatten().any(|v| !v.is_finite()) || rows[3] != [0.0, 0.0, 0.0, 1.0] {
        return Err(GeometryFailure::new(
            "source_transform",
            format!("Expected a finite affine 4×4 source matrix: {label}"),
            2,
        ));
    }
    let a = rows[0];
    let b = rows[1];
    let c = rows[2];
    let det = a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
        + a[2] * (b[0] * c[1] - b[1] * c[0]);
    if !det.is_finite() || det == 0.0 {
        return Err(GeometryFailure::new(
            "source_transform",
            format!("Singular source matrix: {label}"),
            2,
        ));
    }
    Ok(value.clone())
}

fn checked_artifact(item: &Value) -> Result<PathBuf, GeometryFailure> {
    let artifact: Artifact = serde_json::from_value(item.clone()).map_err(|_| {
        GeometryFailure::new("artifact_schema", "Expected path and SHA-256 artifact.", 2)
    })?;
    verify(&artifact).map_err(|_| {
        GeometryFailure::new(
            "artifact_changed",
            format!(
                "Artifact changed or disappeared: {}",
                artifact.path.display()
            ),
            5,
        )
    })
}

fn colour_source(
    spec: &Value,
    candidate: &Value,
    variant: Option<&str>,
    override_path: Option<&Path>,
    mapping: Option<&Path>,
) -> Result<(Value, Value, Value), GeometryFailure> {
    if variant.is_some() && (override_path.is_some() || mapping.is_some()) {
        return Err(GeometryFailure::new(
            "colour_source_arguments",
            "A registered variant cannot also specify a custom source or map.",
            2,
        ));
    }
    if override_path.is_some() != mapping.is_some() {
        return Err(GeometryFailure::new(
            "colour_source_arguments",
            "A custom colour source requires its hash-bound --source-map.",
            2,
        ));
    }
    let mut selection = json!({"kind":"job_source"});
    let mut source = spec["colour_source"].clone();
    let mut transform = checked_affine(&candidate["source_matrix"], "source_matrix")?;
    if let Some(variant) = variant {
        if !["vertexcolour", "textured"].contains(&variant) || spec.get("generation").is_none() {
            return Err(GeometryFailure::new(
                "colour_variant",
                "Select vertexcolour or textured from a job with a generation manifest.",
                2,
            ));
        }
        let path = checked_artifact(&spec["generation"])?;
        let data = read_json(&path)?;
        if data["schema"] != "3dp/1"
            || data["command"] != "generate"
            || data["ok"] != true
            || data["view_frame"] != "print"
        {
            return Err(GeometryFailure::new(
                "colour_frame",
                "Generation geometry or declared print frame does not match this job.",
                5,
            ));
        }
        let outputs = data["outputs"].as_array().ok_or_else(|| {
            GeometryFailure::new(
                "generation_outputs",
                "Generation output list is missing.",
                2,
            )
        })?;
        let mut geometry = None;
        let mut selected = None;
        for item in outputs {
            let raw = item["path"].as_str().unwrap_or("");
            let file = Path::new(raw);
            let resolved = if file.is_absolute() {
                file.to_path_buf()
            } else {
                path.parent().unwrap().join(file)
            };
            let name = resolved.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let absolute = json!({"path":resolved,"sha256":item["sha256"]});
            if name.starts_with("geometry_") {
                geometry = Some(absolute.clone());
            }
            if name.starts_with(&format!("{variant}_")) {
                selected = Some(absolute);
            }
        }
        if geometry
            .as_ref()
            .is_none_or(|v| v["sha256"] != spec["source"]["sha256"])
            || selected.is_none()
        {
            return Err(GeometryFailure::new(
                "colour_frame",
                "Generation geometry or declared print frame does not match this job.",
                5,
            ));
        }
        source = selected.unwrap();
        selection =
            json!({"kind":"generation_variant","variant":variant,"generation":spec["generation"]});
    } else if let Some(override_path) = override_path {
        source = artifact_value(override_path)?;
        let map_path = mapping.unwrap();
        let map = read_json(map_path)?;
        if map["schema"] != "3dp/source-map/1"
            || map["frame"] != "blender-z-up"
            || map["source_sha256"] != source["sha256"]
            || map["geometry_sha256"] != candidate["mesh"]["sha256"]
        {
            return Err(GeometryFailure::new(
                "colour_mapping",
                "Source map must bind this source and target in Blender Z-up coordinates.",
                5,
            ));
        }
        transform = checked_affine(&map["matrix"], &map_path.display().to_string())?;
        selection = json!({"kind":"explicit_source_map","mapping":artifact_value(map_path)?});
    }
    let path = checked_artifact(&source)?;
    if !["glb", "stl"].contains(
        &path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
    ) {
        return Err(GeometryFailure::new(
            "colour_source_format",
            "Use a self-contained GLB or STL source supported by the colour kernel.",
            2,
        ));
    }
    Ok((source, transform, selection))
}

pub fn colours(
    spec: &Value,
    candidate: &Value,
    previous: Option<&Value>,
    directory: &Path,
    options: &ColoursOptions,
) -> Result<Value, GeometryFailure> {
    let root = root()?;
    let previous = if options.reclassify { None } else { previous };
    if previous.is_some_and(|p| p.get("region_operations").is_some_and(|v| !v.is_null())) {
        return Err(GeometryFailure::new(
            "named_regions",
            "Use 3dp regions to edit named regions, or --reclassify to explicitly rebuild labels.",
            2,
        ));
    }
    let alternate = options.source_variant.is_some()
        || options.colour_source.is_some()
        || options.source_map.is_some();
    let previous_palette = previous.and_then(|p| p["palette"].as_array()).map(|rows| {
        rows.iter()
            .filter_map(|p| Some(format!("{}:{}", p["name"].as_str()?, p["hex"].as_str()?)))
            .collect::<Vec<_>>()
            .join(",")
    });
    let selected_palette = options
        .palette
        .clone()
        .or_else(|| (!alternate).then_some(previous_palette.clone()).flatten())
        .or_else(|| spec["palette"].as_str().map(str::to_owned))
        .ok_or_else(|| GeometryFailure::new("invalid_palette", "No palette is available.", 2))?;
    let names = selected_palette
        .split(',')
        .map(|entry| entry.split(':').next().unwrap_or(""))
        .collect::<Vec<_>>();
    let valid = Regex::new(r"^[a-z][a-z0-9_-]*:#[0-9A-Fa-f]{6}$").unwrap();
    if !(1..=8).contains(&names.len())
        || selected_palette.split(',').any(|e| !valid.is_match(e))
        || names.iter().collect::<std::collections::HashSet<_>>().len() != names.len()
    {
        return Err(GeometryFailure::new(
            "invalid_palette",
            "Use 1–8 unique entries: name:#RRGGBB,name:#RRGGBB",
            2,
        ));
    }
    let reuse =
        previous.is_some() && previous_palette.as_deref() == Some(&selected_palette) && !alternate;
    let mut edits = if reuse && !options.clear_edits {
        previous.unwrap()["edits"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let base_colour = options.base_colour.clone().or_else(|| {
        (reuse)
            .then(|| previous.unwrap()["base_colour"].as_str().map(str::to_owned))
            .flatten()
    });
    if base_colour.as_deref().is_some_and(|c| !names.contains(&c)) {
        return Err(GeometryFailure::new(
            "invalid_base_colour",
            "--base-colour must name a palette entry.",
            2,
        ));
    }
    if options.assign.is_some()
        || options.to.is_some()
        || options.bounds.is_some()
        || options.from_colour.is_some()
    {
        if options.assign.is_none()
            || options.to.as_deref().is_none_or(|v| !names.contains(&v))
            || options.bounds.is_none()
            || options
                .from_colour
                .as_deref()
                .is_some_and(|v| !names.contains(&v))
        {
            return Err(GeometryFailure::new(
                "invalid_assignment",
                "Supply --assign NAME --to PALETTE_NAME --box six bounds; optional --from-colour PALETTE_NAME.",
                2,
            ));
        }
        let b = options.bounds.unwrap();
        if b.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
            || (0..3).any(|i| b[i] >= b[i + 3])
        {
            return Err(GeometryFailure::new(
                "invalid_box",
                "Use minX minY minZ maxX maxY maxZ, increasing within 0..1.",
                2,
            ));
        }
        let mut edit = json!({"name":options.assign,"filament":options.to,"box":[[b[0],b[1],b[2]],[b[3],b[4],b[5]]]});
        if let Some(from) = &options.from_colour {
            edit["from_filaments"] = json!([from]);
        }
        edits.push(edit);
    }
    let mut variant = options.source_variant.as_deref();
    let mut override_path = options.colour_source.as_deref();
    let mut mapping = options.source_map.as_deref();
    let previous_source;
    let previous_map;
    if let Some(prev) = previous.filter(|_| !alternate) {
        let selection = &prev["source_selection"];
        if selection["kind"] == "generation_variant" {
            variant = selection["variant"].as_str();
        } else if selection["kind"] == "explicit_source_map" {
            previous_source = PathBuf::from(prev["source"]["path"].as_str().unwrap_or(""));
            previous_map = PathBuf::from(prev["source_map"]["path"].as_str().unwrap_or(""));
            override_path = Some(&previous_source);
            mapping = Some(&previous_map);
        }
    }
    let (selected, transform, selection) =
        colour_source(spec, candidate, variant, override_path, mapping)?;
    let geometry = source_path(candidate)?;
    let selected_path = checked_artifact(&selected)?;
    let source = if variant.is_some() || override_path.is_some() {
        let target = directory.join(format!(
            "colour-source.{}",
            selected_path
                .extension()
                .unwrap()
                .to_string_lossy()
                .to_ascii_lowercase()
        ));
        fs::copy(&selected_path, &target)
            .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?;
        if artifact_value(&target)?["sha256"] != selected["sha256"] {
            return Err(GeometryFailure::new(
                "input_changed",
                "Colour source changed while copying.",
                5,
            ));
        }
        target
    } else {
        selected_path
    };
    let copied = if variant.is_some() || override_path.is_some() {
        artifact_value(&source)?
    } else {
        selected.clone()
    };
    let source_map = json!({"schema":"3dp/source-map/1","frame":"blender-z-up","source_sha256":selected["sha256"],"geometry_sha256":candidate["mesh"]["sha256"],"matrix":transform});
    let map_path = directory.join("source-map.json");
    write_json(&map_path, &source_map)
        .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?;
    let mut provenance = json!({"candidate_id":candidate["id"],"source":copied,"source_selection":selection,"source_map":artifact_value(&map_path)?,"palette_spec":selected_palette,"edits":edits,"base_colour":base_colour});
    let dependencies = jobs::bind(&status::colour_inputs(candidate, &provenance)?)?;
    let out = directory.join("regions");
    let mut args = vec![
        "--source".to_owned(),
        source.display().to_string(),
        "--geometry".to_owned(),
        geometry.display().to_string(),
        "--source-map".to_owned(),
        map_path.display().to_string(),
        "--palette".to_owned(),
        selected_palette.clone(),
        "--out-dir".to_owned(),
        out.display().to_string(),
    ];
    if let Some(base) = &base_colour {
        args.extend(["--base-colour".to_owned(), base.clone()]);
    }
    if let Some(variant) = variant {
        args.extend(["--expected-source-kind".to_owned(), variant.to_owned()]);
    }
    if !edits.is_empty() {
        let edit_path = directory.join("edits.json");
        write_json(&edit_path, &json!(edits))
            .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?;
        args.extend(["--edits".to_owned(), edit_path.display().to_string()]);
    }
    let command = blender("kernel/blender/regions.py", &args, &root)?;
    run(&command, directory, "colours")?;
    let report = read_json(&out.join("regions.json"))?;
    if report["source_sha256"] != selected["sha256"]
        || report["geometry_sha256"] != candidate["mesh"]["sha256"]
    {
        return Err(GeometryFailure::new(
            "colour_binding",
            "Colour result does not bind the selected source and target.",
            5,
        ));
    }
    if let Some(reason) = jobs::stale_reason(
        &dependencies,
        &status::colour_inputs(candidate, &provenance)?,
    ) {
        return Err(GeometryFailure::new("colour_inputs_changed", reason, 5));
    }
    provenance["mesh_sha256"] = candidate["mesh"]["sha256"].clone();
    provenance["palette"] = report["palette"].clone();
    provenance["blend"] = artifact_value(&out.join("regions.blend"))?;
    provenance["glb"] = artifact_value(&out.join("regions.glb"))?;
    provenance["report"] = artifact_value(&out.join("regions.json"))?;
    provenance["source_kind"] = report["source_colour_kind"].clone();
    provenance["appearance_review"] = json!("unreviewed");
    provenance["region_registry"] = report["region_registry"].clone();
    provenance["filament_names"] = report["filament_names"].clone();
    provenance["dependencies"] = jobs::bind(&status::colour_inputs(candidate, &provenance)?)?;
    Ok(provenance)
}

pub fn edit_regions(
    spec: &Value,
    candidate: &Value,
    previous: &Value,
    directory: &Path,
    operations_file: &Path,
    import_legacy: bool,
) -> Result<Value, GeometryFailure> {
    let root = root()?;
    let operations = read_json(operations_file)?;
    if operations
        .as_object()
        .is_none_or(|m| m.len() != 2 || !m.contains_key("schema") || !m.contains_key("operations"))
        || operations["schema"] != "3dp/region-operations/1"
    {
        return Err(GeometryFailure::new(
            "region_operations",
            "Expected 3dp/region-operations/1 with operations list.",
            2,
        ));
    }
    let list = operations["operations"]
        .as_array()
        .filter(|a| (1..=256).contains(&a.len()) && a.iter().all(Value::is_object))
        .ok_or_else(|| {
            GeometryFailure::new(
                "region_operations",
                "Use 1–256 region operation objects.",
                2,
            )
        })?;
    let mut selections = previous["region_selections"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for operation in list {
        let Some(selection) = operation.get("selection") else {
            continue;
        };
        let path = checked_artifact(selection)?;
        let selected = read_json(&path)?;
        if selected["schema"] != "3dp/selection/1"
            || selected["geometry_sha256"] != candidate["mesh"]["sha256"]
        {
            return Err(GeometryFailure::new(
                "region_selection",
                "Selection belongs to different geometry.",
                5,
            ));
        }
        let item = json!({"report":selection,"inputs":selected["inputs"],"triangles":selected["triangles"],"preview":selected["preview"]});
        jobs::verify_dependencies(&item)?;
        if !selections.contains(&item) {
            selections.push(item);
        }
    }
    if !import_legacy && let Some(reason) = status::colours_stale(candidate, previous)? {
        return Err(GeometryFailure::new("stale_colours", reason, 5));
    }
    let report_path = checked_artifact(&previous["report"])?;
    let report = read_json(&report_path)?;
    if report["geometry_sha256"] != candidate["mesh"]["sha256"] {
        return Err(GeometryFailure::new(
            "region_geometry",
            "Saved regions belong to different geometry; rebuild or validate a transfer.",
            5,
        ));
    }
    checked_artifact(&candidate["mesh"])?;
    let blend = checked_artifact(&previous["blend"])?;
    let operation_path = directory.join("region-operations.json");
    write_json(&operation_path, &operations)
        .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?;
    let mapping = if previous.get("source_map").is_some_and(|v| !v.is_null()) {
        previous["source_map"].clone()
    } else {
        if report.get("source_map").is_none() {
            return Err(GeometryFailure::new(
                "region_mapping",
                "Legacy regions lack a source transform; reclassify explicitly.",
                5,
            ));
        }
        let path = directory.join("source-map.json");
        write_json(&path, &report["source_map"])
            .map_err(|e| GeometryFailure::new("os_error", e.to_string(), 2))?;
        artifact_value(&path)?
    };
    let palette = previous["palette"].as_array().ok_or_else(|| {
        GeometryFailure::new("invalid_colours", "Previous colour palette is missing.", 2)
    })?;
    let palette_spec = palette
        .iter()
        .map(|p| {
            format!(
                "{}:{}",
                p["name"].as_str().unwrap_or(""),
                p["hex"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let mut provenance = json!({"candidate_id":candidate["id"],"source":previous.get("source").unwrap_or(&spec["colour_source"]),"source_selection":previous.get("source_selection").cloned().unwrap_or(json!({"kind":"job_source"})),"source_map":mapping,"palette_spec":palette_spec,"edits":previous.get("edits").cloned().unwrap_or(json!([])),"base_colour":previous.get("base_colour"),"region_operations":artifact_value(&operation_path)?,"region_selections":selections,"parent_colours":{"blend":previous["blend"],"report":previous["report"]},"region_registry":previous.get("region_registry")});
    let dependencies = jobs::bind(&status::colour_inputs(candidate, &provenance)?)?;
    let out = directory.join("regions");
    let mut args = vec![
        "--input-blend".to_owned(),
        blend.display().to_string(),
        "--previous-report".to_owned(),
        report_path.display().to_string(),
        "--region-ops".to_owned(),
        operation_path.display().to_string(),
        "--out-dir".to_owned(),
        out.display().to_string(),
    ];
    if import_legacy {
        args.push("--import-legacy".to_owned());
    }
    let command = blender("kernel/blender/regions.py", &args, &root)?;
    run(&command, directory, "edit-regions")?;
    let result = read_json(&out.join("regions.json"))?;
    if let Some(reason) = jobs::stale_reason(
        &dependencies,
        &status::colour_inputs(candidate, &provenance)?,
    ) {
        return Err(GeometryFailure::new("region_inputs_changed", reason, 5));
    }
    provenance["region_registry"] = result["region_registry"].clone();
    provenance["palette_spec"] = json!(
        result["palette"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .map(|p| format!(
                "{}:{}",
                p["name"].as_str().unwrap_or(""),
                p["hex"].as_str().unwrap_or("")
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    provenance["mesh_sha256"] = candidate["mesh"]["sha256"].clone();
    provenance["palette"] = result["palette"].clone();
    provenance["filament_names"] = result["filament_names"].clone();
    provenance["blend"] = artifact_value(&out.join("regions.blend"))?;
    provenance["glb"] = artifact_value(&out.join("regions.glb"))?;
    provenance["report"] = artifact_value(&out.join("regions.json"))?;
    provenance["dependencies"] = jobs::bind(&status::colour_inputs(candidate, &provenance)?)?;
    provenance["appearance_review"] = json!("unreviewed");
    provenance["classification_ran"] = json!(false);
    Ok(provenance)
}

pub fn select_region(
    candidate: &Value,
    directory: &Path,
    request_path: &Path,
) -> Result<Value, GeometryFailure> {
    let root = root()?;
    let source = source_path(candidate)?;
    let request_path = request_path
        .canonicalize()
        .map_err(|error| GeometryFailure::new("missing_file", error.to_string(), 2))?;
    let request = read_json(&request_path)?;
    if request["schema"] != "3dp/selection-request/1" {
        return Err(GeometryFailure::new(
            "invalid_selection",
            "Expected 3dp/selection-request/1.",
            2,
        ));
    }
    if request["geometry_sha256"] != candidate["mesh"]["sha256"] {
        return Err(GeometryFailure::new(
            "stale_selection",
            "Selection request belongs to different geometry.",
            5,
        ));
    }
    let mut assets = Map::new();
    for key in ["camera", "render", "mask"] {
        if let Some(value) = request.get(key) {
            let item: Artifact = serde_json::from_value(value.clone())
                .map_err(|error| GeometryFailure::new("invalid_artifact", error.to_string(), 2))?;
            verify(&item).map_err(|_| {
                GeometryFailure::new("artifact_changed", format!("Selection {key} changed."), 5)
            })?;
            assets.insert(key.to_owned(), value.clone());
        }
    }
    let dependencies = jobs::bind(&json!({
        "candidate_id":candidate["id"],"geometry":candidate["mesh"],
        "request":artifact_value(&request_path)?,"assets":assets,
        "implementation":[
            artifact_value(&root.join("kernel/blender/select_region.py"))?,
            artifact_value(&root.join("kernel/blender/render-views.py"))?
        ]
    }))?;
    let copied = directory.join("selection-request.json");
    write_json(&copied, &request)
        .map_err(|error| GeometryFailure::new("os_error", error.to_string(), 2))?;
    let out = directory.join("selection");
    let command = blender(
        "kernel/blender/select_region.py",
        &[
            "--source".to_owned(),
            source.display().to_string(),
            "--request".to_owned(),
            copied.display().to_string(),
            "--output".to_owned(),
            out.display().to_string(),
        ],
        &root,
    )?;
    run(&command, directory, "select-region")?;
    jobs::verify_dependencies(&dependencies)?;
    let report_path = out.join("selection.json");
    let report = read_json(&report_path)?;
    if report["geometry_sha256"] != candidate["mesh"]["sha256"] {
        return Err(GeometryFailure::new(
            "selection_binding",
            "Selection output belongs to different geometry.",
            5,
        ));
    }
    let inputs = report["inputs"].as_object().ok_or_else(|| {
        GeometryFailure::new("invalid_engine_report", "Selection report lacks inputs.", 4)
    })?;
    for value in inputs
        .values()
        .chain([&report["triangles"], &report["preview"]])
    {
        let item: Artifact = serde_json::from_value(value.clone())
            .map_err(|error| GeometryFailure::new("invalid_engine_report", error.to_string(), 4))?;
        verify(&item).map_err(|_| {
            GeometryFailure::new("artifact_changed", "Selection artifact changed.", 5)
        })?;
    }
    Ok(json!({
        "candidate_id":candidate["id"],"geometry":candidate["mesh"],"name":report["name"],
        "report":artifact_value(&report_path)?,"triangles":report["triangles"],
        "preview":report["preview"],"selected_faces":report["selected_faces"],
        "dependencies":dependencies
    }))
}

pub fn repair(
    candidate: &Value,
    height: f64,
    directory: &Path,
    identifier: &str,
    policy: &RepairPolicy,
) -> Result<Value, GeometryFailure> {
    let inference = policy.interior == "winding" || policy.interior == "distance";
    if !matches!(policy.interior.as_str(), "surface" | "winding" | "distance")
        || (inference
            && (policy.dilation_mm != 0.0
                || policy.closing_steps != 0
                || policy.fill_enclosed
                || policy.remesh_mm.is_some()))
    {
        return Err(GeometryFailure::new(
            "invalid_repair_policy",
            "Winding inference requires zero dilation/closing and no cavity filling or final remesh.",
            2,
        ));
    }
    if !policy.floor_mm.is_finite()
        || policy.floor_mm < 0.0
        || policy.floor_mm >= height
        || !(0..=16).contains(&policy.closing_steps)
        || !matches!(policy.components.as_str(), "preserve" | "largest")
    {
        return Err(GeometryFailure::new(
            "invalid_repair_policy",
            "Floor must be below target height; closing steps 0..16; components preserve or largest.",
            2,
        ));
    }
    if policy.remesh_mm.is_some() && !policy.fill_enclosed {
        return Err(GeometryFailure::new(
            "invalid_repair_policy",
            "Final voxel reconstruction can fill cavities; --remesh-mm requires explicit --fill-enclosed.",
            2,
        ));
    }
    if !policy.dilation_mm.is_finite()
        || policy.dilation_mm < 0.0
        || !policy.smooth_mm.is_finite()
        || policy.smooth_mm < 0.0
        || !policy.pitch_mm.is_finite()
        || policy.pitch_mm <= 0.0
        || !policy.offset_mm.is_finite()
        || policy.offset_mm < 0.0
        || policy
            .remesh_mm
            .is_some_and(|value| !value.is_finite() || value <= 0.0)
    {
        return Err(GeometryFailure::new(
            "invalid_repair_policy",
            "Repair measurements must be finite and within their permitted ranges.",
            2,
        ));
    }
    let root = root()?;
    let source = source_path(candidate)?;
    let out = directory.join("repair");
    let mut command = vec![
        engine_path("interpreters", "mesh", &root)?
            .display()
            .to_string(),
        root.join("kernel/mesh/repair_surface.py")
            .display()
            .to_string(),
        "--source".to_owned(),
        source.display().to_string(),
        "--out-dir".to_owned(),
        out.display().to_string(),
        "--height-mm".to_owned(),
        format!("{height:?}"),
        "--pitch-mm".to_owned(),
        format!("{:?}", policy.pitch_mm),
        "--dilate-mm".to_owned(),
        format!("{:?}", policy.dilation_mm),
        "--smooth-mm".to_owned(),
        format!("{:?}", policy.smooth_mm),
        "--closing-steps".to_owned(),
        policy.closing_steps.to_string(),
        "--components".to_owned(),
        policy.components.clone(),
        "--interior".to_owned(),
        policy.interior.clone(),
        "--offset-mm".to_owned(),
        format!("{:?}", policy.offset_mm),
    ];
    if policy.fit_height {
        command.push("--fit-height".to_owned());
    }
    if policy.fill_enclosed {
        command.push("--fill-enclosed".to_owned());
    }
    if !policy.rescale_input {
        command.push("--preserve-coordinates".to_owned());
    }
    let execution = engine::run_engine(&command, directory, "repair", 180, 4.0)?;
    engine::require_engine(&execution, &[0, 1])?;
    let report_path = out.join("repair.json");
    if !report_path.is_file() {
        return Err(GeometryFailure::new(
            "engine_failed",
            format!(
                "Repair engine produced no report; inspect {}",
                execution["log"].as_str().unwrap_or("<missing log>")
            ),
            4,
        ));
    }
    let repaired = read_json(&report_path)?;
    if repaired["ok"] != true && policy.remesh_mm.is_none() {
        return Err(GeometryFailure::new(
            "open_repair",
            "Repair export is still open; it was preserved for inspection.",
            1,
        ));
    }
    let preparation_path = out.join("preparation.json");
    let mut args = vec![
        "--in".to_owned(),
        out.join("surface.stl").display().to_string(),
        "--out-stl".to_owned(),
        out.join("prepared.stl").display().to_string(),
        "--height-mm".to_owned(),
        format!("{height:?}"),
        "--target-faces".to_owned(),
        "1000000".to_owned(),
        "--floor-mm".to_owned(),
        format!("{:?}", policy.floor_mm),
        "--components".to_owned(),
        "preserve".to_owned(),
        "--preserve-coordinates".to_owned(),
        "--report".to_owned(),
        preparation_path.display().to_string(),
    ];
    if let Some(remesh) = policy.remesh_mm {
        args.extend([
            "--voxel-mm".to_owned(),
            format!("{remesh:?}"),
            "--fill-enclosed".to_owned(),
        ]);
    } else {
        args.push("--skip-remesh".to_owned());
    }
    let command = blender("kernel/blender/solidify.py", &args, &root)?;
    let execution = engine::run_engine(&command, directory, "prepare", 180, 4.0)?;
    engine::require_engine(&execution, &[0, 1])?;
    if !preparation_path.is_file() {
        return Err(GeometryFailure::new(
            "engine_failed",
            format!(
                "Preparation engine produced no report; inspect {}",
                execution["log"].as_str().unwrap_or("<missing log>")
            ),
            4,
        ));
    }
    let prepared = read_json(&preparation_path)?;
    let transform = matrix(&affine(&prepared["source_transform"])?, "source_transform")?;
    let repair_transform = matrix(&repaired["source_to_stl_matrix"], "source_to_stl_matrix")?;
    let original_transform = matrix(&candidate["source_matrix"], "source_matrix")?;
    let output_transform = multiply(transform, multiply(repair_transform, original_transform));
    let edited = json!({
        "id":identifier,
        "mesh":artifact_value(&out.join("prepared.stl"))?,
        "source_matrix":output_transform,
        "parent":candidate["id"],
        "parent_mesh":candidate["mesh"],
        "repair_report":artifact_value(&report_path)?,
        "preparation":artifact_value(&preparation_path)?
    });
    inspect(&edited, height, directory)
}
