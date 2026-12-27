//! File arguments for local native preparation. The checked native adapter owns
//! package/source authority, frozen prediction inputs and prepublication checks.
use super::{CaptureError, Result, native, store::Store};
use crate::{
    native_slice::ReaderResources,
    sim_engine::{direct::DirectOptions, run::SimOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub const POLICY_SCHEMA: &str = "3dp/native-capture-policy/1";
/// Bootstrap read ceiling before any caller-supplied size is trusted.
pub const CONFIG_MAX_BYTES: u64 = 1024 * 1024;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Exact native package directory, including its own final native.gcode.
    pub directory: PathBuf,
    /// Explicit lowercase SHA-256 of native-package.json.
    #[arg(long)]
    pub sha256: String,
    /// Explicit reader/direct limits and simulation settings JSON; see help capture.
    #[arg(long)]
    pub policy: PathBuf,
    /// Existing model loader: a built-in name (for example q2-pla-generic) or TOML file path.
    #[arg(long)]
    pub model: String,
    /// Optional existing checked calibration JSON or legacy calibration TOML.
    #[arg(long)]
    pub calibration: Option<PathBuf>,
    /// Capture-context/1 JSON with project and exact specimen IDs.
    #[arg(long)]
    pub context: PathBuf,
    /// JSON array of source feature/specimen/kind requests; caller geometry is forbidden.
    #[arg(long)]
    pub features: PathBuf,
    /// Fresh local prediction/snapshot directory; existing output is never overwritten.
    #[arg(long)]
    pub output: PathBuf,
}

/// File-level numerical settings only, converted directly into existing
/// SimOptions. Source/context/features/model are explicit CLI inputs, not
/// duplicated authorities in this policy. Optional values retain unknowns.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationSettings {
    pub thresholds: PathBuf,
    pub ambient_c: Option<f64>,
    pub printer_state: Option<PathBuf>,
    pub loads: Option<Value>,
    pub element_mm: f64,
    pub raster_mm: f64,
    pub max_elements: usize,
    pub max_lines: usize,
    pub dynamics: bool,
    pub thermal: String,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub schema: String,
    pub reader: ReaderResources,
    #[serde(deserialize_with = "explicit_direct")]
    pub direct: DirectOptions,
    pub simulation: SimulationSettings,
}
fn explicit_direct<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<DirectOptions, D::Error> {
    use serde::de::Error;
    let value = Value::deserialize(d)?;
    if value.get("limits").is_none() {
        return Err(D::Error::custom(
            "direct.limits must be explicitly declared",
        ));
    }
    serde_json::from_value(value).map_err(D::Error::custom)
}
fn fail(code: &str, message: impl Into<String>, exit: i32) -> CaptureError {
    CaptureError::new(code, message, exit)
}
fn read(path: &Path, ceiling: u64) -> Result<Vec<u8>> {
    let metadata = fs::metadata(path)
        .map_err(|e| fail("missing_input", format!("{}: {e}", path.display()), 2))?;
    if !metadata.is_file() || ceiling == 0 || metadata.len() > ceiling {
        return Err(fail(
            "input_budget",
            format!(
                "{} is not a regular file within its read ceiling",
                path.display()
            ),
            2,
        ));
    }
    let file = fs::File::open(path).map_err(|e| fail("missing_input", e.to_string(), 2))?;
    let mut bytes = Vec::new();
    file.take(ceiling.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(super::io_error)?;
    if bytes.len() as u64 > ceiling {
        return Err(fail(
            "input_budget",
            "Configuration grew beyond its read ceiling",
            2,
        ));
    }
    Ok(bytes)
}
fn relative(base: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// Decode bounded configuration BEFORE creating either Store or output. The
/// native adapter then exclusively creates output and performs all real replay,
/// source-feature binding, simulation and prepublication validation.
pub fn execute(args: Args, archive: &Path) -> Result<Value> {
    if archive.as_os_str().is_empty() {
        return Err(fail(
            "missing_input",
            "Provide --root local capture archive",
            2,
        ));
    }
    if args.sha256.len() != 64
        || !args
            .sha256
            .bytes()
            .all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x))
    {
        return Err(fail(
            "invalid_hash",
            "--sha256 requires exactly 64 lowercase hexadecimal characters",
            2,
        ));
    }
    let bytes = read(&args.policy, CONFIG_MAX_BYTES)?;
    let p: Policy =
        serde_json::from_slice(&bytes).map_err(|e| fail("invalid_policy", e.to_string(), 2))?;
    if p.schema != POLICY_SCHEMA {
        return Err(fail("invalid_policy", format!("Use {POLICY_SCHEMA}"), 2));
    }
    crate::deposition::limits(&p.direct.limits)
        .map_err(|e| fail(&e.code, e.message, e.exit_code))?;
    if p.reader.memory_bytes == 0 || p.reader.wall_time_seconds == 0 {
        return Err(fail(
            "invalid_budget",
            "Reader ceilings must be positive",
            2,
        ));
    }
    if bytes.len() as u64
        > p.direct
            .limits
            .max_input_bytes
            .min(p.direct.limits.max_document_bytes)
    {
        return Err(fail(
            "input_budget",
            "Policy exceeds its declared input/document ceiling",
            2,
        ));
    }
    let s = p.simulation;
    if s.thresholds.as_os_str().is_empty()
        || !["field", "lumped"].contains(&s.thermal.as_str())
        || !(0.05..=5.).contains(&s.element_mm)
        || !(0.02..=0.25).contains(&s.raster_mm)
        || s.max_elements == 0
        || s.max_lines == 0
        || s.ambient_c.is_some_and(|c| !(-20. ..=120.).contains(&c))
    {
        return Err(fail(
            "invalid_policy",
            "Use existing simulator ranges, positive element/line ceilings, field/lumped thermal mode and an explicit thresholds path",
            2,
        ));
    }
    if s.ambient_c.is_some() && s.printer_state.is_some() {
        return Err(fail(
            "conflicting_input",
            "Ambient and printer state are mutually exclusive",
            2,
        ));
    }
    let feature_bytes = read(
        &args.features,
        CONFIG_MAX_BYTES
            .min(p.direct.limits.max_document_bytes)
            .min(
                p.direct
                    .limits
                    .max_input_bytes
                    .saturating_sub(bytes.len() as u64),
            ),
    )?;
    let features: Vec<native::NativeFeatureObservation> = serde_json::from_slice(&feature_bytes)
        .map_err(|e| fail("invalid_features", e.to_string(), 2))?;
    let mut seen = BTreeSet::new();
    if features.is_empty()
        || features.len() > 256
        || features.iter().any(|f| {
            f.feature_id.is_empty()
                || f.specimen_id.is_empty()
                || !seen.insert(&f.feature_id)
                || !native::BOX_METRICS.contains(&f.kind.as_str())
                || (f.kind == "extent" && f.axis.is_none_or(|x| x > 2))
                || (f.kind != "extent" && f.axis.is_some())
        })
    {
        return Err(fail(
            "invalid_features",
            "Request 1..256 distinct source feature IDs with specimen and supported box metric; extent requires axis 0..2",
            2,
        ));
    }
    // symlink_metadata also refuses an existing dangling link; actual creation
    // remains exclusive in native::prepare, preserving races as conflicts.
    match fs::symlink_metadata(&args.output) {
        Ok(_) => {
            return Err(fail(
                "output_exists",
                "--output must be a fresh directory",
                5,
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(super::io_error(e)),
    }
    let policy_path = args.policy.canonicalize().map_err(super::io_error)?;
    let base = policy_path.parent().expect("canonical policy has parent");
    let simulation = SimOptions {
        root: crate::repository::root().map_err(|e| fail(e.code, e.message, 3))?,
        model: Some(args.model),
        calibration: args.calibration,
        thresholds: Some(relative(base, s.thresholds)),
        ambient_c: s.ambient_c,
        printer_state: s.printer_state.map(|path| relative(base, path)),
        loads: s.loads,
        element_mm: s.element_mm,
        raster_mm: s.raster_mm,
        max_elements: s.max_elements,
        max_lines: s.max_lines,
        dynamics: s.dynamics,
        thermal: s.thermal,
        ..SimOptions::default()
    };
    native::prepare(
        &Store::new(archive)?,
        &native::NativePrepareOptions {
            package_directory: args.directory,
            expected_package_sha256: args.sha256,
            context: args.context,
            fresh_output_directory: args.output,
            reader: p.reader,
            simulation,
            direct: p.direct,
            features,
        },
    )
}

pub fn contract() -> Value {
    json!({"action":"prepare-native","scope":"Offline local staging only; capture does not select, authorize, transport or print",
        "invocation":["capture","prepare-native","DIRECTORY","--sha256","SHA256","--root","LOCAL_ARCHIVE","--policy","POLICY.json","--model","q2-pla-generic","--context","CONTEXT.json","--features","FEATURES.json","--output","NEW_DIRECTORY"],
        "policy_schema":POLICY_SCHEMA,"maximum_policy_bytes":CONFIG_MAX_BYTES,"maximum_features_bytes":CONFIG_MAX_BYTES,
        "model_forms":"Existing loader: built-in model name or TOML file path; --calibration accepts checked JSON or legacy TOML with its existing unvalidated scope",
        "paths":"thresholds and printer_state resolve relative to the policy file; CLI paths and model file paths are relative to cwd. --root is only the local capture archive. Runtime profile root follows THREEDP_ROOT, then executable location and cwd. These are local paths, not sandbox restrictions.",
        "learning_policy_source":"Named models use runtime-root/profiles/sim. Existing simulate_learning policy always comes from runtime-root/profiles/thresholds-default.toml and is separately snapshotted as calibration-policy.toml; explicit simulation.thresholds selects analysis thresholds, not the learning policy.",
        "limits":"Reader resources remain independent ceilings on the original package declaration. Direct limits are explicit; policy and feature files together fit max_input_bytes. Engine uses declared element/line limits; no new OS resource sandbox is supplied.",
        "identity":"Actual audited package G-code, source-derived feature geometry and frozen effective simulation inputs; absolute G-code path participates in evaluation identity",
        "example":{"schema":POLICY_SCHEMA,"reader":{"memory_bytes":2147483648u64,"wall_time_seconds":120},"direct":DirectOptions::default(),
            "simulation":{"thresholds":"thresholds.toml","ambient_c":null,"printer_state":null,"loads":null,"element_mm":0.5,"raster_mm":0.1,"max_elements":200000,"max_lines":1000000,"dynamics":true,"thermal":"lumped"}},
        "features_example":[{"feature_id":"EXACT_SOURCE_FEATURE_ID","specimen_id":"EXACT_CONTEXT_SPECIMEN_ID","kind":"volume","axis":null}],
        "features_scope":"No caller boxes/object overrides; opening metrics need additional source-bound measurement mapping and remain unsupported. Other source features remain archived.",
        "output":"Existing capture-input/1 plus local-only receipt; prediction snapshots in a fresh output directory, never overwritten. No remote archival success or physical qualification is implied."})
}
