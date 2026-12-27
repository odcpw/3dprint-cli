//! Engineered Q2 slice recording through the two repository kernels.

use crate::{
    cost, docs_gcode, docs_slice, engine, evidence, foundation, machine::MachineContext, repository,
};
use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default)]
pub struct EngineeredSliceOptions {
    pub project: Option<PathBuf>,
    pub model: Option<PathBuf>,
    pub label: Option<String>,
    pub route: Option<String>,
    pub config: Option<String>,
    pub process: Option<String>,
    pub filaments: Option<String>,
    pub machine: Option<String>,
    pub filament_ids: Option<String>,
    pub preserve_assembly: bool,
    pub override_instruction: Option<String>,
    pub verify_asset: bool,
    pub kernel_dir: Option<PathBuf>,
    pub validate_doc: Option<PathBuf>,
    pub argv: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct EngineeredSliceFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub gate: Option<String>,
    pub attempt_directory: Option<PathBuf>,
    pub hint: Option<String>,
}

impl EngineeredSliceFailure {
    fn new(code: &str, message: impl Into<String>, exit_code: i32) -> Box<Self> {
        Box::new(Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            gate: None,
            attempt_directory: None,
            hint: None,
        })
    }
    fn gate(code: &str, message: impl Into<String>) -> Box<Self> {
        let mut failure = Self::new(code, message, 1);
        failure.gate = Some(code.into());
        failure
    }
    fn at(mut self: Box<Self>, path: &Path) -> Box<Self> {
        self.attempt_directory = Some(path.to_path_buf());
        self
    }
}

type Result<T> = std::result::Result<T, Box<EngineeredSliceFailure>>;

fn invalid_raw(message: impl Into<String>) -> Box<EngineeredSliceFailure> {
    EngineeredSliceFailure::new("invalid_raw", message, 1)
}

fn numeric(value: &Value, field: &str) -> Result<f64> {
    let number = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .filter(|number: &f64| number.is_finite())
        .ok_or_else(|| invalid_raw(format!("{field} must be a finite number")))?;
    Ok(number)
}

fn field_number(value: &Value, field: &str) -> Result<f64> {
    numeric(value.get(field).unwrap_or(&Value::Null), field)
}

fn rounded(number: f64) -> Value {
    let number = (number * 1000.0).round_ties_even() / 1000.0;
    if number.fract() == 0.0 && number.abs() < i64::MAX as f64 {
        json!(number as i64)
    } else {
        json!(number)
    }
}

fn seconds(number: f64) -> Value {
    json!((number + 0.5).floor() as i64)
}

fn bbox_from_array(value: &Value) -> Result<Vec<Value>> {
    let axes = value
        .as_array()
        .filter(|axes| axes.len() == 3)
        .ok_or_else(|| invalid_raw("bbox_mm must be a [dx, dy, dz] array"))?;
    axes.iter()
        .map(|axis| numeric(axis, "bbox axis").map(rounded))
        .collect()
}

pub fn normalize_prusa(raw: &Value) -> Result<Value> {
    if !raw.is_object() {
        return Err(invalid_raw("PrusaSlicer summary.json is not an object"));
    }
    let grams = field_number(raw, "filament_g")?;
    let time = field_number(raw, "print_time_s")?;
    let height = field_number(raw, "layer_height")?;
    let bbox = bbox_from_array(&raw["bbox_mm"])?;
    Ok(
        json!({"grams":rounded(grams),"time_s":seconds(time),"time_basis":"model_only",
        "layer_height":rounded(height),"bbox_mm":bbox,
        "filaments":[{"id":1,"used_g":rounded(grams)}],"filament_changes":0,
        "switching_analysis":null,"triangles":raw.get("triangles"),
        "warning":raw.get("warning").cloned().unwrap_or(json!(""))}),
    )
}

fn qidi_bbox(objects: &[Value]) -> Result<Vec<Value>> {
    let mut result = Vec::with_capacity(3);
    for (origin, extent) in [("x", "width"), ("y", "depth"), ("z", "height")] {
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        for object in objects {
            let box_value = &object["bbox"];
            let start = if box_value.get(origin).is_some() {
                field_number(box_value, origin)?
            } else {
                0.0
            };
            let length = field_number(box_value, extent)?;
            low = low.min(start);
            high = high.max(start + length);
        }
        result.push(rounded(high - low));
    }
    Ok(result)
}

