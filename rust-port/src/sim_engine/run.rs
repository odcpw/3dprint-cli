//! Complete offline simulation from one G-code input. No printer I/O occurs here.

use serde_json::{Value, json};
use f3dprintsim::runner::{machine, advance_commanded};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    engine::Engine,
    input, ply,
    process::{self, Parser},
};
use crate::capture::replay::ReplayTimeline;
use crate::evidence::{artifact, write_json};
use crate::physics::{maturity, mechanics};
use crate::simulation::{
    self, SUPPORT_CODES, SimFailure, SimView, analysis, features, mesh, study,
};
use crate::toolpaths::is_model_role;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimOptions {
    pub root: PathBuf,
    pub model: Option<String>,
    pub model_value: Option<Value>,
    pub calibration: Option<PathBuf>,
    pub thresholds: Option<PathBuf>,
    pub context: Value,
    pub features: Option<Value>,
    pub loads: Option<Value>,
    pub ambient_c: Option<f64>,
    pub printer_state: Option<PathBuf>,
    pub region: Option<[[f64; 3]; 2]>,
    pub element_mm: f64,
    pub raster_mm: f64,
    pub max_elements: usize,
    pub max_lines: usize,
    pub dynamics: bool,
    pub allow_partial_parse: bool,
    pub thermal: String,
}

impl Default for SimOptions {
    fn default() -> Self {
        Self {
            root: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .to_path_buf(),
            model: None,
            model_value: None,
            calibration: None,
            thresholds: None,
            context: json!({}),
            features: None,
            loads: None,
            ambient_c: None,
            printer_state: None,
            region: None,
            element_mm: 0.5,
            raster_mm: 0.1,
            max_elements: 3_000_000,
            max_lines: 5_000_000,
            dynamics: true,
            allow_partial_parse: false,
            thermal: "field".to_owned(),
        }
    }
}

// Keep earlier located issues in their original order. Only the new opaque
// aggregate rows need stable ordering; names/counts and parser state are intact.
fn append_opaque_scope_issues<'a>(
    scope_issues: &mut Vec<Value>,
    entries: impl IntoIterator<Item = (&'a String, &'a usize)>,
) {
    let first = scope_issues.len();
    for (name, count) in entries {
        scope_issues.push(json!({"code":"opaque_effect","command":name,"count":count}));
    }
    scope_issues[first..]
        .sort_unstable_by(|a, b| a["command"].as_str().cmp(&b["command"].as_str()));
}

// Engine/checkpoint role counters remain a HashMap. Stabilize only their
// serialized report object, in place: no field filtering or numeric conversion.
fn sort_report_role_counts(report: &mut Value) {
    report["analysis"]["roles"]
        .as_object_mut()
        .expect("Engine role counters serialize as a JSON object")
        .sort_keys();
}

pub struct SimResult {
    pub view: SimView,
    pub report: Value,
}

#[derive(Clone, Debug)]
pub struct OutputOptions {
    pub directory: PathBuf,
    pub force: bool,
    pub no_mesh: bool,
    pub ply: bool,
    pub colour: Option<String>,
    pub mesh_max_elements: usize,
}

#[derive(Debug)]
pub struct OutputResult {
    pub payload: Value,
    pub warnings: Vec<Value>,
}

pub fn implementation_signature() -> Value {
    static SIGNATURE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SIGNATURE
        .get_or_init(|| {
            json!({"name":"threedp-rs","version":env!("CARGO_PKG_VERSION"),
        "source_sha256":env!("THREEDP_SIM_SOURCE_SHA256")})
        })
        .clone()
}

pub fn calibration_policy(root: &Path) -> Result<Value, SimFailure> {
    let path = root.join("profiles/thresholds-default.toml");
    let text =
        fs::read_to_string(&path).map_err(|e| fail("missing_thresholds", e.to_string(), 3))?;
    let table: toml::Value =
        toml::from_str(&text).map_err(|e| fail("missing_thresholds", e.to_string(), 3))?;
    serde_json::to_value(&table["simulate_learning"])
        .map_err(|e| fail("missing_thresholds", e.to_string(), 3))
}

fn fail(code: &'static str, message: impl Into<String>, exit: i32) -> SimFailure {
    SimFailure::new(code, message, exit)
}
fn number(data: &Value, path: &[&str], default: f64) -> f64 {
    path.iter()
        .fold(data, |v, key| v.get(*key).unwrap_or(&Value::Null))
        .as_f64()
        .unwrap_or(default)
}
fn round(value: f64, digits: i32) -> f64 {
    let scale = 10.0_f64.powi(digits);
    (value * scale).round() / scale
}
fn extend_model_bounds(bounds: &mut Option<[[f64; 3]; 2]>, item: &process::ProcessMove) {
    if item.kind != process::Kind::Extrude || !is_model_role(&item.role) {
        return;
    }
    let (Some(start), Some(end)) = (item.start, item.end) else {
        return;
    };
    let box_mm = bounds.get_or_insert([[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]]);
    for axis in 0..3 {
        box_mm[0][axis] = box_mm[0][axis].min(start[axis]).min(end[axis]);
        box_mm[1][axis] = box_mm[1][axis].max(start[axis]).max(end[axis]);
    }
}
fn declared_support_objects(context: &Value) -> Result<BTreeSet<String>, SimFailure> {
    let Some(value) = context.get("sacrificial_support_objects") else {
        return Ok(BTreeSet::new());
    };
    let Some(names) = value.as_array() else {
        return Err(fail(
            "invalid_context",
            "sacrificial_support_objects must be an array of exact G-code object names.",
            2,
        ));
    };
    let mut result = BTreeSet::new();
    for name in names {
        let Some(name) = name.as_str().filter(|name| !name.is_empty()) else {
            return Err(fail(
                "invalid_context",
                "Each sacrificial support object needs a nonempty exact name.",
                2,
            ));
        };
        result.insert(name.to_owned());
    }
    Ok(result)
}
fn classify_support_object(
    item: &mut process::ProcessMove,
    names: &BTreeSet<String>,
    seen: &mut BTreeSet<String>,
) {
    if names.contains(&item.object_name) && item.kind == process::Kind::Extrude {
        seen.insert(item.object_name.clone());
        item.role = "Support".to_owned();
    }
}
fn coverage(parser: &Parser) -> Value {
    let e = &parser.extrusion;
    json!({"commanded_mm":round(e.commanded_mm,3),"placed_mm":round(e.placed_mm,3),
        "unplaced_mm":round(e.unplaced_mm,3),"arc_rejected_mm":round(e.arc_rejected_mm,3),
        "placed_share":(e.commanded_mm>0.0).then(||round(e.placed_mm/e.commanded_mm,6)),
        "issue_count":parser.issue_count})
}
fn compare_identity(
    model: &Value,
    context: &Value,
    settings: &BTreeMap<String, String>,
) -> Result<(), SimFailure> {
    let identity = study::identity(context);
    let polymer = identity["material"]
        .get("polymer")
        .unwrap_or(&identity["material"])
        .as_str();
    if let (Some(polymer), Some(family)) = (polymer, model["material"]["family"].as_str())
        && !polymer.eq_ignore_ascii_case(family)
    {
        return Err(fail(
            "material_model_mismatch",
            "The declared polymer does not match the material physics model.",
            2,
        ));
    }
    if let Some(expected) = identity["nozzle_mm"].as_f64() {
        let actual = settings
            .get("nozzle_diameter")
            .and_then(|s| input::first_number(s))
            .unwrap_or(number(model, &["nozzle_mm"], 0.4));
        if (expected - actual).abs() > 1e-6 {
            return Err(fail(
                "nozzle_context_mismatch",
                "Context nozzle differs from the sliced toolpath nozzle.",
                5,
            ));
        }
    }
    Ok(())
}

fn mechanical_report(
    view: &SimView,
    model: &Value,
    context: &Value,
    loads: Option<&Value>,
) -> Result<Value, SimFailure> {
    let loads = loads
        .unwrap_or(&context["loads"])
        .as_array()
        .cloned()
        .unwrap_or_default();
    let roads = (0..view.len())
        .map(|k| mechanics::DepositedRoad {
            start_mm: [view.x0[k], view.y0[k], view.z[k] - view.height[k] / 2.0],
            end_mm: [view.x1[k], view.y1[k], view.z[k] - view.height[k] / 2.0],
            width_mm: view.width[k],
            height_mm: view.height[k],
            area_mm2: view.area[k],
            weld: view.weld[k],
        })
        .collect::<Vec<_>>();
    let raw = &model["material"]["mechanical"];
    let material = mechanics::MaterialProperties {
        modulus_along_mpa: raw["modulus_along_mpa"].as_f64(),
        modulus_across_mpa: raw["modulus_across_mpa"].as_f64(),
        strength_mpa: raw["strength_mpa"].as_f64(),
        creep_relaxation_s: raw["creep_relaxation_s"].as_f64(),
        evidence: raw["evidence"].as_array().cloned().unwrap_or_default(),
    };
    let mut cases = Vec::new();
    for case in &loads {
        let selected = features::select(view, case)?;
        let axis = case["axis"].as_u64().unwrap_or(0) as usize;
        let deflection_axis = case["deflection_axis"].as_u64().unwrap_or(2) as usize;
        let box_raw = case["box_mm"].as_array().ok_or_else(|| {
            fail(
                "mechanical_boundary_missing",
                "A load case needs its beam box in printer coordinates.",
                2,
            )
        })?;
        if box_raw.len() != 2 {
            return Err(fail(
                "mechanical_boundary_missing",
                "A load case needs two box corners.",
                2,
            ));
        }
        let mut bounds = [[0.0; 3]; 2];
        for corner in 0..2 {
            for dim in 0..3 {
                bounds[corner][dim] = box_raw[corner][dim].as_f64().ok_or_else(|| {
                    fail(
                        "mechanical_boundary_missing",
                        "A load case needs numeric box coordinates.",
                        2,
                    )
                })?;
            }
        }
        let boundary =
            mechanics::Boundary::parse(case["boundary"].as_str().unwrap_or("cantilever"))
                .map_err(|e| fail(e.code, e.message, 2))?;
        let force = case["force_n"]
            .as_f64()
            .ok_or_else(|| fail("invalid_argument", "Load case needs force_n.", 2))?;
        cases.push(mechanics::LoadCase {
            id: case["id"].clone(),
            selected_road_indices: selected,
            box_mm: bounds,
            axis,
            deflection_axis,
            sections: case["sections"].as_u64().unwrap_or(16) as usize,
            force_n: force,
            boundary,
            hold_seconds: case["hold_seconds"].as_f64().unwrap_or(0.0),
        });
    }
    mechanics::assess(&roads, &material, &cases).map_err(|e| fail(e.code, e.message, 2))
}

pub fn run(source: &Path, options: &SimOptions) -> Result<SimResult, SimFailure> {
    complete(run_internal(Some(source), options, None, None, None, None)?)
}

pub fn run_replay(
    source: &Path,
    options: &SimOptions,
    timeline: &mut ReplayTimeline,
) -> Result<SimResult, SimFailure> {
    complete(run_internal(
        Some(source),
        options,
        Some(timeline),
        None,
        None,
        None,
    )?)
}

pub(crate) fn run_prepared(
    prepared: &super::direct::PreparedEvents,
    options: &SimOptions,
) -> Result<SimResult, SimFailure> {
    if prepared.timing_only {
        return Err(fail(
            "timing_only",
            "Pre-lowering timing lacks actuator/material authority for physical simulation.",
            1,
        ));
    }
    complete(run_internal(
        None,
        options,
        None,
        Some(prepared),
        None,
        None,
    )?)
}

/// Only the audited-emitted adapter can bind a prepared simulation to a file.
/// Kept crate-private so callers cannot attach a hash to an unrelated prediction.
pub(crate) fn run_prepared_file(
    prepared: &super::direct::PreparedEvents,
    source: &Path,
    options: &SimOptions,
    max_bytes: u64,
) -> Result<SimResult, SimFailure> {
    let expected = prepared.identity["source_sha256"]
        .as_str()
        .filter(|_| {
            prepared.identity["kind"] == "audited_emitted_observation" && !prepared.timing_only
        })
        .ok_or_else(|| {
            fail(
                "invalid_emitted_binding",
                "File binding needs actual audited emitted input",
                2,
            )
        })?;
    complete(run_internal(
        Some(source),
        options,
        None,
        Some(prepared),
        None,
        Some((expected, max_bytes)),
    )?)
}

// Hash a regular file with a bounded read, including growth past metadata size.
// The audited prepared stream owns the bytes used by physics; this check binds
// the requested physical file without allocating/reparsing a second full text.
fn emitted_artifact(
    source: &Path,
    expected: &str,
    max_bytes: u64,
) -> Result<crate::evidence::Artifact, SimFailure> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let path = source
        .canonicalize()
        .map_err(|e| fail("missing_file", e.to_string(), 2))?;
    let mut file = fs::File::open(&path).map_err(|e| fail("missing_file", e.to_string(), 2))?;
    let metadata = file
        .metadata()
        .map_err(|e| fail("missing_file", e.to_string(), 2))?;
    if max_bytes == 0 || !metadata.is_file() || metadata.len() > max_bytes {
        return Err(fail(
            "input_budget",
            "Emitted file exceeds byte allowance or is not a regular file",
            2,
        ));
    }
    let mut count = 0u64;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| fail("missing_file", e.to_string(), 2))?;
        if n == 0 {
            break;
        }
        count = count
            .checked_add(n as u64)
            .ok_or_else(|| fail("input_budget", "Emitted byte count overflow", 2))?;
        if count > max_bytes {
            return Err(fail(
                "input_budget",
                "Emitted file grew beyond byte allowance",
                2,
            ));
        }
        hash.update(&buffer[..n]);
    }
    let sha256 = crate::evidence::hex_lower(&hash.finalize());
    if sha256 != expected {
        return Err(fail(
            "changed_artifact",
            "Final file differs from independently audited emitted bytes",
            5,
        ));
    }
    Ok(crate::evidence::Artifact { path, sha256 })
}

fn complete(value: super::checkpoint::Progress) -> Result<SimResult, SimFailure> {
    match value {
        super::checkpoint::Progress::Complete(result) => Ok(result),
        super::checkpoint::Progress::Paused(_) => Err(fail(
            "checkpoint_boundary",
            "Fresh run unexpectedly paused",
            4,
        )),
    }
}

pub(super) fn run_checkpoint(
    prepared: &super::direct::PreparedEvents,
    options: &SimOptions,
    control: super::checkpoint::Control,
) -> Result<super::checkpoint::Progress, SimFailure> {
    match &control {
        super::checkpoint::Control::Start { budget, .. } => budget.checkpoint(),
        super::checkpoint::Control::Resume { checkpoint, .. } => checkpoint.budget.checkpoint(),
    }
    .map_err(super::checkpoint::budget_error)?;
    super::checkpoint::validate_options(options)?;
    if prepared.timing_only {
        return Err(fail(
            "timing_only",
            "Pre-lowering timing cannot become a physical checkpoint",
            1,
        ));
    }
    run_internal(None, options, None, Some(prepared), Some(control), None)
}