pub fn normalize_qidi(raw: &Value, source_bbox: Option<&Value>) -> Result<Value> {
    let plates = raw["sliced_plates"]
        .as_array()
        .filter(|plates| !plates.is_empty())
        .ok_or_else(|| invalid_raw("QIDI result.json has no sliced_plates"))?;
    let plate = &plates[0];
    let filaments = plate["filaments"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or_else(|| invalid_raw("QIDI result.json plate has no filaments"))?;
    let objects = plate["objects"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let bbox = if objects.is_empty() {
        bbox_from_array(source_bbox.unwrap_or(&Value::Null))?
    } else {
        qidi_bbox(objects)?
    };
    let mut grams = 0.0;
    let mut used = Vec::new();
    for entry in filaments {
        let weight = field_number(entry, "total_used_g")?;
        grams += weight;
        used.push(json!({"id":entry["id"],"used_g":rounded(weight)}));
    }
    let mut switching = cost::analyse_qidi(raw).map_err(invalid_raw)?;
    cost::round_public(&mut switching).map_err(invalid_raw)?;
    Ok(
        json!({"grams":rounded(grams),"time_s":seconds(field_number(plate,"total_predication")?),
        "time_basis":"total_estimated","layer_height":rounded(field_number(raw,"layer_height")?),
        "bbox_mm":bbox,"filaments":used,"filament_changes":plate["filament_change_times"],
        "switching_analysis":switching,"triangles":plate.get("triangle_count"),
        "warning":plate.get("warning_message").cloned().unwrap_or(json!(""))}),
    )
}

fn box_materials(filaments: &[String]) -> Result<Vec<String>> {
    let forbidden = Regex::new(r"(?i)(?:^|[^a-z0-9])(?:glow|silk|tpu|tpe|pva)(?:$|[^a-z0-9])|(?:^|[^a-z0-9])[a-z0-9]+-(?:cf|gf)(?:$|[^a-z0-9])").unwrap();
    filaments
        .iter()
        .map(|filament| {
            let mut material = Path::new(filament)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if let Some(tail) = material.strip_prefix("filament-") {
                material = tail.to_owned();
            }
            if forbidden.is_match(&material) {
                Err(EngineeredSliceFailure::new(
                    "material_refused_in_box",
                    format!("{filament} is on QIDI's do-not-use-in-the-Box list"),
                    2,
                ))
            } else {
                Ok(material)
            }
        })
        .collect()
}

fn box_mapping(filaments: &[String]) -> Result<Vec<Value>> {
    if filaments.len() > 16 {
        return Err(EngineeredSliceFailure::new(
            "too_many_filaments",
            "More than 16 Box slots were requested",
            2,
        ));
    }
    Ok(box_materials(filaments)?
        .into_iter()
        .enumerate()
        .map(|(index, material)| {
            json!({"filament_index":index+1,"tool":index,"slot":format!("slot{index}"),
            "variable":format!("value_t{index}"),"material":material})
        })
        .collect())
}

fn io_failure(code: &str, error: impl std::fmt::Display) -> Box<EngineeredSliceFailure> {
    EngineeredSliceFailure::new(code, error.to_string(), 4)
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).map_err(|error| io_failure("missing_raw", error))?;
    serde_json::from_str(&text).map_err(|error| invalid_raw(format!("{}: {error}", path.display())))
}

fn next_attempt(print_dir: &Path, label: &str) -> Result<PathBuf> {
    let mut max = 0_u32;
    if print_dir.is_dir() {
        for entry in
            fs::read_dir(print_dir).map_err(|error| io_failure("read_attempts_failed", error))?
        {
            let entry = entry.map_err(|error| io_failure("read_attempts_failed", error))?;
            if !entry
                .file_type()
                .map_err(|error| io_failure("read_attempts_failed", error))?
                .is_dir()
            {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some((prefix, _)) = name.split_once('-')
                && prefix.len() == 4
                && prefix.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(number) = prefix.parse::<u32>()
            {
                max = max.max(number);
            }
        }
    }
    Ok(print_dir.join(format!("{:04}-{label}", max + 1)))
}

fn source_probe(model: &Path, kernel_dir: &Path) -> Result<Value> {
    let helper = kernel_dir.join("gcode-summary");
    let output = Command::new(&helper)
        .arg("--mesh")
        .arg(model)
        .output()
        .map_err(|error| {
            EngineeredSliceFailure::new(
                "summary_unavailable",
                format!("{}: {error}", helper.display()),
                3,
            )
        })?;
    if !output.status.success() {
        return Err(EngineeredSliceFailure::new(
            "mesh_probe_failed",
            format!(
                "{} could not inspect {}: {}",
                helper.display(),
                model.display(),
                String::from_utf8_lossy(&output.stderr)
            ),
            4,
        ));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| invalid_raw(format!("mesh probe JSON: {error}")))?;
    bbox_from_array(&value["bbox_mm"])?;
    if !value["painted_triangles"].is_number() {
        return Err(invalid_raw("mesh probe lacks painted_triangles"));
    }
    Ok(value)
}

fn fits(bbox: &Value) -> bool {
    bbox.as_array().is_some_and(|axes| {
        axes.len() == 3
            && axes
                .iter()
                .zip([270.0, 270.0, 256.0])
                .all(|(axis, limit)| axis.as_f64().is_some_and(|size| size <= limit + 1e-6))
    })
}

fn has_print_end(gcode: &Path) -> Result<bool> {
    let file = fs::File::open(gcode).map_err(|error| io_failure("missing_artifact", error))?;
    let pattern = Regex::new(r"(?i)^\s*PRINT_END\b").unwrap();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| io_failure("parse_failed", error))?;
        if pattern.is_match(line.split(';').next().unwrap_or("")) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn slicer_version(gcode: &Path) -> Option<String> {
    let file = fs::File::open(gcode).ok()?;
    let prusa = Regex::new(r";\s*generated by\s+(.+?)\s+on\s").unwrap();
    let qidi = Regex::new(r";\s*(QIDIStudio\s+[0-9][0-9.]*)\s*$").unwrap();
    for line in BufReader::new(file).lines().take(40).flatten() {
        for pattern in [&prusa, &qidi] {
            if let Some(found) = pattern.captures(line.trim()) {
                return Some(found[1].trim().chars().take(100).collect());
            }
        }
    }
    None
}

fn sha_entries(directory: &Path) -> Vec<(String, String)> {
    fs::read_to_string(directory.join("SHA256SUMS"))
        .ok()
        .map(|text| {
            text.lines()
                .filter_map(|line| {
                    let mut parts = line.split_whitespace();
                    let sha = parts.next()?;
                    let name = parts.next()?.trim_start_matches('*');
                    (sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
                        .then(|| (name.to_owned(), sha.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn provenance(
    route: &str,
    path: &Path,
    verify_asset: bool,
    version: Option<&str>,
) -> Result<Value> {
    let sha = evidence::digest(path).map_err(|error| io_failure("provenance_missing", error))?;
    let mut info = json!({"slicer_path":path,"slicer_sha256":sha,
        "slicer_asset_sha256":null,"slicer_asset":null,"binds_field":"slicer_sha256",
        "slicer_bundle_binds":null});
    if route == "prusa" {
        info["slicer_bundle_binds"] = json!(
            format!(
                "{} ({}the binary the PrusaSlicer route actually ran)",
                path.display(),
                version
                    .map(|value| format!("{value}, "))
                    .unwrap_or_default()
            )
            .chars()
            .take(300)
            .collect::<String>()
        );
    } else {
        let source = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let entries = sha_entries(&source);
        let asset = entries
            .iter()
            .find(|(name, _)| name.to_lowercase().contains("appimage"))
            .or(entries.first());
        if let Some((name, asset_sha)) = asset {
            let resolved = source.join(name);
            let checked = if verify_asset && resolved.is_file() {
                Some(
                    evidence::digest(&resolved)
                        .map_err(|error| io_failure("provenance_failed", error))?
                        == *asset_sha,
                )
            } else {
                None
            };
            info["slicer_asset_sha256"] = json!(asset_sha);
            info["slicer_asset"] = json!({"file":name,"sha256":asset_sha,
                "source":source.join("SHA256SUMS"),"resolved_path":resolved.is_file().then_some(resolved),
                "sha256_verified":checked});
        }
        let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if info["slicer_asset_sha256"] == info["slicer_sha256"] {
            info["binds_field"] = json!("slicer_asset_sha256");
            info["slicer_bundle_binds"] = json!(
                format!(
                    "{} (the AppImage named in SHA256SUMS; its digest is slicer_sha256)",
                    path.display()
                )
                .chars()
                .take(300)
                .collect::<String>()
            );
        } else {
            let tail = if let Some((name, asset_sha)) = asset {
                format!("; SHA256SUMS asset {name} is {asset_sha}")
            } else {
                "; no SHA256SUMS beside it".to_owned()
            };
            info["slicer_bundle_binds"] = json!(
                format!(
                    "{} ({size}-byte launcher, not the AppImage{tail})",
                    path.display()
                )
                .chars()
                .take(300)
                .collect::<String>()
            );
        }
    }
    Ok(info)
}

fn write(path: &Path, value: &Value) -> Result<()> {
    evidence::write_json(path, value).map_err(|error| io_failure("write_evidence_failed", error))
}

fn kernel_json(log: &str) -> Option<Value> {
    for (index, character) in log.char_indices() {
        if character != '{' {
            continue;
        }
        let mut stream = serde_json::Deserializer::from_str(&log[index..]).into_iter::<Value>();
        if let Some(Ok(value)) = stream.next()
            && value["schema"] == "3dp/1"
            && value.get("command").is_some()
        {
            return Some(value);
        }
    }
    None
}

fn required<'a, T>(value: &'a Option<T>, flag: &str) -> Result<&'a T> {
    value.as_ref().ok_or_else(|| {
        EngineeredSliceFailure::new(
            "invalid_arguments",
            format!("{flag} is required for the engineered route"),
            2,
        )
    })
}

pub fn run(options: &EngineeredSliceOptions) -> Result<Map<String, Value>> {
    let project = required(&options.project, "--project")?;
    let project = project.canonicalize().map_err(|_| {
        EngineeredSliceFailure::new(
            "invalid_arguments",
            format!("--project {} is not a directory", project.display()),
            2,
        )
    })?;
    if !project.is_dir() {
        return Err(EngineeredSliceFailure::new(
            "invalid_arguments",
            "--project must be a directory",
            2,
        ));
    }
    let label = required(&options.label, "--label")?;
    if !Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$")
        .unwrap()
        .is_match(label)
    {
        return Err(EngineeredSliceFailure::new(
            "invalid_arguments",
            format!("--label {label:?} must match [a-z0-9][a-z0-9_-]{{0,63}}"),
            2,
        ));
    }
    let route = required(&options.route, "--route")?;
    if route != "prusa" && route != "qidi" {
        return Err(EngineeredSliceFailure::new(
            "invalid_arguments",
            "--route must be prusa or qidi",
            2,
        ));
    }
    let model = required(&options.model, "--model")?;
    let model = if model.is_file() {
        model.clone()
    } else {
        project.join(model)
    };
    let model = model.canonicalize().map_err(|_| {
        EngineeredSliceFailure::new(
            "invalid_arguments",
            format!("--model {} does not exist", model.display()),
            2,
        )
    })?;
    if !model.is_file()
        || !matches!(
            model
                .extension()
                .and_then(|x| x.to_str())
                .map(str::to_lowercase)
                .as_deref(),
            Some("stl" | "3mf")
        )
    {
        return Err(EngineeredSliceFailure::new(
            "invalid_arguments",
            "--model must be an .stl or .3mf file",
            2,
        ));
    }
    if options.preserve_assembly
        && (route != "qidi"
            || !model
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("3mf")))
    {
        return Err(EngineeredSliceFailure::new(
            "invalid_arguments",
            "--preserve-assembly needs --route qidi and a 3MF model.",
            2,
        ));
    }
    let filaments: Vec<String> = options
        .filaments
        .as_deref()
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    let id_count = options
        .filament_ids
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|id| !id.trim().is_empty())
        .count();
    if route == "prusa" {
        if filaments.len() > 1 || id_count > 1 {
            return Err(EngineeredSliceFailure::new(
                "multi_filament_on_prusa_route",
                "A multi-filament job has no PrusaSlicer route; use --route qidi with a switcher machine profile",
                2,
            ));
        }
        if options.process.is_some()
            || options.filaments.is_some()
            || options.machine.is_some()
            || options.filament_ids.is_some()
        {
            return Err(EngineeredSliceFailure::new(
                "invalid_arguments",
                "QIDI flags belong to --route qidi; PrusaSlicer takes --config only",
                2,
            ));
        }
    } else {
        if options.config.is_some() {
            return Err(EngineeredSliceFailure::new(
                "invalid_arguments",
                "--config belongs to --route prusa",
                2,
            ));
        }
        required(&options.process, "--process")?;
        required(&options.filaments, "--filaments")?;
        if filaments.is_empty() {
            return Err(EngineeredSliceFailure::new(
                "invalid_arguments",
                "--filaments must name at least one profile",
                2,
            ));
        }
        if filaments.len() > 1 && options.machine.is_none() {
            return Err(EngineeredSliceFailure::new(
                "invalid_arguments",
                "Multi-filament jobs need --machine machine-q2-0.4-switcher.json",
                2,
            ));
        }
        if model
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("3mf"))
        {
            crate::qidi_kernel::preflight_multipart(&model, false).map_err(|error| {
                EngineeredSliceFailure::new(error.code, error.message, error.exit_code)
            })?;
        }
    }
    let root = repository::root()
        .map_err(|error| EngineeredSliceFailure::new(error.code, error.message, error.exit_code))?;
    let kernel_dir = options
        .kernel_dir
        .clone()
        .unwrap_or_else(|| root.join("kernel"));
    let probe = source_probe(&model, &kernel_dir)?;
    let painted = probe["painted_triangles"].as_i64().unwrap_or(0) > 0;
    let allow_paint = std::env::var("ALLOW_PAINTED_3MF").is_ok_and(|value| value == "1");
    if route == "prusa"
        && allow_paint
        && options
            .override_instruction
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
    {
        return Err(EngineeredSliceFailure::new(
            "override_unattributed",
            "Paint override needs --override-instruction with the author's instruction",
            2,
        ));
    }
    if route == "prusa" && painted && !allow_paint {
        return Err(EngineeredSliceFailure::gate(
            "painted_input",
            format!(
                "{} has painted triangles; PrusaSlicer would discard the paint",
                model.display()
            ),
        ));
    }
    if filaments.len() > 1 {
        box_materials(&filaments)?;
    }
    if probe["bbox_mm"].is_array() && !fits(&probe["bbox_mm"]) {
        return Err(EngineeredSliceFailure::gate(
            "bed_fit",
            format!(
                "source mesh {} exceeds Q2 build volume 270x270x256 mm",
                probe["bbox_mm"]
            ),
        ));
    }
    let print_dir = project.join("print");
    fs::create_dir_all(&print_dir).map_err(|error| io_failure("write_evidence_failed", error))?;
    let attempt_dir = next_attempt(&print_dir, label)?;
    run_attempt(
        options,
        &root,
        &project,
        &model,
        &kernel_dir,
        &attempt_dir,
        &filaments,
        &probe,
        painted && allow_paint,
    )
}

fn record_foundations(gcode: &Path, attempt_dir: &Path, record: &mut Value) -> Result<Value> {
    let root = repository::root()
        .map_err(|e| EngineeredSliceFailure::new(e.code, e.message, e.exit_code))?;
    let executable = std::env::current_exe()
        .map_err(|e| io_failure("missing_runtime", e))?;
    let report = foundation::audit(gcode, &executable, &root.join("profiles/thresholds-default.toml"))
        .map_err(|e| EngineeredSliceFailure::new("support_coverage", e, 4))?;
    let path = attempt_dir.join("support-coverage.json");
    write(&path, &report)?;
    record["support_coverage"] = json!(evidence::artifact(&path)
        .map_err(|e| io_failure("missing_artifact", e))?);
    Ok(foundation::gate_row(&report))
}

#[cfg(test)]
mod foundation_record_tests {
    use super::*;

    #[test]
    fn retained_foundation_report_binds_exact_paths_and_refuses_floating_starts() {
        let directory = std::env::temp_dir().join(format!("3dp-foundation-record-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        for (name, second_x, expected) in [("rooted", 0, true), ("floating", 10, false)] {
            let attempt = directory.join(name);
            fs::create_dir(&attempt).unwrap();
            let gcode = attempt.join("plate_1.gcode");
            fs::write(&gcode, format!(
                "G90\nM83\nT0\nG92 E0\n; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.2\nG1 X1 E0.1\n; CHANGE_LAYER\nG1 X{second_x} Z0.4\nG1 X{} E0.1\n", second_x + 1
            )).unwrap();
            let mut record = json!({});
            let gate = record_foundations(&gcode, &attempt, &mut record).unwrap();
            assert_eq!(gate["ok"], expected);
            let reference: evidence::Artifact = serde_json::from_value(record["support_coverage"].clone()).unwrap();
            let report_path = evidence::verify(&reference).unwrap();
            let report = read_json(&report_path).unwrap();
            assert_eq!(report["complete"], true);
            assert_eq!(report["unsupported_component_count"], if expected { 0 } else { 1 });
            assert!(crate::readiness::coverage_current(&report, &gcode).unwrap());
            fs::write(&gcode, "changed bytes").unwrap();
            assert!(!crate::readiness::coverage_current(&report, &gcode).unwrap());
        }
        fs::remove_dir_all(directory).unwrap();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_attempt(
    options: &EngineeredSliceOptions,
    root: &Path,
    project: &Path,
    model: &Path,
    kernel_dir: &Path,
    attempt_dir: &Path,
    filaments: &[String],
    probe: &Value,
    paint_overridden: bool,
) -> Result<Map<String, Value>> {
    let route = options.route.as_deref().unwrap();
    let script = kernel_dir.join(if route == "prusa" {
        "slice-q2-prusa.sh"
    } else {
        "slice-q2.sh"
    });
    if !script.is_file() {
        return Err(EngineeredSliceFailure::new(
            "missing_input",
            format!("kernel script not found: {}", script.display()),
            3,
        ));
    }
    let mut argv = vec![
        model.display().to_string(),
        attempt_dir.display().to_string(),
    ];
    let mut env = Map::new();
    let (variable, engine_name) = if route == "prusa" {
        ("PRUSA_SLICER", "prusa_slicer")
    } else {
        ("QIDI_STUDIO", "qidi_studio")
    };
    let exe = if let Some(path) = std::env::var_os(variable).filter(|s| !s.is_empty()) {
        PathBuf::from(path)
    } else {
        MachineContext::from_process(root)
            .resolve("engines", engine_name, None, true)
            .map_err(|e| {
                EngineeredSliceFailure::new(
                    e.code,
                    format!("{} {}", e.message, e.hint),
                    e.exit_code,
                )
            })?
            .ok_or_else(|| {
                EngineeredSliceFailure::new(
                    "environment_unavailable",
                    format!("Configure {engine_name}"),
                    3,
                )
            })?
    };
    env.insert(variable.into(), json!(exe));
    if route == "prusa" {
        // Prevent inherited kernel flags from overriding the reviewed INI.
        env.insert("PRUSA_ARGS".into(),json!(""));
    } else {
        if let Some(ids) = &options.filament_ids {
            env.insert("FILAMENT_IDS".into(), json!(ids));
        }
        if options.preserve_assembly {
            env.insert("ARRANGE".into(), json!("0"));
            env.insert("ENSURE_ON_BED".into(), json!("0"));
        }
    }
    for key in ["ALLOW_PAINTED_3MF"] {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_owned(), json!(value));
        }
    }
    eprintln!("[slice-record] {route} route -> {}", attempt_dir.display());
    let execution_dir = project.join("print/.kernel-runs");
    fs::create_dir_all(&execution_dir)
        .map_err(|error| io_failure("write_evidence_failed", error))?;
    let execution_name = format!(
        "{}-{}",
        attempt_dir.file_name().unwrap().to_string_lossy(),
        uuid::Uuid::new_v4().simple()
    );
    let staging = execution_dir.join(format!("{execution_name}-profiles"));
    let inputs = if route == "prusa" {
        vec![(
            "combined",
            options.config.as_deref().unwrap_or("prusa/q2-0.4-pla.ini"),
        )]
    } else {
        let mut rows = vec![
            (
                "machine",
                options.machine.as_deref().unwrap_or("machine-q2-0.4.json"),
            ),
            ("process", options.process.as_deref().unwrap()),
        ];
        rows.extend(filaments.iter().map(|f| ("filament", f.as_str())));
        rows
    };
    let (profiles, paths) = crate::slice_profiles::freeze(root, &staging, &inputs)
        .map_err(|e| EngineeredSliceFailure::new("invalid_input", e, 2))?;
    if route == "prusa" {
        argv.push(paths[0].clone());
    } else {
        env.insert("MACHINE".into(), json!(paths[0]));
        argv.push(paths[1].clone());
        argv.push(paths[2..].join(";"));
    }
    let mut execution_argv = vec!["/usr/bin/env".to_owned()];
    for (key, value) in &env {
        if let Some(value) = value.as_str() {
            execution_argv.push(format!("{key}={value}"));
        }
    }
    execution_argv.push(script.display().to_string());
    execution_argv.extend(argv.iter().cloned());
    let execution = engine::run_engine(&execution_argv, &execution_dir, &execution_name, 300, 4.0)
        .map_err(|error| {
            EngineeredSliceFailure::new(error.code, error.message, error.exit_code).at(attempt_dir)
        })?;
    let log_path = PathBuf::from(execution["log"].as_str().unwrap());
    let log =
        fs::read_to_string(&log_path).map_err(|error| io_failure("kernel_log_missing", error))?;
    eprint!("{log}");
    let kernel_envelope = kernel_json(&log);
    let kernel_code = execution["exit_code"].as_i64().unwrap_or(4) as i32;
    if attempt_dir.is_dir()
        && let Some(doc) = &kernel_envelope
    {
        write(&attempt_dir.join("kernel-envelope.json"), doc)?;
    }
    let created = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let model_artifact =
        evidence::artifact(model).map_err(|error| io_failure("missing_input", error))?;
    let mut record = json!({"schema":"3dp/1","command":"slice","ok":false,
        "created_utc":created,"route":if route=="prusa" {"prusaslicer"} else {"qidi_studio"},
        "project":project,"label":options.label,"attempt":attempt_dir.file_name().unwrap().to_string_lossy(),
        "model":model_artifact,
        "kernel":{"script":script,"argv":argv,"env":env,"exit_code":kernel_code,
            "execution":execution,"execution_record":evidence::artifact(&execution_dir.join(format!("{execution_name}-execution.json")))
                .map_err(|error|io_failure("kernel_log_missing",error))?,
            "execution_log":evidence::artifact(&log_path).map_err(|error|io_failure("kernel_log_missing",error))?},
        "recorder":{"argv":options.argv,"kernel_dir":kernel_dir,"validate_doc":options.validate_doc}});
    if attempt_dir.is_dir() && kernel_code != 5 {
        fs::rename(&staging, attempt_dir.join("profiles"))
            .map_err(|e| io_failure("write_evidence_failed", e))?;
        record["input_profiles"] = json!(profiles);
    }
    if paint_overridden {
        record["gate_overridden"] = json!(["painted_input"]);
        record["override_instruction"] =
            json!(options.override_instruction.as_deref().unwrap_or("").trim());
    }
    if kernel_code != 0 {
        let mut code = kernel_envelope
            .as_ref()
            .and_then(|doc| doc["errors"][0]["code"].as_str())
            .unwrap_or("kernel_failed")
            .to_owned();
        let mut message = kernel_envelope
            .as_ref()
            .and_then(|doc| doc["errors"][0]["message"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{} exited {kernel_code}", script.display()));
        let mut exit_code = if [1, 2, 3, 4, 5, 130].contains(&kernel_code) {
            kernel_code
        } else {
            4
        };
        if route == "qidi"
            && let Ok(result) = read_json(&attempt_dir.join("result.json"))
        {
            let known = match result["return_code"].as_i64() {
                Some(-50) => Some("empty_plate"),
                Some(-101) => Some("toolpath_conflict"),
                _ => None,
            };
            if let Some(known) = known {
                code = known.to_owned();
                exit_code = 1;
                message = result["error_string"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or(&message)
                    .trim()
                    .to_owned();
            }
        }
        let gate = [
            "painted_input",
            "bed_fit",
            "zero_filament",
            "preheat_before_start",
            "end_macro_missing",
            "box_mapping_declared",
            "provenance_recorded",
            "empty_plate",
            "toolpath_conflict",
        ]
        .contains(&code.as_str())
        .then_some(code.clone());
        record["failed_gate"] = json!(gate);
        record["kernel_error"] = json!({"code":code,"message":message});
        if attempt_dir.is_dir() {
            write(&attempt_dir.join("slice-record.json"), &record)?;
        }
        let hint = match code.as_str() {
            "empty_plate" => {
                "Check that every saved 3MF item is inside the Q2 bed; modelled supports need a shared --bed-centre and --preserve-assembly."
            }
            "toolpath_conflict" => {
                "Inspect both objects in the retained slicer.log; revise the geometry or placement, then slice a new attempt."
            }
            _ => "Read the retained slicer.log and slice-record.json, then start a new attempt.",
        };
        return Err(Box::new(EngineeredSliceFailure {
            code,
            message,
            exit_code,
            gate,
            attempt_directory: attempt_dir.is_dir().then(|| attempt_dir.to_path_buf()),
            hint: Some(hint.into()),
        }));
    }
    let result = finish_attempt(
        options,
        project,
        model,
        attempt_dir,
        filaments,
        probe,
        paint_overridden,
        &mut record,
    );
    if let Err(failure) = &result
        && attempt_dir.is_dir()
        && !attempt_dir.join("slice-record.json").exists()
    {
        record["kernel_error"] = json!({"code":failure.code,"message":failure.message});
        record["failed_gate"] = json!(failure.gate);
        let _ = write(&attempt_dir.join("slice-record.json"), &record);
    }
    result.map_err(|failure| failure.at(attempt_dir))
}

#[allow(clippy::too_many_arguments)]
fn finish_attempt(
    options: &EngineeredSliceOptions,
    project: &Path,
    model: &Path,
    attempt_dir: &Path,
    filaments: &[String],
    probe: &Value,
    paint_overridden: bool,
    record: &mut Value,
) -> Result<Map<String, Value>> {
    let route = options.route.as_deref().unwrap();
    let gcode = attempt_dir.join("plate_1.gcode");
    let mut raw = Map::new();
    let (common, plain_3mf) = if route == "prusa" {
        let old = attempt_dir.join("summary.json");
        let kept = attempt_dir.join("summary-prusa-raw.json");
        fs::rename(&old, &kept).map_err(|error| io_failure("missing_raw", error))?;
        let doc = read_json(&kept)?;
        raw.insert(
            "prusa_summary".into(),
            json!(evidence::artifact(&kept).map_err(|error| io_failure("missing_raw", error))?),
        );
        (normalize_prusa(&doc)?, false)
    } else {
        let path = attempt_dir.join("result.json");
        let doc = read_json(&path)?;
        let common = normalize_qidi(&doc, probe.get("bbox_mm"))?;
        raw.insert(
            "qidi_result".into(),
            json!(evidence::artifact(&path).map_err(|error| io_failure("missing_raw", error))?),
        );
        if let Ok(entries) = fs::read_dir(attempt_dir)
            && let Some(threemf) = entries
                .flatten()
                .map(|entry| entry.path())
                .find(|path| path.extension().is_some_and(|ext| ext == "3mf"))
        {
            raw.insert(
                "threemf".into(),
                json!(
                    evidence::artifact(&threemf)
                        .map_err(|error| io_failure("missing_artifact", error))?
                ),
            );
        }
        (
            common,
            doc["sliced_plates"][0]["objects"]
                .as_array()
                .is_none_or(Vec::is_empty),
        )
    };
    let log = attempt_dir.join("slicer.log");
    if log.is_file() {
        raw.insert(
            "slicer_log".into(),
            json!(evidence::artifact(&log).map_err(|error| io_failure("missing_artifact", error))?),
        );
    }
    if !gcode.is_file() {
        return Err(io_failure(
            "missing_artifact",
            format!("missing {}", gcode.display()),
        ));
    }
    let parsed =
        docs_gcode::parse_file(&gcode, 2000).map_err(|error| io_failure("parse_failed", error))?;
    let version = slicer_version(&gcode);
    let variable = if route == "prusa" {
        "PRUSA_SLICER"
    } else {
        "QIDI_STUDIO"
    };
    let executable = record["kernel"]["env"][variable]
        .as_str()
        .ok_or_else(|| io_failure("provenance_missing", "No engine path recorded at launch"))?;
    let provenance = provenance(
        route,
        Path::new(executable),
        options.verify_asset,
        version.as_deref(),
    )?;
    let diagnostics = foundation::slicer_warnings(&log, common["warning"].as_str().unwrap_or(""))
        .map_err(|error| io_failure("slicer_log_parse_failed", error))?;
    let support_warnings: Vec<String> = diagnostics["log_warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["support_related"] == true)
        .filter_map(|entry| entry["message"].as_str())
        .map(str::to_owned)
        .collect();
    let start = json!({"bed":parsed["bed_c"],"hotend":parsed["hotend_c"],"chamber":parsed["chamber_c"],
        "source":parsed["source"],"chamber_source":parsed["chamber_source"]});
    for (key, value) in common.as_object().unwrap() {
        record[key] = value.clone();
    }
    record["raw"] = json!(raw);
    for (key, value) in provenance.as_object().unwrap() {
        record[key] = value.clone();
    }
    record["slicer_version"] = json!(version);
    record["print_start"] = start.clone();
    record["slicer_diagnostics"] = diagnostics;
    if route == "prusa" {
        if let Some(config) = &options.config {
            record["config"] = json!(config);
        }
    } else {
        record["process"] = json!(options.process);
        record["filaments_requested"] = json!(filaments);
        if let Some(machine) = &options.machine {
            record["machine"] = json!(machine);
        }
        if let Some(ids) = &options.filament_ids {
            record["filament_ids"] = json!(ids);
        }
    }
    let multi = filaments.len() > 1
        || common["filaments"]
            .as_array()
            .is_some_and(|rows| rows.len() > 1);
    let inferred_filaments: Vec<String> = common["filaments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| format!("filament-{}", entry["id"]))
        .collect();
    let mapping = if multi {
        box_mapping(if filaments.is_empty() {
            &inferred_filaments
        } else {
            filaments
        })?
    } else {
        Vec::new()
    };
    if multi {
        record["box_mapping"] = json!(mapping);
    }
    let source_path = model
        .strip_prefix(project)
        .map(|tail| PathBuf::from("../..").join(tail))
        .unwrap_or_else(|_| model.to_path_buf());
    let mut notes = format!(
        "Normalised by 3dp slice from the {} route's raw output, retained in this directory. time_s is {}. chamber_source {}. Full run record: slice-record.json.",
        record["route"].as_str().unwrap(),
        common["time_basis"].as_str().unwrap(),
        start["chamber_source"]
    );
    if plain_3mf {
        notes.push_str(" bbox_mm is the source-mesh extents from the pre-slice probe: QIDI reported no per-object boxes.");
    }
    let mut bundle = json!({"schema":"3dp/slice-bundle/1","created_utc":record["created_utc"],"input_profiles":record["input_profiles"],
        "route":record["route"],"slicer_sha256":provenance["slicer_sha256"],
        "slicer_bundle_binds":provenance["slicer_bundle_binds"],
        "gcode":{"path":"plate_1.gcode","sha256":evidence::digest(&gcode).map_err(|error|io_failure("missing_artifact",error))?},
        "source_model":{"path":source_path,"sha256":evidence::digest(model).map_err(|error|io_failure("missing_input",error))?},
        "grams":common["grams"],"time_s":common["time_s"],"layer_height":common["layer_height"],
        "time_basis":common["time_basis"],"filament_changes":common["filament_changes"],
        "bbox_mm":common["bbox_mm"],"print_start":{"bed":start["bed"],"hotend":start["hotend"],
            "chamber":start["chamber"],"source":start["source"]},"notes":notes.chars().take(2000).collect::<String>()});
    if let Some(version) = version {
        bundle["slicer_version"] = json!(version);
    }
    if multi {
        bundle["box_mapping"] = json!(mapping);
    }
    if paint_overridden {
        bundle["gate_overridden"] = json!(["painted_input"]);
    }
    let heat_notes: Vec<_> = parsed["notes"]
        .as_array()
        .map(|notes| {
            notes
                .iter()
                .filter_map(Value::as_str)
                .filter(|note| note.contains("before PRINT_START"))
                .collect()
        })
        .unwrap_or_default();
    let end = has_print_end(&gcode)?;
    let foundation_gate = record_foundations(&gcode, attempt_dir, record)?;
    let gates = vec![
        foundation_gate,
        json!({"id":"painted_input","ok":true,"detail":if paint_overridden {format!("paint discarded by explicit override: {}",options.override_instruction.as_deref().unwrap_or(""))} else {"no painted input discarded".to_owned()}}),
        json!({"id":"bed_fit","ok":fits(&bundle["bbox_mm"]),"detail":format!("{} against [270,270,256]",bundle["bbox_mm"])}),
        json!({"id":"zero_filament","ok":bundle["grams"].as_f64().is_some_and(|grams|grams>0.0),"detail":format!("{} g",bundle["grams"])}),
        json!({"id":"preheat_before_start","ok":parsed["ok"]==true && start["source"]=="print_start" && heat_notes.is_empty(),
            "detail":if heat_notes.is_empty() {format!("source {}",start["source"])} else {heat_notes.join("; ")}}),
        json!({"id":"end_macro_missing","ok":end,"detail":if end {"PRINT_END present"} else {"no PRINT_END; printer left hot"}}),
        json!({"id":"box_mapping_declared","ok":!multi || used_filaments_mapped(&mapping, &common["filaments"]),
            "detail":if multi {format!("{} declared",mapping.len())} else {"single-tool job".to_owned()}}),
        json!({"id":"provenance_recorded","ok":provenance["slicer_sha256"].as_str().is_some()
            && (route=="prusa" || provenance["slicer_asset_sha256"].as_str().is_some()),
            "detail":format!("binds {}: {}",provenance["binds_field"],provenance["slicer_bundle_binds"])}),
    ];
    let failed = gates.iter().find(|gate| gate["ok"] != true);
    record["gates"] = json!(gates);
    record["ok"] = json!(failed.is_none());
    if let Some(gate) = failed {
        record["failed_gate"] = gate["id"].clone();
    }
    if bundle["time_s"].as_i64().unwrap_or(0) <= 0
        || bundle["layer_height"].as_f64().unwrap_or(0.0) <= 0.0
    {
        record["invalid_bundle"] = json!(format!(
            "time_s {}, layer_height {}",
            bundle["time_s"], bundle["layer_height"]
        ));
        return Err(invalid_raw("the slicer reported zero time or layer height"));
    }
    let summary = attempt_dir.join("summary.json");
    write(&summary, &bundle)?;
    record["summary"] =
        json!(evidence::artifact(&summary).map_err(|error| io_failure("missing_artifact", error))?);
    let validation = match docs_slice::validate(&summary, true) {
        Ok(doc) => json!({"ok":true,"known":true,"exit_code":0,"document":doc.data,
            "gates_unmet":doc.gates.iter().filter(|gate|gate["ok"]!=true).collect::<Vec<_>>(),
            "artifacts_unresolved":doc.unresolved,"error":null}),
        Err(error) => json!({"ok":false,"known":true,"exit_code":error.exit_code,
            "document":null,"gates_unmet":[],"artifacts_unresolved":[],"error":error.message}),
    };
    record["validation"] = validation;
    write(&attempt_dir.join("slice-record.json"), record)?;
    if record["validation"]["ok"] != true {
        return Err(EngineeredSliceFailure::new(
            "invalid_bundle",
            format!("summary.json is invalid: {}", record["validation"]["error"]),
            1,
        ));
    }
    if let Some(gate) = failed {
        return Err(EngineeredSliceFailure::gate(
            gate["id"].as_str().unwrap(),
            format!("{}: {}", gate["id"], gate["detail"]),
        ));
    }
    let mut payload = Map::new();
    for (key, value) in [
        ("route", record["route"].clone()),
        ("attempt", record["attempt"].clone()),
        ("attempt_directory", json!(attempt_dir)),
        ("summary", json!(summary)),
        ("record", json!(attempt_dir.join("slice-record.json"))),
        (
            "gcode",
            json!({"path":gcode,"sha256":bundle["gcode"]["sha256"]}),
        ),
        ("grams", bundle["grams"].clone()),
        ("time_s", bundle["time_s"].clone()),
        ("time_basis", common["time_basis"].clone()),
        ("layer_height", bundle["layer_height"].clone()),
        ("bbox_mm", bundle["bbox_mm"].clone()),
        ("print_start", start),
        ("slicer_sha256", provenance["slicer_sha256"].clone()),
        (
            "slicer_asset_sha256",
            provenance["slicer_asset_sha256"].clone(),
        ),
        (
            "slicer_bundle_binds",
            provenance["slicer_bundle_binds"].clone(),
        ),
        ("box_mapping", json!(mapping)),
        ("gates", json!(gates)),
        ("slicer_warning", common["warning"].clone()),
        ("slicer_support_warnings", json!(support_warnings)),
        (
            "gate_overridden",
            if paint_overridden {
                json!(["painted_input"])
            } else {
                json!([])
            },
        ),
    ] {
        payload.insert(key.into(), value);
    }
    Ok(payload)
}

// Configured Box slots can include an unused spool. Preserve the complete physical
// mapping, but require every actually used filament ID to resolve in that mapping.
fn used_filaments_mapped(mapping: &[Value], used: &Value) -> bool {
    used.as_array().is_some_and(|rows| {
        !rows.is_empty() && rows.iter().all(|row| {
            row["id"].as_u64().is_some_and(|id| {
                id > 0 && mapping.iter().filter(|m| m["filament_index"].as_u64() == Some(id)).count() == 1
            })
        })
    })
}

pub fn self_test() -> Value {
    let mut checks = 0;
    let mut failed = Vec::new();
    let mut check = |name: &str, ok: bool| {
        checks += 1;
        if !ok {
            failed.push(name.to_owned());
        }
    };
    let prusa = json!({"filament_g":3.125,"print_time_s":618.5,"layer_height":0.16,
        "bbox_mm":[20,20,10],"triangles":12});
    let normalized = normalize_prusa(&prusa);
    check(
        "prusa time basis and half-up seconds",
        normalized
            .as_ref()
            .is_ok_and(|data| data["time_basis"] == "model_only" && data["time_s"] == 619),
    );
    check(
        "prusa filaments",
        normalized.as_ref().is_ok_and(|data| {
            data["filaments"][0]["used_g"] == 3.125 && data["filament_changes"] == 0
        }),
    );
    check(
        "prusa invalid raw refused",
        normalize_prusa(&json!({})).is_err(),
    );
    check(
        "bed fit",
        fits(&json!([270, 270, 256])) && !fits(&json!([271, 270, 256])),
    );
    check(
        "Box mapping",
        box_mapping(&[
            "filament-generic-pla.json".into(),
            "filament-pla-black.json".into(),
        ])
        .is_ok_and(|rows| rows.len() == 2 && rows[1]["tool"] == 1 && rows[1]["slot"] == "slot1"),
    );
    check(
        "Box forbidden material",
        box_mapping(&["filament-pla-glow.json".into()]).is_err(),
    );
    let four_slots = vec![json!({"filament_index":1}), json!({"filament_index":2}),
        json!({"filament_index":3}), json!({"filament_index":4})];
    check("Box mapping allows unused physical slots",
        used_filaments_mapped(&four_slots, &json!([{"id":1},{"id":3},{"id":4}])));
    check("Box mapping rejects undeclared used slot",
        !used_filaments_mapped(&four_slots, &json!([{"id":1},{"id":5}])));
    check("Box mapping rejects invalid or empty use",
        !used_filaments_mapped(&four_slots, &json!([{"id":0}]))
        && !used_filaments_mapped(&four_slots, &json!([{}]))
        && !used_filaments_mapped(&four_slots, &json!([])));
    check("Box mapping rejects ambiguous use",
        !used_filaments_mapped(&[json!({"filament_index":1}),json!({"filament_index":1})],
            &json!([{"id":1}])));
    json!({"checks":checks,"failed":failed})
}