fn run_internal(
    source: Option<&Path>,
    options: &SimOptions,
    mut replay: Option<&mut ReplayTimeline>,
    prepared: Option<&super::direct::PreparedEvents>,
    control: Option<super::checkpoint::Control>,
    emitted_binding: Option<(&str, u64)>,
) -> Result<super::checkpoint::Progress, SimFailure> {
    if !(0.05..=5.0).contains(&options.element_mm) {
        return Err(fail(
            "invalid_argument",
            "--element-mm must lie in [0.05, 5].",
            2,
        ));
    }
    if !(0.02..=0.25).contains(&options.raster_mm) {
        return Err(fail(
            "invalid_argument",
            "--raster-mm must lie in [0.02, 0.25].",
            2,
        ));
    }
    if options.max_elements == 0 || options.max_lines == 0 {
        return Err(fail(
            "invalid_argument",
            "Element and line budgets must be positive.",
            2,
        ));
    }
    if options.ambient_c.is_some() && options.printer_state.is_some() {
        return Err(fail(
            "conflicting_input",
            "Give --ambient-c or --printer-state, not both.",
            2,
        ));
    }
    let path = source.map(input::resolve_source).transpose()?;
    let gcode = if let Some((expected, max_bytes)) = emitted_binding {
        Some(emitted_artifact(
            path.as_deref().expect("private file-bound entry"),
            expected,
            max_bytes,
        )?)
    } else {
        path.as_deref()
            .map(artifact)
            .transpose()
            .map_err(|e| fail("missing_file", e.to_string(), 2))?
    };
    let text = if prepared.is_some() {
        String::new()
    } else {
        path.as_deref()
            .map(std::fs::read_to_string)
            .transpose()
            .map_err(|e| fail("missing_file", e.to_string(), 2))?
            .unwrap_or_default()
    };
    let (settings, estimate, facts) = if let Some(p) = prepared {
        (p.settings.clone(), None, p.facts.clone())
    } else {
        let (settings, estimate) = input::gcode_settings(&text);
        (settings, estimate, input::print_start_facts(&text))
    };
    let implementation = implementation_signature();
    let mut model = match options.model_value.as_ref() {
        Some(value) => value.clone(),
        None => input::load_model(
            &options.root,
            options.model.as_deref(),
            options.calibration.as_deref(),
            &options.context,
            &implementation,
            &calibration_policy(&options.root)?,
        )?,
    };
    if let Some(timeline) = replay.as_deref_mut() {
        let replay_source = artifact(&timeline.source)
            .map_err(|e| fail("replay_gcode_mismatch", e.to_string(), 5))?;
        if Some(&replay_source.sha256) != gcode.as_ref().map(|g| &g.sha256) {
            return Err(fail(
                "replay_gcode_mismatch",
                "Replay must use the exact captured G-code.",
                5,
            ));
        }
        timeline.configure_model(&mut model);
    }
    compare_identity(&model, &options.context, &settings)?;
    let limits = if let Some(path) = options.thresholds.as_deref() {
        input::load_thresholds_path(path)?
    } else {
        input::load_thresholds(&options.root)?
    };
    let mut warnings = Vec::<Value>::new();
    // Prepared source/geometry authority is its audited deposition identity,
    // even when exact emitted file bytes are bound. Do not read an unrelated
    // adjacent legacy summary (or spend an unbounded read on that metadata).
    let slice_source = match (&path, &gcode, prepared) {
        (Some(path), Some(gcode), None) => input::slice_source(path, &gcode.sha256),
        _ => {
            json!({"status":"unavailable","reason":"Direct ordered plan; source identity is in deposition_input."})
        }
    };
    if !matches!(
        slice_source["status"].as_str(),
        Some("verified" | "unavailable")
    ) {
        warnings.push(json!({"code":"slice_source_unverified",
            "message":format!("Adjacent slice bundle cannot prove its model for this G-code: {}.",
                slice_source["reason"].as_str().unwrap_or("unknown reason"))}));
    }
    // Snapshot bytes are part of checkpoint authority, including fields that
    // happen not to affect this run's ambient. Detect mutation during loading.
    let snapshot_before = if control.is_some() {
        options
            .printer_state
            .as_deref()
            .map(artifact)
            .transpose()
            .map_err(|e| fail("missing_file", e.to_string(), 2))?
    } else {
        None
    };
    let state_c = options
        .printer_state
        .as_deref()
        .map(input::ambient_from_state)
        .transpose()?
        .flatten();
    let (ambient, ambient_source) = if let Some(c) = options.ambient_c {
        (c, "explicit --ambient-c")
    } else if let Some(c) = state_c {
        warnings.push(json!({"code":"ambient_from_snapshot","message":format!("Chamber {c} degC is one reading; a chamber read before the print starts is colder than the chamber during it.")}));
        (c, "recorded printer state (heater_generic chamber)")
    } else if let Some(c) = facts["chamber_c"].as_f64().filter(|c| *c > 0.0) {
        warnings.push(json!({"code":"ambient_from_setpoint","message":format!("Chamber setpoint {c} degC is a target, not a measured air temperature; pass --ambient-c or --printer-state for a measured condition.")}));
        (c, "G-code chamber setpoint (assumption)")
    } else {
        let c = number(&model, &["machine", "passive_chamber_c"], 35.0);
        warnings.push(json!({"code":"ambient_assumed","message":format!("Chamber air assumed {c} degC; pass --ambient-c or --printer-state with the printer's heater_generic chamber reading.")}));
        (c, "model default (assumption)")
    };
    if !(-20.0..=120.0).contains(&ambient) {
        return Err(fail(
            "invalid_argument",
            format!("Ambient {ambient} degC is outside [-20, 120]."),
            2,
        ));
    }
    if model["calibrated"] != true {
        warnings.push(json!({"code":"uncalibrated_model","message":"The model is not fitted to this printer and spool: predicted millimetres rank regions, they do not measure them (L-33)."}));
    }
    let mut checkpoint_state = None;
    let mut continuation_budget = None;
    let mut continuation_evidence = None;
    let mut stop_after = None;
    if let Some(mut control) = control {
        use super::checkpoint::{self as cp, Control};
        let budget = match &mut control {
            Control::Start { budget, .. } => budget,
            Control::Resume { checkpoint, .. } => &mut checkpoint.budget,
        };
        budget.checkpoint().map_err(cp::budget_error)?;
        let snapshot_after = options
            .printer_state
            .as_deref()
            .map(artifact)
            .transpose()
            .map_err(|e| fail("missing_file", e.to_string(), 2))?;
        if snapshot_before.as_ref().map(|v| &v.sha256) != snapshot_after.as_ref().map(|v| &v.sha256)
        {
            return Err(fail(
                "changed_artifact",
                "Printer snapshot changed while loading checkpoint inputs",
                5,
            ));
        }
        let p = prepared.expect("private checkpoint entry requires prepared input");
        // PreparedEvents is immutable outside its source-validating adapter.
        // Bind its actual content too (including signed-zero bits in JSON),
        // not only its public canonical hash and report-only event_count.
        // Loaded values, not paths, make profile/material/solver changes visible.
        let binding = cp::hash(
            &(
                (
                    &p.moves,
                    &p.settings,
                    &p.facts,
                    &p.identity,
                    &p.issues,
                    &p.accounting,
                    p.timing_only,
                ),
                p.sha256(),
                p.event_count,
                options,
                &model,
                &limits,
                (
                    &implementation,
                    env!("THREEDP_POLYGON_COMPILER_SHA256"),
                    crate::evidence::digest_bytes(include_bytes!("../../Cargo.toml")),
                    crate::evidence::digest_bytes(include_bytes!("../../Cargo.lock")),
                ),
                snapshot_after.as_ref().map(|v| &v.sha256),
                ambient,
                ambient_source,
                &warnings,
                &slice_source,
            ),
            budget,
        )?;
        match control {
            Control::Resume {
                checkpoint,
                after_moves,
            } => {
                if checkpoint.binding != binding {
                    return Err(fail(
                        "checkpoint_mismatch",
                        "Checkpoint input, loaded profile/limits/snapshot, numerical options or implementation changed; exact continuation refused",
                        5,
                    ));
                }
                if after_moves
                    .is_some_and(|n| n <= checkpoint.cursor || n > checkpoint.timed.moves.len())
                {
                    return Err(fail(
                        "checkpoint_boundary",
                        "Resume cursor must advance within the bound timed stream",
                        2,
                    ));
                }
                checkpoint_state = Some(checkpoint);
                stop_after = after_moves;
            }
            Control::Start {
                after_moves,
                mut budget,
            } => {
                if p.moves.len() > options.max_lines {
                    return Err(fail(
                        "budget_exceeded",
                        "Prepared move count exceeds simulator input budget",
                        1,
                    ));
                }
                let mut timed = super::direct::time_prepared(p, &machine(&model))?;
                for issue in &mut timed.issues {
                    *issue = cp::memory::compact(issue);
                }
                let timing_sha256 = cp::timing_hash(&timed, &mut budget)?;
                if after_moves > timed.moves.len() {
                    return Err(fail(
                        "checkpoint_boundary",
                        "Pause cursor exceeds the bound timed stream",
                        2,
                    ));
                }
                let engine = Engine::new(
                    cp::memory::compact(&model),
                    cp::memory::compact(&limits),
                    ambient,
                    facts["bed_c"].as_f64(),
                    &settings,
                    options.region,
                    options.element_mm,
                    options.raster_mm,
                    options.max_elements,
                    options.dynamics,
                    &options.thermal,
                )?;
                checkpoint_state = Some(cp::Checkpoint {
                    engine,
                    timed,
                    cursor: 0,
                    clock_end: 0.,
                    seen_support_objects: BTreeSet::new(),
                    model_path_bounds_mm: None,
                    binding,
                    timing_sha256,
                    prefix_sha256: String::new(),
                    charged_bytes: 0,
                    retained_bytes: 0,
                    budget,
                });
                stop_after = Some(after_moves);
            }
        }
    }
    // Preserve fresh-route construction/error ordering. Resume never constructs
    // a replacement Engine or resets any state.
    let mut fresh_sim = if checkpoint_state.is_none() {
        Some(Engine::new(
            model.clone(),
            limits.clone(),
            ambient,
            facts["bed_c"].as_f64(),
            &settings,
            options.region,
            options.element_mm,
            options.raster_mm,
            options.max_elements,
            options.dynamics,
            &options.thermal,
        )?)
    } else {
        None
    };
    let mut sim;
    let mut parser = if prepared.is_none() {
        Some(
            Parser::new(0.25, 0.01, options.max_lines)
                .map_err(|e| fail("invalid_argument", e, 2))?,
        )
    } else {
        None
    };
    let timing_gaps;
    let mut scope_issues = prepared.map(|p| p.issues.clone()).unwrap_or_default();
    let support_objects = declared_support_objects(&options.context)?;
    let mut seen_support_objects = BTreeSet::new();
    let mut clock_end = 0.0;
    let modeled_clock_end;
    let mut model_path_bounds_mm = None;
    if let Some(mut state) = checkpoint_state {
        let initial_cursor = state.cursor;
        let stop = stop_after.unwrap_or(state.timed.moves.len());
        while state.cursor < stop {
            state
                .budget
                .charge(0, 1)
                .map_err(super::checkpoint::budget_error)?;
            // One mutable current move, never a second full stream. This is the
            // same classification performed by the fresh branch below.
            let mut item = state.timed.moves[state.cursor].clone();
            classify_support_object(
                &mut item.move_data,
                &support_objects,
                &mut state.seen_support_objects,
            );
            extend_model_bounds(&mut state.model_path_bounds_mm, &item.move_data);
            state.clock_end = item.started_s + item.duration_s;
            advance_commanded(&mut state.engine, &item)?;
            state.cursor += 1;
        }
        if stop_after.is_some() {
            return Ok(super::checkpoint::Progress::Paused(state.admit()?));
        }
        state
            .budget
            .checkpoint()
            .map_err(super::checkpoint::budget_error)?;
        continuation_evidence = Some((
            initial_cursor,
            state.prefix_sha256,
            state.binding,
            state.timing_sha256,
        ));
        continuation_budget = Some(state.budget);
        sim = state.engine;
        timing_gaps = state.timed.unresolved;
        modeled_clock_end = state.timed.known_time_s;
        clock_end = state.clock_end;
        seen_support_objects = state.seen_support_objects;
        model_path_bounds_mm = state.model_path_bounds_mm;
        // The live-state charge is not refunded. This single-owner budget dies
        // with the completed continuation; finalization below remains unchanged.
    } else {
        sim = fresh_sim
            .take()
            .expect("fresh entry constructed its Engine");
        if let Some(p) = prepared {
            if p.moves.len() > options.max_lines {
                return Err(fail(
                    "budget_exceeded",
                    "Prepared move count exceeds simulator input budget.",
                    1,
                ));
            }
            let mut timed = super::direct::time_prepared(p, &machine(&model))?;
            timing_gaps = std::mem::take(&mut timed.unresolved);
            modeled_clock_end = timed.known_time_s;
            for mut item in timed.moves {
                classify_support_object(
                    &mut item.move_data,
                    &support_objects,
                    &mut seen_support_objects,
                );
                extend_model_bounds(&mut model_path_bounds_mm, &item.move_data);
                clock_end = item.started_s + item.duration_s;
                advance_commanded(&mut sim, &item)?;
            }
        } else if let Some(timeline) = replay.as_deref_mut() {
            let parser = parser.as_mut().unwrap();
            let mut moves = Vec::new();
            for (index, line) in text.lines().enumerate() {
                let mut parsed = parser.consume(index + 1, line).map_err(|e| {
                    fail(
                        "invalid_gcode",
                        format!("G-code line {}: {e}", index + 1),
                        2,
                    )
                })?;
                for item in &mut parsed {
                    classify_support_object(item, &support_objects, &mut seen_support_objects);
                    extend_model_bounds(&mut model_path_bounds_mm, item);
                }
                moves.extend(parsed);
            }
            let mut stepper = process::TimedStepper::new(&machine(&model));
            let mut timed = Vec::new();
            for item in moves {
                timed.extend(stepper.push(item));
            }
            timed.extend(stepper.finish());
            timing_gaps = stepper.timing_gaps().to_vec();
            modeled_clock_end = stepper.clock();
            timeline.bind(&timed).map_err(|e| {
                fail(
                    "replay_alignment_failed",
                    format!("{}: {}", e.code, e.message),
                    e.exit,
                )
            })?;
            let aligned = timeline.align(&timed).map_err(|e| {
                fail(
                    "replay_alignment_failed",
                    format!("{}: {}", e.code, e.message),
                    e.exit,
                )
            })?;
            for (nominal, row) in timed.iter().zip(aligned) {
                let profile = nominal.profile.as_ref().map(|p| {
                    let scale = row.profile_scale.max(1e-9);
                    crate::physics::motion::Profile {
                        length_mm: p.length_mm,
                        duration_s: p.duration_s * scale,
                        phases: p
                            .phases
                            .iter()
                            .map(|phase| crate::physics::motion::Phase {
                                seconds: phase.seconds * scale,
                                entry_mm_s: phase.entry_mm_s / scale,
                                exit_mm_s: phase.exit_mm_s / scale,
                                distance_mm: phase.distance_mm,
                            })
                            .collect(),
                    }
                });
                let mut item = process::TimedMove {
                    move_data: row.move_data,
                    started_s: row.started_s,
                    duration_s: row.duration_s,
                    profile,
                    direction: nominal.direction,
                };
                sim.apply_observed(&mut item, &row.observed)?;
                clock_end = item.started_s + item.duration_s;
                sim.move_one(&item)?;
            }
            if let Some(field) = sim.field.as_mut() {
                for row in &timeline.rows {
                    if clock_end <= row.time_s && row.time_s <= clock_end + 240.0 {
                        field
                            .set_boundary(
                                row.time_s,
                                row.values["ambient_c"].as_f64(),
                                row.values["bed_c"].as_f64(),
                                row.values["part_fan"].as_f64(),
                            )
                            .map_err(|e| fail("thermal_engine", e, 4))?;
                    }
                }
            }
        } else {
            let parser = parser.as_mut().unwrap();
            let mut stepper = process::TimedStepper::new(&machine(&model));
            for (index, line) in text.lines().enumerate() {
                let parsed = parser.consume(index + 1, line).map_err(|e| {
                    fail(
                        "invalid_gcode",
                        format!("G-code line {}: {e}", index + 1),
                        2,
                    )
                })?;
                for mut move_data in parsed {
                    classify_support_object(
                        &mut move_data,
                        &support_objects,
                        &mut seen_support_objects,
                    );
                    extend_model_bounds(&mut model_path_bounds_mm, &move_data);
                    for item in stepper.push(move_data) {
                        clock_end = item.started_s + item.duration_s;
                        advance_commanded(&mut sim, &item)?;
                    }
                }
            }
            for item in stepper.finish() {
                clock_end = item.started_s + item.duration_s;
                advance_commanded(&mut sim, &item)?;
            }
            timing_gaps = stepper.timing_gaps().to_vec();
            modeled_clock_end = stepper.clock();
        }
    } // unchanged fresh/text/replay execution branches
    if let Some(missing) = support_objects.difference(&seen_support_objects).next() {
        return Err(fail(
            "support_object_missing",
            format!(
                "Declared sacrificial support object {missing:?} has no deposited paths in the G-code."
            ),
            2,
        ));
    }
    if let (Some(path), Some(gcode)) = (&path, &gcode) {
        let after = if let Some((expected, max_bytes)) = emitted_binding {
            emitted_artifact(path, expected, max_bytes)?
        } else {
            artifact(path).map_err(|e| fail("changed_artifact", e.to_string(), 5))?
        };
        if after.sha256 != gcode.sha256 {
            return Err(fail(
                "changed_artifact",
                "G-code changed during simulation.",
                5,
            ));
        }
    }
    let (input_lines, issue_count, parser_issues, parse_coverage) = if let Some(parser) = &parser {
        append_opaque_scope_issues(&mut scope_issues, &parser.opaque);
        if parser.issue_count > 0 {
            scope_issues.push(json!({"code":"parser_issues","count":parser.issue_count}));
        }
        (
            parser.lines,
            parser.issue_count,
            parser.issues.clone(),
            coverage(parser),
        )
    } else {
        let p = prepared.unwrap();
        (
            p.event_count,
            p.issues.len(),
            Vec::new(),
            json!({"source":"validated_FS02_events","issues":p.issues.len(),"scope":"No legacy text-parser coverage claim."}),
        )
    };
    if let Some(share) = parse_coverage["placed_share"].as_f64()
        && share < number(&limits, &["parse_coverage_min"], 0.99)
    {
        let message = format!(
            "The parser placed {:.2}% of the file's deposited filament ({} mm unplaced, {} mm in rejected arcs; {} parser issues): the simulation would describe a different print.",
            share * 100.0,
            parse_coverage["unplaced_mm"],
            parse_coverage["arc_rejected_mm"],
            issue_count
        );
        if !options.allow_partial_parse {
            return Err(fail("incomplete_parse", message, 1));
        }
        warnings.push(json!({"code":"partial_parse","message":message}));
    }
    if !timing_gaps.is_empty() {
        scope_issues.push(json!({"code":"unresolved_timing","count":timing_gaps.len()}));
        warnings.push(json!({"code":"unresolved_timing","message":"Elapsed time is a known-interval lower bound. Thermal/pressure predictions after gaps are conditional and cannot qualify optimization."}));
    }
    if let Some(b) = &continuation_budget {
        b.checkpoint().map_err(super::checkpoint::budget_error)?;
    }
    sim.finish(clock_end)?;
    if let Some(b) = &continuation_budget {
        b.checkpoint().map_err(super::checkpoint::budget_error)?;
    }
    sim.view
        .validate_lengths()
        .map_err(|e| fail("invalid_simulation", e, 4))?;
    let trajectories = sim
        .trajectories
        .iter()
        .map(|v| [v.theta_inf, v.b, v.mu, v.c, v.lambda])
        .collect::<Vec<_>>();
    let analysis = analysis::analyse(analysis::AnalysisInput {
        view: &mut sim.view,
        limits: &limits,
        thermal_mode: &options.thermal,
        first_bottom: sim.first_bottom_mm.unwrap_or(0.0),
        max_flow: sim.max_flow,
        density_kg_m3: sim.density_kg_m3,
        compliance_scale: sim.compliance_scale,
        trajectories: &trajectories,
    })?;
    let mut sections = analysis::report_sections(
        &sim.view,
        &analysis,
        analysis::ReportInput {
            limits: &limits,
            thermal_mode: &options.thermal,
            field_active: sim.field.is_some(),
            first_bottom: sim.first_bottom_mm.unwrap_or(0.0),
            clock_end_s: clock_end,
            slicer_estimate_s: estimate,
            warnings: &warnings,
            removal: None,
        },
    );
    if sim.skipped > 0 && sim.view.region.is_none() {
        warnings.push(json!({"code":"elements_skipped","message":format!("{} elements skipped.",sim.skipped)}));
    }
    let source_model = &model["_sources"];
    let calibrated = model["calibrated"] == true;
    let overridden = model["_overridden"]
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let features_spec = options
        .features
        .as_ref()
        .or_else(|| options.context.get("features"));
    let mut located = features::evaluate(&sim.view, features_spec)?;
    let specimens = options.context["specimens"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(rows) = located["features"].as_array_mut() {
        let names = rows
            .iter()
            .filter_map(|r| r["selector"]["object"].as_str())
            .collect::<std::collections::HashSet<_>>();
        let unique = names.len();
        for row in rows {
            if let Some(object) = row["selector"]["object"].as_str().map(str::to_owned) {
                let mut matching = specimens
                    .iter()
                    .filter(|s| s["slicer_object"] == object)
                    .collect::<Vec<_>>();
                if matching.is_empty()
                    && specimens.len() == 1
                    && unique == 1
                    && object != "unlabelled"
                {
                    matching.push(&specimens[0]);
                }
                if matching.len() == 1 {
                    row["specimen"] = matching[0]["id"].clone();
                    row["selector"]["specimen"] = matching[0]["id"].clone();
                }
            }
        }
    }
    let max_pressure = sim
        .extruders
        .values()
        .map(|u| u.max_pressure_pa)
        .reduce(f64::max)
        .unwrap_or(0.0);
    let mut tools = sim.extruders.iter().collect::<Vec<_>>();
    tools.sort_by_key(|(id, _)| **id);
    let mut advance = tools
        .iter()
        .map(|(_, unit)| round(unit.pa_s, 4))
        .collect::<Vec<_>>();
    advance.sort_by(f64::total_cmp);
    advance.dedup();
    let mut flows = (0..sim.view.len())
        .filter(|&k| {
            simulation::MODEL_CODES.contains(&sim.view.cls[k]) && sim.view.flow_ratio[k] > 0.0
        })
        .map(|k| sim.view.flow_ratio[k])
        .collect::<Vec<_>>();
    flows.sort_by(f64::total_cmp);
    let mut string_diameters = sim
        .view
        .strings
        .iter()
        .filter_map(|s| s["diameter_mm"].as_f64())
        .map(|v| round(v, 4))
        .collect::<Vec<_>>();
    string_diameters.sort_by(|a, b| b.total_cmp(a));
    string_diameters.truncate(512);
    if !sim.view.strings.is_empty() {
        warnings.push(json!({"code":"predicted_travel_stringing",
            "message":format!("{} travel segments carry predicted airborne ooze. Review stringing risk before printing; these are uncalibrated segment predictions, not a count of physical hairs.", sim.view.strings.len())}));
    }
    let extrusion = json!({"pressure_advance_s":advance,
        "pressure_advance_source":tools.first().map(|(_,u)|vec![u.pa_source.clone()]),
        "melt_path_compliance_m3_pa":tools.first().map(|(_,u)|vec![u.compliance_m3_pa]),
        "compliance_source":tools.first().map(|(_,u)|vec![u.compliance_source.clone()]),
        "delivered_over_commanded":(sim.commanded_mm3>0.0).then(||round(sim.delivered_mm3/sim.commanded_mm3,4)),
        "ooze_mm3":round(sim.ooze_mm3,4),"strings":sim.view.strings.len(),"blobs":sim.view.blobs.len(),
        "carried_short_piece_mm3":round(sim.carried_mm3,3),"surge_beyond_land_mm3":round(sim.capped_mm3,3),
        "surge_beads":sim.capped_beads,"max_nozzle_pressure_mpa":round(max_pressure/1e6,3),
        "melt_c_range":if sim.view.melt_c.is_empty(){Value::Null}else{json!([round(sim.view.melt_c.iter().copied().reduce(f64::min).unwrap(),1),round(sim.view.melt_c.iter().copied().reduce(f64::max).unwrap(),1)])},
        "nozzle_mm":sim.nozzle_mm,"dynamics":options.dynamics,
        "flow_ratio_p05_p50_p95":if flows.is_empty(){Value::Null}else{json!([round(flows[flows.len()/20],3),round(flows[flows.len()/2],3),round(flows[(19*flows.len()/20).min(flows.len()-1)],3)])}});
    let physics_scope: Value =
        serde_json::from_str(f3dprintsim::PHYSICS_SCOPE_JSON).expect("shipped scope JSON");
    let mechanics = mechanical_report(&sim.view, &model, &options.context, options.loads.as_ref())?;
    let mut report = json!({
        "schema":"3dp/simulation/1","gcode":gcode,"slice_source":slice_source,
        "implementation":implementation,
        "implementation_modules":[implementation],"operating_envelope":sim.operating_envelope,
        "numerical_mode":{"thermal":options.thermal,"dynamics":options.dynamics,
            "element_mm":options.element_mm,"raster_mm":options.raster_mm},
        "model":{"name":model["name"],"calibrated":calibrated,"sources":source_model,
            "validation":model["_validation"],"calibration_overrides":model["_overridden"],
            "compliance_scale":sim.compliance_scale,"density_kg_m3":sim.density_kg_m3,"density_source":sim.density_source},
        "conditions":{"ambient_c":round(ambient,1),"ambient_source":ambient_source,"bed_c":facts["bed_c"],
            "hotend_c":facts["hotend_c"].as_f64().unwrap_or(sim.nozzle_default_c),
            "chamber_setpoint_c":facts["chamber_c"],"max_volumetric_mm3_s":sim.max_flow,
            "glass_transition_c":sim.glass_c},
        "analysis":{"region_mm":options.region,"model_path_bounds_mm":model_path_bounds_mm,
            "sacrificial_support_objects":support_objects,
            "element_mm":options.element_mm,"raster_mm":options.raster_mm,
            "margin_mm":sim.margin_mm,"lines":input_lines,"parser_issue_count":issue_count,
            "parse_coverage":parse_coverage,"parser_issues":parser_issues.iter().filter(|v|
                !v["reason"].as_str().unwrap_or("").starts_with("Unrecognized extrusion role")).take(16).collect::<Vec<_>>(),
            "roles":sim.roles_seen,"thresholds":limits},
        "extrusion":extrusion,"strings":sim.view.strings.iter().take(512).collect::<Vec<_>>(),
        "blobs":sim.view.blobs.iter().take(512).collect::<Vec<_>>(),
        "string_diameters_mm":string_diameters,
        "nub_count":mesh::support_nubs(&sim.view).len(),
        "physics_scope":physics_scope,"warnings":warnings,
        "scope":"Reduced-order prediction from the commanded toolpath only. No printer was contacted. Ranks regions for review; physical outcome requires a print (print-qa).",
        "features":located,"mechanics":mechanics,
        "context":options.context,"prediction_kind":if replay.is_some(){"retrospective_replay"}else{"prospective_model"},
        "replay":replay.as_deref().map(ReplayTimeline::report),
        "geometry_feedback":{"enabled":sim.geometry_feedback,"settled_contact_queries":sim.live_geometry.changed_contacts,
            "nozzle_contacts":sim.contact_events,"scope":"Viscous sag of completed strands feeds later support/contact queries. No full solid contact solver."}
    });
    sort_report_role_counts(&mut report);
    let section_map = sections.as_object_mut().unwrap();
    for (key, value) in section_map.iter() {
        report[key] = value.clone();
    }
    if replay.is_some() {
        report["scope"] = json!(
            "Retrospective replay using sampled conditions and estimated progress alignment; not a prospective prediction."
        );
        report["observed_condition_usage"] = json!(sim.observed_conditions);
    }
    let timing_issues = scope_issues
        .iter()
        .enumerate()
        .filter(|(_, v)| super::direct::timing_issue(v))
        .map(|(i, v)| super::direct::issue_reference(i, v))
        .collect::<Vec<_>>();
    let timing_complete = timing_gaps.is_empty() && timing_issues.is_empty();
    report["timing"] = json!({"known_time_s":modeled_clock_end,"complete":timing_complete,
        "total_time_s":timing_complete.then_some(modeled_clock_end),"unresolved":timing_gaps,"issues":[],
        "replay_clock_end_s":replay.as_ref().map(|_|clock_end),
        "scope":"TimedStepper's modeled interval sum under stated motion assumptions. Missing durations are omitted, never measured zero. Replay's sampled/aligned clock is separate; unknown motion controls prevent a total-time claim."});
    report["timing"]["issues"] = Value::Array(timing_issues);
    if !timing_complete {
        report["summary"]["simulated_print_s"] = Value::Null;
        report["summary"]["time_ratio_to_slicer"] = Value::Null;
        report["summary"]["verdict"] = json!("incomplete");
    }
    if let Some(p) = prepared {
        report["deposition_input"] = json!({"sha256":p.sha256,"identity":p.identity,
            "moves":p.moves,"accounting":p.accounting,
            "scope":"Element line indexes address this move map; origin.source_line is retained G-code provenance when available."});
        report["volume_accounting"] = p.accounting.clone();
        report["volume_accounting"]["simulated_delivered_mm3"] = if options.dynamics {
            json!(sim.delivered_mm3)
        } else {
            Value::Null
        };
        report["volume_accounting"]["engine_deposition_commanded_mm3"] = if options.dynamics {
            json!(sim.commanded_mm3)
        } else {
            Value::Null
        };
    }
    report["model_input_sha256"] = json!(
        crate::manufacturing::canonical_hash(&(
            &model,
            &settings,
            &options.context,
            &options.features,
            &options.loads
        ))
        .map_err(|e| fail("invalid_model", e.message, 2))?
    );
    study::scope_report(&mut report);
    if !scope_issues.is_empty() {
        report["model"]["calibrated"] = json!(false);
        report["execution_scope"] = json!({"complete":false,"reasons":[]});
        report["model"]["validation"]["validated"] = json!(false);
        if let Some(rows) = report["features"]["features"].as_array_mut() {
            for row in rows {
                row["validation"] =
                    json!({"validated":false,"reason":"execution_scope_incomplete"});
            }
        }
        report["summary"]["verdict"] = json!("incomplete");
    } else {
        report["execution_scope"] = json!({"complete":true,"reasons":[]});
    }
    report["execution_scope"]["reasons"] = Value::Array(scope_issues);
    if prepared.is_some() {
        report["analysis"]["direct_issues_ref"] = json!("#/execution_scope/reasons");
    }
    report["thermal_boundary_assumptions"] = if replay.is_some() {
        json!({
        "source":"observed_replay_timeline","bed_response":"sampled observed boundary where available; initial report conditions remain inputs",
        "fan_response":"sampled observed fraction where available","heater_warmup_modeled":false,
        "scope":"Observed replay boundary application is unchanged. Missing samples are not measured targets."})
    } else {
        json!({
        "source":"commanded_targets","bed_response":"instantaneous_target_model_assumption","fan_response":"instantaneous_command_model_assumption",
        "heater_warmup_modeled":false,"temperatures_measured":false,
        "scope":"Ordered targets become model boundary conditions immediately; no temperature measurement or warmup duration is inferred. Predictions after unknown waits remain conditional."})
    };
    report["evaluation_input_sha256"] = json!(crate::manufacturing::canonical_hash(&json!({
        "source":prepared.map(|p|p.sha256.as_str()),"gcode":gcode,"model":report["model_input_sha256"],
        "implementation":implementation,"conditions":report["conditions"],"numerical_mode":report["numerical_mode"],
        "thresholds":limits,"region":options.region,"max_elements":options.max_elements,"max_lines":options.max_lines,
        "execution_state":if continuation_evidence.is_some() {
            "exact_single_owner_in_memory_continuation"
        } else {
            "fresh_whole_run_no_incremental_state_reuse"
        }
    })).map_err(|e|fail("invalid_model",e.message,2))?);
    let mut eligibility_reasons = report["execution_scope"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, v)| super::direct::issue_reference(i, v))
        .collect::<Vec<_>>();
    if report["model"]["calibrated"] != true || report["model"]["validation"]["validated"] != true {
        report["model"]["calibrated"] = json!(false);
        eligibility_reasons.push(json!({"code":"final_calibration_scope_unqualified"}));
    }
    if !options.dynamics {
        eligibility_reasons.push(json!({"code":"nominal_geometry_only"}));
    }
    if sim.view.is_empty() {
        eligibility_reasons.push(json!({"code":"no_deposition"}));
    }
    report["optimizer_eligibility"] = json!({"eligible":eligibility_reasons.is_empty(),"reasons":[],
        "scope":"Final calibration and execution scope only; feature feasibility and authority gates remain consumers' responsibility."});
    report["optimizer_eligibility"]["reasons"] = Value::Array(eligibility_reasons);
    // Scope checking can revoke an otherwise admitted calibration for this
    // feature set, numerical mode or operating range. Derive capability labels
    // from that final decision, retaining the registry's numerical/source
    // evidence instead of leaving an earlier L3 label on a downgraded report.
    report["capabilities"] = json!(maturity::registry(
        overridden,
        report["model"]["calibrated"] == true,
        std::iter::empty()
    ));
    if let Some((cursor, prefix, binding, timing)) = continuation_evidence {
        // Physical observables describe the same experiment, but the evaluation
        // identity explicitly distinguishes continuation from fresh execution.
        // Neither identity asserts edited-prefix or approximate cache reuse.
        report["checkpoint"] = json!({"mode":"exact_owned_timed_prefix", "resumed_after_timed_moves":cursor,
            "prefix_sha256":prefix,"input_binding_sha256":binding,"timing_sha256":timing,
            "storage":"single_owner_in_memory","edited_suffix_reuse":false,
            "memory_scope":"retained checkpoint admission; ongoing Engine growth and finalization use existing element/host bounds"});
    }
    if let Some(b) = &continuation_budget {
        b.checkpoint().map_err(super::checkpoint::budget_error)?;
    }
    Ok(super::checkpoint::Progress::Complete(SimResult {
        view: sim.view,
        report,
    }))
}

impl SimResult {
    pub fn write_output(&mut self, options: &OutputOptions) -> Result<OutputResult, SimFailure> {
        let directory = &options.directory;
        if directory.exists() && !directory.is_dir() {
            return Err(fail(
                "not_a_directory",
                format!("{} exists and is not a directory.", directory.display()),
                2,
            ));
        }
        if directory.exists()
            && !options.force
            && fs::read_dir(directory)
                .map_err(|e| fail("output_failed", e.to_string(), 4))?
                .next()
                .is_some()
        {
            return Err(fail(
                "output_exists",
                format!(
                    "{} already holds files; outputs are never overwritten.",
                    directory.display()
                ),
                5,
            ));
        }
        fs::create_dir_all(directory).map_err(|e| fail("output_failed", e.to_string(), 4))?;
        if options.force {
            for name in [
                "simulation.json",
                "physics-scope.json",
                "print.mesh",
                "print-removed.mesh",
                "beads.ply",
            ] {
                let path = directory.join(name);
                if path.exists() {
                    fs::remove_file(&path).map_err(|e| fail("output_failed", e.to_string(), 4))?;
                }
            }
            let photo = directory.join("photo");
            if photo.is_dir() {
                fs::remove_dir_all(photo).map_err(|e| fail("output_failed", e.to_string(), 4))?;
            }
        }
        if self.view.is_empty() {
            return Err(fail(
                "empty_simulation",
                "No deposited elements were simulated; this is not a passing print assessment.",
                1,
            ));
        }
        let mut warnings = self.report["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut meshes = serde_json::Map::new();
        if !options.no_mesh {
            let planned = mesh::count_rendered_elements(&self.view, mesh::Supports::Keep).max(
                mesh::count_rendered_elements(&self.view, mesh::Supports::Removed),
            );
            if planned > options.mesh_max_elements {
                warnings.push(json!({"code":"mesh_skipped","message":format!("{planned} mesh elements (visible, buried and nubs) exceed --mesh-max-elements {}; no mesh was written. Pass --region around the detail.",options.mesh_max_elements)}));
            } else {
                let source = self.report["gcode"]["path"].as_str().ok_or_else(|| {
                    fail("invalid_simulation", "Missing G-code artifact path.", 4)
                })?;
                let text = fs::read_to_string(source)
                    .map_err(|e| fail("missing_file", e.to_string(), 2))?;
                let (settings, _) = input::gcode_settings(&text);
                let colour = options
                    .colour
                    .as_deref()
                    .or_else(|| settings.get("filament_colour").map(String::as_str))
                    .or_else(|| settings.get("extruder_colour").map(String::as_str));
                if options.colour.is_none() {
                    let used = (0..self.view.len())
                        .filter(|&k| simulation::MODEL_CODES.contains(&self.view.cls[k]))
                        .filter_map(|k| self.view.tool.get(k).copied())
                        .collect::<BTreeSet<_>>();
                    let unknown = used
                        .into_iter()
                        .filter(|&tool| !mesh::tool_colour_known(colour, tool))
                        .collect::<BTreeSet<_>>();
                    if !unknown.is_empty() {
                        warnings.push(json!({"code":"tool_colour_unknown",
                            "message":format!("G-code uses model tools {unknown:?} without matching filament colours; their simulated surface uses the fallback colour. Provide the actual palette or a single --colour override.")}));
                    }
                }
                let kept = directory.join("print.mesh");
                let header = mesh::write_print_mesh(
                    &self.view,
                    &kept,
                    colour,
                    mesh::Supports::Keep,
                    false,
                    6,
                    false,
                    None,
                    None,
                )?;
                let mut reference = serde_json::to_value(
                    artifact(&kept).map_err(|e| fail("mesh_write_failed", e.to_string(), 4))?,
                )
                .map_err(|e| fail("mesh_write_failed", e.to_string(), 4))?;
                for key in ["vertices", "strings", "blobs"] {
                    reference[key] = header[key].clone();
                }
                meshes.insert("kept".into(), reference);
                if self.view.cls.iter().any(|v| SUPPORT_CODES.contains(v)) {
                    let removed = directory.join("print-removed.mesh");
                    let header = mesh::write_print_mesh(
                        &self.view,
                        &removed,
                        colour,
                        mesh::Supports::Removed,
                        false,
                        6,
                        false,
                        None,
                        None,
                    )?;
                    let mut reference = serde_json::to_value(
                        artifact(&removed)
                            .map_err(|e| fail("mesh_write_failed", e.to_string(), 4))?,
                    )
                    .map_err(|e| fail("mesh_write_failed", e.to_string(), 4))?;
                    for key in ["vertices", "nubs"] {
                        reference[key] = header[key].clone();
                    }
                    meshes.insert("removed".into(), reference);
                }
                if options.ply {
                    let path = directory.join("beads.ply");
                    let stats = ply::write_ply(&self.view, &path)?;
                    let mut reference = serde_json::to_value(
                        artifact(&path).map_err(|e| fail("mesh_write_failed", e.to_string(), 4))?,
                    )
                    .map_err(|e| fail("mesh_write_failed", e.to_string(), 4))?;
                    if let Some(fields) = stats.as_object() {
                        for (key, value) in fields {
                            reference[key] = value.clone();
                        }
                    }
                    meshes.insert("ply".into(), reference);
                }
            }
        }
        self.report["meshes"] = Value::Object(meshes.clone());
        self.report["warnings"] = json!(warnings);
        let scope = &self.report["physics_scope"];
        let mut scope_record = json!({"schema":"3dp/physics-scope/1","source":self.report["gcode"],
            "model":self.report["model"]["name"],"calibrated":self.report["model"]["calibrated"]});
        if let Some(rows) = scope.as_object() {
            for (key, value) in rows {
                scope_record[key] = value.clone();
            }
        }
        scope_record["capabilities"] = json!(
            self.report["capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| json!({"id":item["id"],"level":item["level"],"model":item["model"]}))
                .collect::<Vec<_>>()
        );
        let scope_path = directory.join("physics-scope.json");
        write_json(&scope_path, &scope_record)
            .map_err(|e| fail("output_failed", e.to_string(), 4))?;
        let report_path = directory.join("simulation.json");
        write_json(&report_path, &self.report)
            .map_err(|e| fail("output_failed", e.to_string(), 4))?;
        let hotspots = self.report["hotspots"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        let mut selected = Vec::new();
        for row in &hotspots {
            if seen.insert(row["kind"].as_str().unwrap_or("").to_owned()) {
                selected.push(row.clone());
            }
            if selected.len() >= 8 {
                break;
            }
        }
        for row in &hotspots {
            if selected.len() >= 8 {
                break;
            }
            if !selected.contains(row) {
                selected.push(row.clone());
            }
        }
        let maturity = self.report["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| Some((item["id"].as_str()?.to_owned(), item["level"].clone())))
            .collect::<serde_json::Map<_, _>>();
        let absolute = directory
            .canonicalize()
            .map_err(|e| fail("output_failed", e.to_string(), 4))?;
        let bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("3dp"));
        let mut next = Vec::new();
        if meshes.contains_key("kept") {
            next.push(json!({"argv":[bin.to_string_lossy(),"simulate","render",absolute.to_string_lossy(),"--design","<design.stl>"],
                "effect":"Photograph the simulated print beside the design with the same camera and light."}));
        }
        if meshes.contains_key("removed") {
            next.push(json!({"argv":[bin.to_string_lossy(),"simulate","render",absolute.to_string_lossy(),"--supports","removed","--views","under,detail"],
                "effect":"See the support scars and nubs left after removal."}));
        }
        let payload = json!({"directory":absolute,"report":artifact(&report_path).map_err(|e|fail("output_failed",e.to_string(),4))?,
            "physics_scope":artifact(&scope_path).map_err(|e|fail("output_failed",e.to_string(),4))?,
            "meshes":meshes,"conditions":self.report["conditions"],"model":{
                "name":self.report["model"]["name"],"calibrated":self.report["model"]["calibrated"],
                "compliance_scale":self.report["model"]["compliance_scale"],"validation":self.report["model"]["validation"]},
            "operating_envelope":self.report["operating_envelope"],"numerical_mode":self.report["numerical_mode"],
            "summary":self.report["summary"],"appearance":self.report["appearance"],"extrusion":self.report["extrusion"],
            "dimensions":self.report["dimensions"],"hotspots":selected,"features":self.report["features"],
            "mechanics":self.report["mechanics"],"geometry_feedback":self.report["geometry_feedback"],
            "support_contacts":self.report["support_contacts"].as_array().into_iter().flatten().take(5).collect::<Vec<_>>(),
            "maturity":maturity,"next":next});
        Ok(OutputResult { payload, warnings })
    }
}

#[cfg(test)]
mod report_role_order_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn report_role_counts_sort_without_changing_counts_or_other_report_bytes() {
        let rows = [
            ("Bottom surface", 18usize),
            ("Top surface", 28),
            ("Outer wall", 8),
            ("Zero count", 0),
            ("Maximum count", usize::MAX),
        ];
        let expected = json!(rows.iter().copied().collect::<BTreeMap<_, _>>());
        let expected_bytes = serde_json::to_vec(&expected).unwrap();
        for reverse in [false, true] {
            let ordered: Vec<_> = if reverse {
                rows.iter().copied().rev().collect()
            } else {
                rows.to_vec()
            };
            // Actual Engine map representation, plus deterministic adversarial
            // insertion orders so this test cannot pass by lucky hash order.
            let hashed: HashMap<String, usize> =
                ordered.iter().map(|&(k, v)| (k.into(), v)).collect();
            let inserted: serde_json::Map<String, Value> =
                ordered.iter().map(|&(k, v)| (k.into(), json!(v))).collect();
            for roles in [json!(&hashed), Value::Object(inserted)] {
                let mut report = json!({"analysis":{"roles":roles,
                    "thresholds":{"z":-0.0,"a":1.0}},"physical":[3.0,1.0,-0.0]});
                let other_bytes =
                    serde_json::to_vec(&(&report["analysis"]["thresholds"], &report["physical"]))
                        .unwrap();
                sort_report_role_counts(&mut report);
                assert_eq!(
                    serde_json::to_vec(&report["analysis"]["roles"]).unwrap(),
                    expected_bytes
                );
                assert_eq!(
                    serde_json::to_vec(&(&report["analysis"]["thresholds"], &report["physical"],))
                        .unwrap(),
                    other_bytes
                );
                assert_eq!(hashed.len(), rows.len());
                assert!(rows.iter().all(|&(k, count)| hashed[k] == count));
            }
        }
        let mut empty = json!({"analysis":{"roles":{}}});
        let before = serde_json::to_vec(&empty).unwrap();
        sort_report_role_counts(&mut empty);
        assert_eq!(serde_json::to_vec(&empty).unwrap(), before);
    }
}

#[cfg(test)]
mod opaque_scope_order_tests {
    use super::*;

    #[test]
    fn opaque_suffix_preserves_counts_and_prefix_across_reversed_insertion_orders() {
        let prefix = vec![
            json!({"code":"prior_condition","command":"ZZZ","value":-0.0}),
            json!({"code":"opaque_effect","command":"PRINT_START","count":41}),
        ];
        let prefix_bytes = serde_json::to_vec(&prefix).unwrap();
        let mut expected = prefix.clone();
        expected.extend([
            json!({"code":"opaque_effect","command":"PRINT_END","count":1}),
            json!({"code":"opaque_effect","command":"PRINT_START","count":2}),
        ]);
        let expected_bytes = serde_json::to_vec(&expected).unwrap();
        for commands in [
            ["PRINT_START", "PRINT_END", "PRINT_START"],
            ["PRINT_END", "PRINT_START", "PRINT_START"],
        ] {
            let mut parser = Parser::new(0.5, 0.01, 8).unwrap();
            for (line, command) in commands.into_iter().enumerate() {
                parser.consume(line + 1, command).unwrap();
            }
            assert_eq!(parser.opaque.len(), 2);
            assert_eq!(parser.opaque["PRINT_START"], 2);
            assert_eq!(parser.opaque["PRINT_END"], 1);
            let mut issues = prefix.clone();
            append_opaque_scope_issues(&mut issues, &parser.opaque);
            assert_eq!(serde_json::to_vec(&issues).unwrap(), expected_bytes);
            assert_eq!(
                serde_json::to_vec(&issues[..prefix.len()]).unwrap(),
                prefix_bytes
            );
            // Force unsorted input independently of the HashMap's random seed.
            // Reuse its real parser keys/counts without a copied entry container.
            let mut reversed = prefix.clone();
            append_opaque_scope_issues(
                &mut reversed,
                ["PRINT_START", "PRINT_END"]
                    .into_iter()
                    .map(|name| parser.opaque.get_key_value(name).unwrap()),
            );
            assert_eq!(serde_json::to_vec(&reversed).unwrap(), expected_bytes);
            assert_eq!(parser.opaque["PRINT_START"], 2);
            assert_eq!(parser.opaque["PRINT_END"], 1);
        }
        let empty = Parser::new(0.5, 0.01, 8).unwrap();
        let mut unchanged = prefix;
        append_opaque_scope_issues(&mut unchanged, &empty.opaque);
        assert_eq!(serde_json::to_vec(&unchanged).unwrap(), prefix_bytes);
    }
}
