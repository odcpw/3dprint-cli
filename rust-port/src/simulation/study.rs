//! Bounded physical-parameter studies and validation-scope checks.

use super::SimFailure;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

fn failure(code: &'static str, message: impl Into<String>, exit_code: i32) -> SimFailure {
    SimFailure::new(code, message, exit_code)
}

pub fn get<'a>(model: &'a Value, dotted: &str) -> Result<&'a Value, SimFailure> {
    let mut node = model;
    let mut remaining = dotted;
    while !remaining.is_empty() {
        let map = node.as_object().ok_or_else(|| {
            failure(
                "unknown_parameter",
                format!("Unknown model parameter {dotted}"),
                2,
            )
        })?;
        let key = map
            .keys()
            .filter(|key| remaining == key.as_str() || remaining.starts_with(&format!("{key}.")))
            .max_by_key(|key| key.len())
            .ok_or_else(|| {
                failure(
                    "unknown_parameter",
                    format!("Unknown model parameter {dotted}"),
                    2,
                )
            })?;
        node = &map[key];
        remaining = if remaining.len() == key.len() {
            ""
        } else {
            &remaining[key.len() + 1..]
        };
    }
    Ok(node)
}

pub fn put(model: &mut Value, dotted: &str, value: Value) -> Result<(), SimFailure> {
    let mut node = model;
    let mut remaining = dotted;
    loop {
        let map = node.as_object_mut().ok_or_else(|| {
            failure(
                "unknown_parameter",
                format!("Unknown model parameter {dotted}"),
                2,
            )
        })?;
        let key = map
            .keys()
            .filter(|key| remaining == key.as_str() || remaining.starts_with(&format!("{key}.")))
            .max_by_key(|key| key.len())
            .cloned()
            .ok_or_else(|| {
                failure(
                    "unknown_parameter",
                    format!("Unknown model parameter {dotted}"),
                    2,
                )
            })?;
        if remaining.len() == key.len() {
            map.insert(key, value);
            return Ok(());
        }
        remaining = &remaining[key.len() + 1..];
        node = map.get_mut(&key).unwrap();
    }
}

pub fn identity(context: &Value) -> Value {
    let printer = &context["printer"];
    let material = &context["material"];
    let printer_name = if printer.is_object() {
        printer.get("machine").cloned().unwrap_or(Value::Null)
    } else {
        printer.clone()
    };
    let nozzle = context
        .get("nozzle_mm")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| printer.get("physical_nozzle_mm").cloned())
        .unwrap_or(Value::Null);
    let (material_name, spool) = if material.is_object() {
        let mut m = serde_json::Map::new();
        for key in ["polymer", "brand", "colour", "lot"] {
            m.insert(
                key.into(),
                material.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        let name = if material["polymer"].is_null() {
            Value::Null
        } else {
            Value::Object(m)
        };
        let spool = context
            .get("spool")
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            .cloned()
            .or_else(|| material.get("spool_id").cloned())
            .unwrap_or(Value::Null);
        (name, spool)
    } else {
        (
            material.clone(),
            context.get("spool").cloned().unwrap_or(Value::Null),
        )
    };
    json!({"printer":printer_name,"material":material_name,"spool":spool,"nozzle_mm":nozzle})
}

pub fn scores(rows: &[Value]) -> Option<Value> {
    if rows.is_empty() {
        return None;
    }
    let z: Vec<f64> = rows
        .iter()
        .map(|r| {
            let (predicted, measured, sigma) = (
                r["predicted"].as_f64()?,
                r["measured"].as_f64()?,
                r["uncertainty"].as_f64()?,
            );
            (predicted.is_finite() && measured.is_finite() && sigma.is_finite() && sigma > 0.0)
                .then_some((predicted - measured) / sigma)
        })
        .collect::<Option<_>>()?;
    Some(json!({"measurements":rows.len(),
        "weighted_rmse":(z.iter().map(|v|v*v).sum::<f64>()/z.len() as f64).sqrt(),
        "max_standardized_error":z.iter().copied().map(f64::abs).fold(0.0,f64::max),
        "mean_standardized_bias":z.iter().sum::<f64>()/z.len() as f64}))
}

fn verified_path(reference: &Value) -> Result<std::path::PathBuf, SimFailure> {
    let item: crate::evidence::Artifact =
        serde_json::from_value(reference.clone()).map_err(|_| {
            failure(
                "missing_artifact",
                "Expected a path and SHA-256 reference.",
                2,
            )
        })?;
    crate::evidence::verify(&item).map_err(|_| {
        failure(
            "artifact_changed",
            format!("Artifact changed: {}", item.path.display()),
            5,
        )
    })
}
fn verified_doc(reference: &Value) -> Result<Value, SimFailure> {
    let path = verified_path(reference)?;
    let raw = std::fs::read(path).map_err(|e| failure("missing_artifact", e.to_string(), 2))?;
    serde_json::from_slice(&raw).map_err(|e| failure("invalid_calibration", e.to_string(), 2))
}

/// Small, deterministic projection of a complete simulator report. The full
/// options and exact input artifacts remain in the companion replay record.
pub fn replay_projection(report: &Value) -> Value {
    json!({"schema":"3dp/sim-study-case-report/1",
        "gcode":report["gcode"],"implementation":report["implementation"],
        "model_input_sha256":report["model_input_sha256"],
        "evaluation_input_sha256":report["evaluation_input_sha256"],
        "numerical_mode":report["numerical_mode"],
        "operating_envelope":report["operating_envelope"],
        "execution_scope":report["execution_scope"],"features":report["features"]})
}

fn rows_from_report(cases: &[Value], reports: &[Value]) -> Result<Vec<Value>, SimFailure> {
    let mut rows = Vec::new();
    for (index, (case, report)) in cases.iter().zip(reports).enumerate() {
        let features = report["features"]["features"].as_array().ok_or_else(|| {
            failure(
                "calibration_evidence_mismatch",
                "Replay report lacks located features.",
                5,
            )
        })?;
        let observations = case["observations"].as_array().ok_or_else(|| {
            failure(
                "calibration_evidence_mismatch",
                "Study case lacks observations.",
                5,
            )
        })?;
        for observation in observations {
            let id = observation["feature"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    failure(
                        "calibration_evidence_mismatch",
                        "Observation lacks a feature ID.",
                        5,
                    )
                })?;
            let matches = features
                .iter()
                .filter(|feature| feature["id"] == id)
                .collect::<Vec<_>>();
            if matches.len() != 1 || matches[0]["unit"] != observation["unit"] {
                return Err(failure(
                    "calibration_evidence_mismatch",
                    format!("Replay feature or unit differs: {id}"),
                    5,
                ));
            }
            let _ = finite(&matches[0]["value"], "replayed prediction", false)?;
            let measured = finite(&observation["value"], "replayed measurement", false)?;
            let sigma = finite(&observation["uncertainty"], "replayed uncertainty", true)?;
            let mut row = observation.clone();
            row["case"] = json!(index);
            row["measured"] = json!(measured);
            row["uncertainty"] = json!(sigma);
            row["group"] = case["group"].clone();
            row["split"] = case["split"].clone();
            row["predicted"] = matches[0]["value"].clone();
            rows.push(row);
        }
    }
    Ok(rows)
}

/// Rebuild both prediction columns from hash-verified simulator feature reports
/// and the source study observations. This proves software row lineage, not
/// physical authenticity or that archived reports were independently rerun.
fn rederive_study_rows(
    validation: &Value,
    inputs: &Value,
    policy: &Value,
) -> Result<Option<(Vec<Value>, Vec<Value>)>, SimFailure> {
    let replay = &validation["replay"];
    if replay.is_null() {
        return Ok(None);
    }
    let mismatch = |message| failure("calibration_evidence_mismatch", message, 5);
    if replay["schema"] != "3dp/sim-study-replay/1" {
        return Err(mismatch("Unrecognized study replay record."));
    }
    let options: crate::sim_engine::run::SimOptions =
        serde_json::from_value(replay["options"].clone())
            .map_err(|_| mismatch("Study replay lacks complete simulation options."))?;
    if options.model_value.is_some() || options.calibration.is_some() {
        return Err(mismatch(
            "Study replay may not carry an injected model or calibration.",
        ));
    }
    let thresholds = options
        .thresholds
        .clone()
        .unwrap_or_else(|| options.root.join("profiles/thresholds-default.toml"));
    if verified_path(&replay["thresholds"])?
        != thresholds
            .canonicalize()
            .map_err(|_| mismatch("Study thresholds disappeared."))?
    {
        return Err(mismatch("Study thresholds path changed."));
    }
    if let Some(path) = options.printer_state.as_deref() {
        let expected = path
            .canonicalize()
            .map_err(|_| mismatch("Study printer state disappeared."))?;
        if verified_path(&replay["printer_state"])? != expected {
            return Err(mismatch("Study printer-state reference changed."));
        }
    } else if !replay["printer_state"].is_null() {
        return Err(mismatch("Study printer-state reference changed."));
    }
    let cases = inputs["cases"]
        .as_array()
        .ok_or_else(|| mismatch("Study cases missing."))?;
    let entries = replay["cases"]
        .as_array()
        .ok_or_else(|| mismatch("Study replay cases missing."))?;
    if cases.is_empty()
        || cases.len() != entries.len()
        || cases.len() > policy["max_cases"].as_u64().unwrap_or(0) as usize
    {
        return Err(mismatch("Study replay case count changed."));
    }
    let mut baseline_reports = Vec::with_capacity(cases.len());
    let mut candidate_reports = Vec::with_capacity(cases.len());
    for (case, entry) in cases.iter().zip(entries) {
        if case["gcode"] != entry["gcode"] {
            return Err(mismatch("Study replay G-code identity changed."));
        }
        let _ = verified_path(&case["gcode"])?;
        let baseline = verified_doc(&entry["baseline_report"])?;
        let candidate = verified_doc(&entry["candidate_report"])?;
        for report in [&baseline, &candidate] {
            if report["schema"] != "3dp/sim-study-case-report/1"
                || report["gcode"] != case["gcode"]
                || report["implementation"] != validation["implementation"]
                || report["execution_scope"]["complete"] != true
                || report["evaluation_input_sha256"]
                    .as_str()
                    .is_none_or(|sha| sha.len() != 64)
                || report["model_input_sha256"]
                    .as_str()
                    .is_none_or(|sha| sha.len() != 64)
                || report["numerical_mode"]["thermal"] != json!(options.thermal)
                || report["numerical_mode"]["dynamics"] != json!(options.dynamics)
                || report["numerical_mode"]["element_mm"] != json!(options.element_mm)
                || report["numerical_mode"]["raster_mm"] != json!(options.raster_mm)
            {
                return Err(mismatch(
                    "Study replay report identity or numerical mode changed.",
                ));
            }
        }
        baseline_reports.push(baseline);
        candidate_reports.push(candidate);
    }
    let baseline_rows = rows_from_report(cases, &baseline_reports)?;
    let candidate_rows = rows_from_report(cases, &candidate_reports)?;
    if validation["baseline_rows"] != json!(baseline_rows)
        || validation["rows"] != json!(candidate_rows)
    {
        return Err(mismatch(
            "Study rows differ from source observations and replayed feature reports.",
        ));
    }
    Ok(Some((baseline_rows, candidate_rows)))
}

/// Explicit, potentially expensive software check. Re-executes every saved
/// baseline/candidate case under the frozen options and compares the complete
/// feature projections; ordinary model loading only recomputes rows from
/// hash-verified archived reports.
/// The caller supplies both models: passing proves replay for those values,
/// not their derivation from the calibration's declared model and parameters.
/// This verifier never promotes physical calibration or optimizer eligibility.
pub fn verify_study_engine_replay(
    validation: &Value,
    inputs: &Value,
    policy: &Value,
    base_model: &Value,
    candidate_model: &Value,
) -> Result<Value, SimFailure> {
    rederive_study_rows(validation, inputs, policy)?.ok_or_else(|| {
        failure(
            "calibration_evidence_mismatch",
            "Study has no replay record.",
            5,
        )
    })?;
    let options: crate::sim_engine::run::SimOptions =
        serde_json::from_value(validation["replay"]["options"].clone()).map_err(|_| {
            failure(
                "calibration_evidence_mismatch",
                "Study replay options changed.",
                5,
            )
        })?;
    let cases = inputs["cases"].as_array().unwrap();
    let records = validation["replay"]["cases"].as_array().unwrap();
    for (case, record) in cases.iter().zip(records) {
        let source = verified_path(&case["gcode"])?;
        for (model, key) in [
            (base_model, "baseline_report"),
            (candidate_model, "candidate_report"),
        ] {
            let mut configured = options.clone();
            configured.model_value = Some(model.clone());
            configured.context = case["context"].clone();
            configured.features = case.get("features").cloned();
            let actual =
                replay_projection(&crate::sim_engine::run::run(&source, &configured)?.report);
            let archived = verified_doc(&record[key])?;
            if actual != archived {
                return Err(failure(
                    "calibration_evidence_mismatch",
                    "Fresh simulator result differs from the bound study report.",
                    5,
                ));
            }
        }
    }
    Ok(json!({"verified":true,"cases":cases.len(),
        "scope":"Exact software simulation replay; physical measurement authenticity remains unreviewed."}))
}

fn same_support_identity(case: &Value, baseline: &Value) -> bool {
    fn names(value: Option<&Value>) -> Option<BTreeSet<&str>> {
        match value {
            None | Some(Value::Null) => Some(BTreeSet::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().filter(|name| !name.is_empty()))
                .collect(),
            Some(_) => None,
        }
    }
    let analysis = baseline.pointer("/analysis/sacrificial_support_objects");
    let original = baseline.pointer("/context/sacrificial_support_objects");
    let frozen = names(analysis.or(original));
    frozen.is_some()
        && (analysis.is_none() || original.is_none() || names(analysis) == names(original))
        && frozen == names(case.pointer("/context/sacrificial_support_objects"))
}

fn captured_telemetry_bound(reference: &Value, capture: &Value) -> bool {
    let Ok(path) = verified_path(reference) else {
        return false;
    };
    let Some(run_dir) = path.parent() else {
        return false;
    };
    let Some(runs_dir) = run_dir.parent() else {
        return false;
    };
    let Some(store) = runs_dir.parent() else {
        return false;
    };
    if path.file_name().is_none_or(|name| name != "run.json")
        || runs_dir.file_name().is_none_or(|name| name != "runs")
        || run_dir.file_name().and_then(|name| name.to_str()) != capture["id"].as_str()
        || capture["schema"] != "3dp/capture-run/1"
        || capture["quality"]["invalid_journal_lines"]
            .as_array()
            .is_none_or(|lines| !lines.is_empty())
    {
        return false;
    }
    let Some(refs) = capture["telemetry"]
        .as_array()
        .filter(|refs| !refs.is_empty())
    else {
        return false;
    };
    let Ok(run_dir) = run_dir.canonicalize() else {
        return false;
    };
    refs.iter().all(|item| {
        crate::capture::store::resolve_ref(item, store)
            .ok()
            .is_some_and(|file| {
                file.parent() == Some(run_dir.join("telemetry").as_path())
                    && file
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".jsonl") || name.ends_with(".jsonl.gz"))
                    && file.metadata().is_ok_and(|meta| meta.len() > 0)
            })
    })
}

fn source_linked_observations(cases: &[Value], evidence: &[Value]) -> bool {
    !cases.is_empty()
        && !evidence.is_empty()
        && cases.iter().all(|case| {
            let Some(rows) = case["observations"]
                .as_array()
                .filter(|rows| !rows.is_empty())
            else {
                return false;
            };
            let Some(refs) = case["evidence"].as_array().filter(|refs| !refs.is_empty()) else {
                return false;
            };
            let Some(capture) = case
                .get("capture_record")
                .and_then(|reference| verified_doc(reference).ok())
            else {
                return false;
            };
            let docs = refs
                .iter()
                .filter(|reference| evidence.contains(reference))
                .filter_map(|reference| verified_doc(reference).ok())
                .filter(|doc| {
                    doc["schema"] == "3dp/capture-observation/1"
                        && doc["run"] == capture["id"]
                        && doc["data"]["schema"] == "3dp/print-observation/1"
                })
                .collect::<Vec<_>>();
            rows.iter().all(|row| {
                docs.iter().any(|doc| {
                    doc["data"]["observations"]
                        .as_array()
                        .is_some_and(|observations| {
                            observations.iter().any(|observed| {
                                observed["feature"] == row["feature"]
                                    && observed["value"] == row["value"]
                                    && observed["unit"] == row["unit"]
                                    && observed["uncertainty"] == row["uncertainty"]
                                    && observed["photos"]
                                        .as_array()
                                        .is_some_and(|photos| !photos.is_empty())
                            })
                        })
                })
            })
        })
}

#[cfg(test)]
mod lineage_tests {
    use super::source_linked_observations;
    use serde_json::json;

    #[test]
    fn measured_case_rows_require_verified_capture_observation() {
        let root =
            std::env::temp_dir().join(format!("3dp-study-observation-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let capture_path = root.join("run.json");
        std::fs::write(&capture_path, b"{\"id\":\"run-1\"}").unwrap();
        let capture = json!(crate::evidence::artifact(&capture_path).unwrap());
        let observation_path = root.join("observation.json");
        let doc = json!({"schema":"3dp/capture-observation/1","run":"run-1",
            "data":{"schema":"3dp/print-observation/1","observations":[{
                "feature":"width","value":10.0,"unit":"mm","uncertainty":0.1,
                "photos":["photo-1"]}]}});
        std::fs::write(&observation_path, serde_json::to_vec(&doc).unwrap()).unwrap();
        let reference = json!(crate::evidence::artifact(&observation_path).unwrap());
        let mut case = json!({"capture_record":capture,"evidence":[reference],
            "observations":[{"feature":"width","value":10.0,"unit":"mm",
                "uncertainty":0.1}]});
        assert!(source_linked_observations(
            &[case.clone()],
            &[reference.clone()]
        ));
        case["observations"][0]["value"] = json!(10.5);
        assert!(!source_linked_observations(&[case], &[reference.clone()]));
        assert!(!source_linked_observations(&[], &[reference.clone()]));
        assert!(!source_linked_observations(
            &[json!({"evidence":[reference]})],
            &[]
        ));
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// A caller flag cannot prove prospectivity; all three capture artifacts must verify and agree.
pub fn prospective_case(case: &Value) -> bool {
    let Some(capture) = case
        .get("capture_record")
        .and_then(|r| verified_doc(r).ok())
    else {
        return false;
    };
    let Some(prepared) = case
        .get("prepared_input")
        .and_then(|r| verified_doc(r).ok())
    else {
        return false;
    };
    let Some(baseline) = case
        .get("before_print_prediction")
        .and_then(|r| verified_doc(r).ok())
    else {
        return false;
    };
    let digest = &case["gcode"]["sha256"];
    captured_telemetry_bound(&case["capture_record"], &capture)
        && capture["state"] == "captured"
        && capture["quality"]["complete_telemetry"] == true
        && capture["quality"]["gcode_changed"] != true
        && capture["quality"]["reconnect_identity_unconfirmed"] != true
        && capture["gcode"]["sha256"] == prepared["gcode"]["sha256"]
        && prepared["gcode"]["sha256"] == baseline["gcode"]["sha256"]
        && baseline["gcode"]["sha256"] == *digest
        && prepared["prediction_before_print"]["sha256"]
            == case["before_print_prediction"]["sha256"]
        && prepared["meta"]["unix_ns"]
            .as_i64()
            .zip(capture["meta"]["first_seen"]["unix_ns"].as_i64())
            .is_some_and(|(a, b)| a < b)
        && baseline["prediction_kind"] != "retrospective_replay"
        && same_support_identity(case, &baseline)
}

/// Apply hash-bound candidate calibration and recheck its independent validation evidence.
/// The current Rust implementation signature and learning policy come from the simulator driver.
pub fn checked_calibration(
    path: &Path,
    model: &mut Value,
    context: &Value,
    implementation: &Value,
    policy: &Value,
) -> Result<(Value, Value), SimFailure> {
    let raw = std::fs::read(path).map_err(|e| failure("missing_file", e.to_string(), 2))?;
    let doc: Value = serde_json::from_slice(&raw)
        .map_err(|e| failure("invalid_calibration", e.to_string(), 2))?;
    if doc["schema"] != "3dp/sim-calibration/1" {
        return Err(failure(
            "invalid_calibration",
            "Wrong calibration schema.",
            2,
        ));
    }
    let _ = verified_path(&doc["model"])?;
    let validation = verified_doc(&doc["validation"])?;
    if doc["model"]["sha256"] != model["_sources"]["model"]["sha256"] {
        return Err(failure(
            "calibration_model_mismatch",
            "Calibration describes a different base model.",
            5,
        ));
    }
    let inputs = verified_doc(&validation["input"])?;
    let evidence = validation["evidence"].as_array();
    if let Some(evidence) = evidence {
        for item in evidence {
            let _ = verified_path(item)?;
        }
    }
    let mut expected = serde_json::Map::new();
    if let Some(parameters) = validation["parameters"].as_array() {
        for item in parameters {
            let key = item["path"].as_str().ok_or_else(|| {
                failure(
                    "calibration_evidence_mismatch",
                    "Missing parameter path.",
                    5,
                )
            })?;
            expected.insert(key.into(), item["value"].clone());
        }
    }
    if Value::Object(expected.clone()) != doc["parameters"] || doc["scope"] != validation["scope"] {
        return Err(failure(
            "calibration_evidence_mismatch",
            "Profile parameters or scope differ from its validation.",
            5,
        ));
    }
    let mut reasons = validation["reasons"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let cases = inputs["cases"].as_array();
    if cases
        .zip(evidence)
        .is_none_or(|(cases, evidence)| !source_linked_observations(cases, evidence))
    {
        reasons.push(json!("verified_observation_lineage_missing"));
    }
    let replayed = rederive_study_rows(&validation, &inputs, policy)?;
    if replayed.is_none() {
        reasons.push(json!("validation_rows_not_rederived"));
    }
    // Hashes and software row derivation cannot establish that synthetic or
    // operator-authored measurements came from a physical printed specimen.
    reasons.push(json!("physical_measurement_review_missing"));
    if validation["policy"] != *policy {
        reasons.push(json!("learning_policy_changed"));
    }
    if identity(context) != doc["scope"] {
        reasons.push(json!("current_context_outside_validation_scope"));
    }
    if validation["implementation"] != *implementation {
        reasons.push(json!("solver_implementation_changed"));
    }
    let physical = context["physics_profiles"]
        .as_array()
        .map(|a| a.iter().map(|r| r["sha256"].clone()).collect::<Vec<_>>())
        .unwrap_or_default();
    if validation["physics_profiles"] != json!(physical) {
        reasons.push(json!("physical_input_profiles_changed"));
    }
    for (key, value) in &expected {
        let v = finite(value, "calibration parameter", false)?;
        put(model, key, json!(v))?;
    }
    let rows = replayed
        .as_ref()
        .map(|(_, rows)| rows.clone())
        .unwrap_or_else(|| validation["rows"].as_array().cloned().unwrap_or_default());
    let held = rows
        .iter()
        .filter(|r| r["split"] == "validation")
        .cloned()
        .collect::<Vec<_>>();
    let score = scores(&held);
    if score.as_ref().is_none_or(|s| {
        s["weighted_rmse"].as_f64().unwrap_or(f64::INFINITY)
            > policy_float(policy, "max_validation_weighted_rmse")
    }) {
        reasons.push(json!("validation_metrics_failed"));
    }
    let groups = held
        .iter()
        .filter_map(|r| r["group"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    let fitgroups = rows
        .iter()
        .filter(|r| r["split"] == "fit")
        .filter_map(|r| r["group"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    if groups.len() < policy_int(policy, "min_validation_families")
        || fitgroups.len() < policy_int(policy, "min_fit_families")
        || !groups.is_disjoint(&fitgroups)
    {
        reasons.push(json!("independent_family_validation_missing"));
    }
    if inputs["cases"]
        .as_array()
        .is_none_or(|cases| cases.is_empty() || !cases.iter().all(prospective_case))
    {
        reasons.push(json!("prospective_evidence_missing"));
    }
    if ["printer", "material", "spool", "nozzle_mm"]
        .iter()
        .any(|key| doc["scope"][*key].is_null())
    {
        reasons.push(json!("incomplete_scope"));
    }
    if validation["parameters"]
        .as_array()
        .is_some_and(|parameters| parameters.iter().any(|p| p["at_bound"] == true))
    {
        reasons.push(json!("parameter_at_bound"));
    }
    let baseline_rows = replayed
        .as_ref()
        .map(|(rows, _)| rows.clone())
        .unwrap_or_else(|| {
            validation["baseline_rows"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        });
    let baseline = scores(
        &baseline_rows
            .iter()
            .filter(|r| r["split"] == "validation")
            .cloned()
            .collect::<Vec<_>>(),
    );
    if let (Some(s), Some(b)) = (&score, &baseline)
        && s["weighted_rmse"].as_f64().unwrap()
            > b["weighted_rmse"].as_f64().unwrap()
                + policy_float(policy, "max_validation_regression")
    {
        reasons.push(json!("validation_regression"));
    }
    if score.as_ref().is_some_and(|s| {
        s["max_standardized_error"].as_f64().unwrap_or(0.0)
            > policy_float(policy, "max_feature_standardized_error")
    }) {
        reasons.push(json!("validation_feature_error"));
    }
    let validated = reasons.is_empty() && validation["status"] == "validated_candidate";
    let status = json!({"validated":validated,"scope":doc["scope"],"reasons":reasons,
        "software_replay":{"rows_match_archived_reports":replayed.is_some(),
            "engine_reexecuted_at_admission":false,"physical_measurement_verified":false},
        "features":validation["feature_validation"],"operating_envelope":validation["operating_envelope"],
        "numerical_mode":validation["numerical_mode"],"feature_definitions":validation["feature_definitions"]});
    Ok((status, Value::Object(expected)))
}

pub fn scope_report(report: &mut Value) {
    let status = report["model"]["validation"].clone();
    if status["validated"] != true {
        return;
    }
    let mut reasons: Vec<Value> = status["reasons"].as_array().cloned().unwrap_or_default();
    let allowed = &status["operating_envelope"];
    if let Some(actual) = report["operating_envelope"].as_object() {
        for (key, bounds) in actual {
            let old = &allowed[key];
            if !old.is_array()
                || bounds[0].as_f64().unwrap_or(0.0) < old[0].as_f64().unwrap_or(0.0) - 1e-8
                || bounds[1].as_f64().unwrap_or(0.0) > old[1].as_f64().unwrap_or(0.0) + 1e-8
            {
                reasons.push(json!(format!("outside_operating_envelope:{key}")));
            }
        }
    }
    if report["numerical_mode"] != status["numerical_mode"] {
        reasons.push(json!("numerical_mode_changed"));
    }
    let covered = &status["feature_definitions"];
    let mut all_covered = true;
    if let Some(features) = report["features"]["features"].as_array_mut() {
        for f in features {
            let definition = json!({"kind":f["selector"]["kind"],"axis":f["selector"]["axis"]});
            let valid = reasons.is_empty()
                && !f["value"].is_null()
                && covered[f["id"].as_str().unwrap_or("")]
                    .as_array()
                    .is_some_and(|defs| defs.contains(&definition));
            f["validation"] = json!({"validated":valid,
                "scope":"Measured feature type, sampled operating range and current material identity only."});
            all_covered &= valid;
        }
    }
    if !all_covered {
        reasons.push(json!("requested_features_not_all_validated"));
    }
    let valid = reasons.is_empty();
    report["model"]["validation"]["reasons"] = json!(reasons);
    report["model"]["validation"]["validated"] = json!(valid);
    report["model"]["calibrated"] = json!(valid);
    if !valid && let Some(warnings) = report["warnings"].as_array_mut() {
        warnings.push(json!({"code":"calibration_outside_scope",
            "message":"Candidate parameters applied, but current conditions/features differ from their validation scope."}));
    }
}

fn finite(value: &Value, name: &str, positive: bool) -> Result<f64, SimFailure> {
    let number = value.as_f64().ok_or_else(|| {
        failure(
            "invalid_argument",
            format!("{name} must be a finite number."),
            2,
        )
    })?;
    if !number.is_finite() || (positive && number <= 0.0) {
        return Err(failure(
            "invalid_argument",
            format!(
                "{name} must be a finite {}number.",
                if positive { "positive " } else { "" }
            ),
            2,
        ));
    }
    Ok(number)
}

fn policy_int(policy: &Value, key: &str) -> usize {
    policy[key].as_u64().unwrap_or(0) as usize
}
fn policy_float(policy: &Value, key: &str) -> f64 {
    policy[key].as_f64().unwrap_or(0.0)
}
fn residual(rows: &[Value]) -> Vec<f64> {
    rows.iter()
        .filter(|r| r["split"] == "fit")
        .map(|r| {
            (r["predicted"].as_f64().unwrap() - r["measured"].as_f64().unwrap())
                / r["uncertainty"].as_f64().unwrap()
        })
        .collect()
}
fn chi_square(rows: &[Value]) -> f64 {
    residual(rows).iter().map(|v| v * v).sum()
}
fn numeric_error(e: crate::physics::numerics::NumericFailure) -> SimFailure {
    failure(e.code, e.message, e.exit_code)
}

struct FitRunner<'a, F>
where
    F: FnMut(&Value, &Value) -> Result<Value, SimFailure>,
{
    base: &'a Value,
    cases: &'a [Value],
    observations: &'a [Value],
    names: &'a [String],
    bounds: &'a [(f64, f64)],
    max_evaluations: usize,
    simulations: usize,
    cache: HashMap<Vec<i64>, Vec<Value>>,
    simulator: F,
    operating_envelope: BTreeMap<String, [f64; 2]>,
    numerical_modes: Vec<Value>,
    feature_definitions: BTreeMap<String, Vec<Value>>,
}
/// Preserve the fit's exact floating-point parameter expression for its
/// archived baseline; the untouched input model can differ by one ULP.
fn evaluated_model(
    base: &Value,
    names: &[String],
    bounds: &[(f64, f64)],
    values: &[f64],
) -> Result<Value, SimFailure> {
    let mut model = base.clone();
    for ((name, &(low, high)), &fraction) in names.iter().zip(bounds).zip(values) {
        put(&mut model, name, json!(low + fraction * (high - low)))?;
    }
    Ok(model)
}
impl<F> FitRunner<'_, F>
where
    F: FnMut(&Value, &Value) -> Result<Value, SimFailure>,
{
    fn evaluate(&mut self, x: &[f64]) -> Result<Vec<Value>, SimFailure> {
        let key = x
            .iter()
            .map(|v| (v * 1e12).round() as i64)
            .collect::<Vec<_>>();
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached.clone());
        }
        self.simulations += 1;
        if self.simulations > self.max_evaluations {
            return Err(failure(
                "study_budget",
                "Physical simulation evaluation budget reached.",
                2,
            ));
        }
        let model = evaluated_model(self.base, self.names, self.bounds, x)?;
        let mut predictions = Vec::new();
        for case in self.cases {
            let report = (self.simulator)(&model, case)?;
            if self.simulations == 1 {
                if let Some(envelope) = report["operating_envelope"].as_object() {
                    for (name, bounds) in envelope {
                        let (Some(low), Some(high)) = (bounds[0].as_f64(), bounds[1].as_f64())
                        else {
                            continue;
                        };
                        let entry = self
                            .operating_envelope
                            .entry(name.clone())
                            .or_insert([low, high]);
                        entry[0] = entry[0].min(low);
                        entry[1] = entry[1].max(high);
                    }
                }
                self.numerical_modes.push(report["numerical_mode"].clone());
                if case["split"] == "validation" {
                    let measured = case["observations"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|r| r["feature"].as_str())
                                .collect::<BTreeSet<_>>()
                        })
                        .unwrap_or_default();
                    if let Some(features) = report["features"]["features"].as_array() {
                        for feature in features {
                            let Some(id) = feature["id"].as_str() else {
                                continue;
                            };
                            if measured.contains(id) {
                                let definition = json!({"kind":feature["selector"]["kind"],"axis":feature["selector"]["axis"]});
                                let list = self.feature_definitions.entry(id.into()).or_default();
                                if !list.contains(&definition) {
                                    list.push(definition);
                                }
                            }
                        }
                    }
                }
            }
            let features = report["features"]["features"].as_array().ok_or_else(|| {
                failure(
                    "feature_not_comparable",
                    "Simulation report has no features.",
                    1,
                )
            })?;
            predictions.push(
                features
                    .iter()
                    .filter_map(|f| f["id"].as_str().map(|id| (id.to_owned(), f.clone())))
                    .collect::<BTreeMap<_, _>>(),
            );
        }
        let mut result = Vec::new();
        for row in self.observations {
            let case = row["case"].as_u64().unwrap() as usize;
            let id = row["feature"].as_str().unwrap();
            let prediction = predictions[case].get(id);
            let Some(p) = prediction else {
                return Err(failure(
                    "feature_not_comparable",
                    format!("Missing prediction or unit mismatch: {id}"),
                    1,
                ));
            };
            if p["value"].as_f64().is_none_or(|value| !value.is_finite())
                || p["unit"] != row["unit"]
            {
                return Err(failure(
                    "feature_not_comparable",
                    format!("Missing prediction or unit mismatch: {id}"),
                    1,
                ));
            }
            let mut row = row.clone();
            row["predicted"] = p["value"].clone();
            result.push(row);
        }
        self.cache.insert(key, result.clone());
        Ok(result)
    }
}

fn sensitivity<F>(
    runner: &mut FitRunner<'_, F>,
    values: &[f64],
) -> Result<Vec<Vec<f64>>, SimFailure>
where
    F: FnMut(&Value, &Value) -> Result<Value, SimFailure>,
{
    let mut columns = Vec::new();
    for j in 0..values.len() {
        let mut a = values.to_vec();
        let mut b = values.to_vec();
        a[j] = (a[j] - 0.01).max(0.0);
        b[j] = (b[j] + 0.01).min(1.0);
        let (ra, rb) = (
            residual(&runner.evaluate(&a)?),
            residual(&runner.evaluate(&b)?),
        );
        columns.push(
            ra.iter()
                .zip(rb)
                .map(|(&x, y)| (y - x) / (b[j] - a[j]))
                .collect::<Vec<_>>(),
        );
    }
    Ok((0..columns[0].len())
        .map(|i| columns.iter().map(|c| c[i]).collect())
        .collect())
}
fn gram(jac: &[Vec<f64>], count: usize) -> Vec<Vec<f64>> {
    (0..count)
        .map(|i| {
            (0..count)
                .map(|j| jac.iter().map(|row| row[i] * row[j]).sum())
                .collect()
        })
        .collect()
}

/// Execute bounded fitting against a caller-supplied physical simulator. The caller verifies
/// artifact references and persists the returned result; this function never adopts a profile.
pub fn fit<F, P>(
    spec: &Value,
    base: &Value,
    policy: &Value,
    mut simulate: F,
    mut prospective: P,
) -> Result<Value, SimFailure>
where
    F: FnMut(&Value, &Value) -> Result<Value, SimFailure>,
    P: FnMut(&Value) -> bool,
{
    if spec["schema"] != "3dp/sim-study/1" {
        return Err(failure("invalid_study", "Use schema 3dp/sim-study/1.", 2));
    }
    let params = spec["parameters"].as_array().ok_or_else(|| {
        failure(
            "study_budget",
            "Invalid case/parameter count for the configured study budget.",
            2,
        )
    })?;
    let cases = spec["cases"].as_array().ok_or_else(|| {
        failure(
            "study_budget",
            "Invalid case/parameter count for the configured study budget.",
            2,
        )
    })?;
    if params.is_empty()
        || params.len() > policy_int(policy, "max_parameters")
        || cases.is_empty()
        || cases.len() > policy_int(policy, "max_cases")
    {
        return Err(failure(
            "study_budget",
            "Invalid case/parameter count for the configured study budget.",
            2,
        ));
    }
    let mut group_splits = BTreeMap::new();
    let mut identities = Vec::new();
    let mut observations = Vec::new();
    for (case_index, case) in cases.iter().enumerate() {
        let group = case["group"].as_str().unwrap_or("");
        let split = case["split"].as_str().unwrap_or("");
        if group.is_empty()
            || !matches!(split, "fit" | "validation")
            || group_splits.get(group).is_some_and(|old| *old != split)
        {
            return Err(failure(
                "validation_leakage",
                "Every design family must belong entirely to fit or validation.",
                1,
            ));
        }
        group_splits.insert(group.to_owned(), split.to_owned());
        identities.push(identity(&case["context"]));
        if let Some(rows) = case["observations"].as_array() {
            for observation in rows {
                let value = finite(&observation["value"], "measurement", false)?;
                let sigma = finite(&observation["uncertainty"], "measurement uncertainty", true)?;
                if observation["feature"].as_str().unwrap_or("").is_empty()
                    || observation["unit"].as_str().unwrap_or("").is_empty()
                {
                    return Err(failure(
                        "invalid_measurement",
                        "Each measurement needs a feature ID and unit.",
                        2,
                    ));
                }
                let mut row = observation.clone();
                row["case"] = json!(case_index);
                row["measured"] = json!(value);
                row["uncertainty"] = json!(sigma);
                row["group"] = json!(group);
                row["split"] = json!(split);
                observations.push(row);
            }
        }
    }
    if identities.iter().any(|v| v != &identities[0]) {
        return Err(failure(
            "mixed_material_scope",
            "Fit one printer/nozzle/material/spool context at a time.",
            1,
        ));
    }
    let bundles = cases
        .iter()
        .map(|c| {
            c["context"]["physics_profiles"]
                .as_array()
                .map(|v| v.iter().map(|r| r["sha256"].clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    if bundles.iter().any(|v| v != &bundles[0]) {
        return Err(failure(
            "mixed_physics_profiles",
            "Fit cases with the same machine/material input profiles; account for changed profiles separately.",
            1,
        ));
    }
    let fit_rows = observations.iter().filter(|r| r["split"] == "fit").count();
    if fit_rows <= params.len() {
        return Err(failure(
            "insufficient_measurements",
            "Need more independent fitting measurements than parameters.",
            1,
        ));
    }
    let mut names = Vec::new();
    let mut bounds = Vec::new();
    let mut values = Vec::new();
    for p in params {
        let name = p["path"]
            .as_str()
            .ok_or_else(|| failure("unknown_parameter", "Parameter path missing.", 2))?;
        if names.iter().any(|n| n == name) {
            return Err(failure(
                "duplicate_parameter",
                format!("Duplicate fitting parameter {name}"),
                2,
            ));
        }
        let raw = p
            .get("bounds")
            .filter(|v| v.is_array())
            .unwrap_or(&base["bounds"][name]);
        let interval = raw.as_array().ok_or_else(|| {
            failure(
                "invalid_bounds",
                format!("Bounds must contain the starting value: {name}"),
                2,
            )
        })?;
        if interval.len() != 2 {
            return Err(failure(
                "invalid_bounds",
                format!("Bounds must contain the starting value: {name}"),
                2,
            ));
        }
        let (low, high) = (
            finite(&interval[0], "lower bound", false)?,
            finite(&interval[1], "upper bound", false)?,
        );
        let start = finite(get(base, name)?, "model parameter", false)?;
        if low >= high || start < low || start > high {
            return Err(failure(
                "invalid_bounds",
                format!("Bounds must contain the starting value: {name}"),
                2,
            ));
        }
        names.push(name.to_owned());
        bounds.push((low, high));
        values.push((start - low) / (high - low));
    }
    let evaluated_baseline_model = evaluated_model(base, &names, &bounds, &values)?;
    let mut runner = FitRunner {
        base,
        cases,
        observations: &observations,
        names: &names,
        bounds: &bounds,
        max_evaluations: policy_int(policy, "max_evaluations"),
        simulations: 0,
        cache: HashMap::new(),
        simulator: &mut simulate,
        operating_envelope: BTreeMap::new(),
        numerical_modes: Vec::new(),
        feature_definitions: BTreeMap::new(),
    };
    let baseline = runner.evaluate(&values)?;
    let mut current = baseline.clone();
    let mut history = Vec::new();
    let iterations = spec["iterations"]
        .as_i64()
        .unwrap_or(4)
        .min(policy_int(policy, "max_iterations") as i64);
    if iterations < 1 {
        return Err(failure(
            "invalid_argument",
            "At least one fit iteration is required.",
            2,
        ));
    }
    let iterations = iterations as u64;
    for iteration in 0..iterations {
        let jac = sensitivity(&mut runner, &values)?;
        let gram = gram(&jac, values.len());
        let _ = crate::physics::numerics::inverse(&gram).map_err(numeric_error)?;
        let r = residual(&current);
        let rhs = (0..values.len())
            .map(|j| -jac.iter().zip(&r).map(|(row, v)| row[j] * v).sum::<f64>())
            .collect::<Vec<_>>();
        let delta = crate::physics::numerics::solve(&gram, &rhs, 1e-10).map_err(numeric_error)?;
        let cost = chi_square(&current);
        let mut accepted = false;
        for rate in [1.0, 0.5, 0.25, 0.125] {
            let proposed = values
                .iter()
                .zip(&delta)
                .map(|(&v, &d)| (v + rate * d).clamp(0.0, 1.0))
                .collect::<Vec<_>>();
            let candidate = runner.evaluate(&proposed)?;
            if chi_square(&candidate) < cost - 1e-10 {
                values = proposed;
                current = candidate;
                accepted = true;
                break;
            }
        }
        history.push(json!({"iteration":iteration+1,"fit_chi_square":chi_square(&current),"accepted":accepted}));
        if !accepted || delta.iter().map(|v| v.abs()).fold(0.0, f64::max) < 1e-5 {
            break;
        }
    }
    let jac = sensitivity(&mut runner, &values)?;
    let gram = gram(&jac, values.len());
    let covariance = crate::physics::numerics::inverse(&gram).map_err(numeric_error)?;
    let residual_scale = (chi_square(&current) / (fit_rows - values.len()) as f64).max(1.0);
    let estimates=names.iter().zip(&bounds).zip(&values).enumerate().map(|(i,((name,&(low,high)),&v))|{
        let std=(covariance[i][i]*residual_scale).max(0.0).sqrt()*(high-low);let value=low+v*(high-low);
        json!({"path":name,"value":value,"standard_error":std,"interval_95":[value-1.96*std,value+1.96*std],
            "bounds":[low,high],"at_bound":v<1e-5 || v>1.0-1e-5,"sensitivity_norm":gram[i][i].sqrt()})
    }).collect::<Vec<_>>();
    let held = current
        .iter()
        .filter(|r| r["split"] == "validation")
        .cloned()
        .collect::<Vec<_>>();
    let held_baseline = baseline
        .iter()
        .filter(|r| r["split"] == "validation")
        .cloned()
        .collect::<Vec<_>>();
    let after = scores(&held);
    let before = scores(&held_baseline);
    let groups = held
        .iter()
        .filter_map(|r| r["group"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    let fitgroups = current
        .iter()
        .filter(|r| r["split"] == "fit")
        .filter_map(|r| r["group"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    let mut per_feature = BTreeMap::new();
    for id in current.iter().filter_map(|r| r["feature"].as_str()) {
        per_feature.insert(
            id.to_owned(),
            scores(
                &held
                    .iter()
                    .filter(|r| r["feature"] == id)
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
        );
    }
    let mut reasons = Vec::new();
    if groups.len() < policy_int(policy, "min_validation_families") {
        reasons.push("insufficient_independent_validation_families");
    }
    if fitgroups.len() < policy_int(policy, "min_fit_families") {
        reasons.push("insufficient_fit_families");
    }
    if ["printer", "material", "spool", "nozzle_mm"]
        .iter()
        .any(|key| identities[0][*key].is_null())
    {
        reasons.push("incomplete_printer_material_spool_identity");
    }
    if after.as_ref().is_none_or(|a| {
        a["weighted_rmse"].as_f64().unwrap_or(f64::INFINITY)
            > policy_float(policy, "max_validation_weighted_rmse")
    }) {
        reasons.push("validation_error_too_large_or_missing");
    }
    if let (Some(a), Some(b)) = (&after, &before)
        && a["weighted_rmse"].as_f64().unwrap()
            > b["weighted_rmse"].as_f64().unwrap()
                + policy_float(policy, "max_validation_regression")
    {
        reasons.push("validation_regression");
    }
    if estimates.iter().any(|p| p["at_bound"] == true) {
        reasons.push("optimum_at_parameter_bound");
    }
    if !cases.iter().all(&mut prospective) {
        reasons.push("prospective_evidence_missing");
    }
    if runner.operating_envelope.is_empty()
        || runner
            .numerical_modes
            .iter()
            .any(|m| m != &runner.numerical_modes[0])
    {
        reasons.push("operating_or_numerical_scope_missing");
    }
    if per_feature.values().flatten().any(|s| {
        s["max_standardized_error"].as_f64().unwrap_or(0.0)
            > policy_float(policy, "max_feature_standardized_error")
    }) {
        reasons.push("held_out_feature_regression_or_outlier");
    }
    let correlation = (0..values.len())
        .map(|i| {
            (0..values.len())
                .map(|j| covariance[i][j] / (covariance[i][i] * covariance[j][j]).sqrt())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"schema":"3dp/sim-study-result/1","status":if reasons.is_empty(){"validated_candidate"}else{"candidate_unvalidated"},
        "adopted":false,"scope":identities[0],"parameters":estimates,"fit_families":fitgroups,"validation_families":groups,
        "baseline_validation":before,"candidate_validation":after,"feature_validation":per_feature,
        "baseline_rows":baseline,"rows":current,"reasons":reasons,"history":history,"evaluations":runner.simulations,
        "evaluated_baseline_model":evaluated_baseline_model,
        "parameter_correlation":correlation,"policy":policy,"physics_profiles":bundles[0],
        "operating_envelope":runner.operating_envelope,"numerical_mode":runner.numerical_modes[0],
        "feature_definitions":runner.feature_definitions,
        "limitations":["Local linear uncertainty; parameter bounds are not probability distributions.",
            "Correlations outside measured features and operating conditions remain unobserved.",
            "Candidate evaluation on held-out families is not proof of future prospective accuracy."]}),
    )
}

// Independent scenarios may finish out of order; reports and errors retain input order.
fn scenarios<T: Sync, F>(items: &[T], jobs: usize, simulate: F) -> Result<Vec<Value>, SimFailure>
where
    F: Fn(&T) -> Result<Value, SimFailure> + Sync,
{
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    if !(1..=8).contains(&jobs) {
        return Err(failure("invalid_argument", "--jobs must lie in [1, 8].", 2));
    }
    if jobs == 1 || items.len() < 2 {
        return items.iter().map(simulate).collect();
    }
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let mut rows = std::thread::scope(|scope| {
        let workers = (0..jobs.min(items.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut rows = Vec::new();
                    while !stopped.load(Ordering::Relaxed) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else { break };
                        let result = simulate(item);
                        if result.is_err() {
                            stopped.store(true, Ordering::Relaxed);
                        }
                        rows.push((index, result));
                    }
                    rows
                })
            })
            .collect::<Vec<_>>();
        let mut rows = Vec::new();
        let mut panicked = false;
        for worker in workers {
            match worker.join() {
                Ok(mut finished) => rows.append(&mut finished),
                Err(_) => panicked = true,
            }
        }
        if panicked {
            Err(failure(
                "simulation_worker_failed",
                "A simulation worker panicked.",
                4,
            ))
        } else {
            Ok(rows)
        }
    })?;
    rows.sort_unstable_by_key(|(index, _)| *index);
    rows.into_iter().map(|(_, result)| result).collect()
}

/// Three mesh/thermal resolutions around the configured baseline. The simulator callback
/// receives the model and requested element/raster sizes in millimetres.
pub fn convergence<F>(base: &Value, jobs: usize, simulate: F) -> Result<Value, SimFailure>
where
    F: Fn(&Value, f64, f64) -> Result<Value, SimFailure> + Sync,
{
    let base_cell = base["machine"]["thermal_cell_mm"]
        .as_f64()
        .filter(|v| *v != 0.0)
        .unwrap_or_else(|| base["nozzle_mm"].as_f64().unwrap_or(0.4) / 3.0);
    let rows = scenarios(&[2.0, 1.0, 0.5], jobs, |&factor| {
        let mut model = base.clone();
        model["machine"]["thermal_cell_mm"] = json!(base_cell * factor);
        let report = simulate(
            &model,
            (0.5_f64 * factor).max(0.05),
            (0.1_f64 * factor).clamp(0.02, 0.25),
        )?;
        Ok(json!({"factor":factor,"thermal_cell_mm":base_cell*factor,
            "features":report["features"],"summary":report["summary"]}))
    })?;
    let medium = rows[1]["features"]["features"].as_array().ok_or_else(|| {
        failure(
            "invalid_simulation",
            "Missing medium-resolution features.",
            4,
        )
    })?;
    let fine = rows[2]["features"]["features"]
        .as_array()
        .ok_or_else(|| failure("invalid_simulation", "Missing fine-resolution features.", 4))?;
    let mut comparisons = Vec::new();
    for f in fine {
        let old = medium.iter().find(|m| m["id"] == f["id"]).ok_or_else(|| {
            failure(
                "feature_not_comparable",
                "Convergence feature set changed.",
                1,
            )
        })?;
        let change = old["value"]
            .as_f64()
            .zip(f["value"].as_f64())
            .map(|(a, b)| (b - a).abs());
        comparisons.push(
            json!({"feature":f["id"],"unit":f["unit"],"medium":old["value"],
            "fine":f["value"],"absolute_change":change}),
        );
    }
    Ok(
        json!({"schema":"3dp/sim-convergence/1","runs":rows,"comparison":comparisons,
        "scope":"Discretization sensitivity on the selected geometry; does not establish physical accuracy."}),
    )
}

/// CPython's MT19937 generation and shuffle order for repeatable uncertainty scenarios.
struct PyRandom {
    mt: [u32; 624],
    index: usize,
}
impl PyRandom {
    fn seeded(seed: u64) -> Self {
        let mut key = vec![seed as u32];
        if seed >> 32 != 0 {
            key.push((seed >> 32) as u32);
        }
        let mut mt = [0u32; 624];
        mt[0] = 19650218;
        for i in 1..624 {
            mt[i] = 1812433253u32
                .wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        let mut i = 1usize;
        let mut j = 0usize;
        for _ in 0..624 {
            mt[i] = (mt[i] ^ ((mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1664525)))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                mt[0] = mt[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            mt[i] = (mt[i] ^ ((mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1566083941)))
                .wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                mt[0] = mt[623];
                i = 1;
            }
        }
        mt[0] = 0x80000000;
        Self { mt, index: 624 }
    }
    fn next_u32(&mut self) -> u32 {
        if self.index >= 624 {
            for i in 0..624 {
                let y = (self.mt[i] & 0x80000000) | (self.mt[(i + 1) % 624] & 0x7fffffff);
                self.mt[i] =
                    self.mt[(i + 397) % 624] ^ (y >> 1) ^ if y & 1 != 0 { 0x9908b0df } else { 0 };
            }
            self.index = 0;
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        y ^= y >> 18;
        y
    }
    fn random(&mut self) -> f64 {
        let a = (self.next_u32() >> 5) as u64;
        let b = (self.next_u32() >> 6) as u64;
        ((a << 26) + b) as f64 / 9007199254740992.0
    }
    fn below(&mut self, n: usize) -> usize {
        let bits = usize::BITS - n.leading_zeros();
        loop {
            let value = (self.next_u32() >> (32 - bits)) as usize;
            if value < n {
                return value;
            }
        }
    }
    fn shuffle<T>(&mut self, values: &mut [T]) {
        for i in (1..values.len()).rev() {
            let j = self.below(i + 1);
            values.swap(i, j);
        }
    }
}

/// One-at-a-time endpoints and bounded deterministic joint scenarios. `seed` is the first
/// 16 hexadecimal digits of the input G-code SHA-256 interpreted as an integer.
pub fn uncertainty<F>(
    base: &Value,
    spec: &Value,
    policy: &Value,
    seed: u64,
    jobs: usize,
    simulate: F,
) -> Result<Value, SimFailure>
where
    F: Fn(&Value) -> Result<Value, SimFailure> + Sync,
{
    let names = spec["parameters"].as_array().ok_or_else(|| {
        failure(
            "uncertainty_budget",
            "Choose 1–8 relevant model parameters.",
            2,
        )
    })?;
    if names.is_empty() || names.len() > policy_int(policy, "max_parameters") {
        return Err(failure(
            "uncertainty_budget",
            "Choose 1–8 relevant model parameters.",
            2,
        ));
    }
    let mut bounds = Vec::new();
    let mut paths = Vec::new();
    let mut nominal = Vec::new();
    for name in names {
        let name = name
            .as_str()
            .ok_or_else(|| failure("invalid_argument", "Parameter path must be text.", 2))?;
        let array = base["bounds"][name].as_array().ok_or_else(|| {
            failure(
                "parameter_bounds_missing",
                format!("No declared uncertainty bounds for {name}"),
                2,
            )
        })?;
        if array.len() != 2 {
            return Err(failure(
                "parameter_bounds_missing",
                format!("No declared uncertainty bounds for {name}"),
                2,
            ));
        }
        bounds.push((
            finite(&array[0], "lower bound", false)?,
            finite(&array[1], "upper bound", false)?,
        ));
        nominal.push(finite(get(base, name)?, "model parameter", false)?);
        paths.push(name.to_owned());
    }
    let mut points = vec![nominal.clone()];
    for (j, &(low, high)) in bounds.iter().enumerate() {
        for value in [low, high] {
            let mut point = nominal.clone();
            point[j] = value;
            points.push(point);
        }
    }
    let count = spec["joint_samples"].as_i64().unwrap_or(8).clamp(0, 32) as usize;
    let mut rng = PyRandom::seeded(seed);
    let mut strata = Vec::new();
    for &(low, high) in &bounds {
        let mut values = (0..count)
            .map(|i| low + (i as f64 + rng.random()) / count as f64 * (high - low))
            .collect::<Vec<_>>();
        rng.shuffle(&mut values);
        strata.push(values);
    }
    for i in 0..count {
        points.push(strata.iter().map(|v| v[i]).collect());
    }
    let runs = scenarios(&points, jobs, |point| {
        let mut model = base.clone();
        let mut parameters = BTreeMap::new();
        for (name, &value) in paths.iter().zip(point) {
            put(&mut model, name, json!(value))?;
            parameters.insert(name.clone(), value);
        }
        let report = simulate(&model)?;
        Ok(json!({"parameters":parameters,"features":report["features"]}))
    })?;
    let first = runs[0]["features"]["features"]
        .as_array()
        .ok_or_else(|| failure("invalid_simulation", "Missing scenario features.", 4))?;
    let mut rows = Vec::new();
    for base_feature in first {
        let mut values = Vec::new();
        for run in &runs {
            if let Some(features) = run["features"]["features"].as_array() {
                for f in features {
                    if f["id"] == base_feature["id"]
                        && let Some(v) = f["value"].as_f64()
                    {
                        values.push(v);
                    }
                }
            }
        }
        rows.push(json!({"feature":base_feature["id"],"unit":base_feature["unit"],"nominal":base_feature["value"],
            "scenario_min":values.iter().copied().reduce(f64::min),"scenario_max":values.iter().copied().reduce(f64::max)}));
    }
    Ok(
        json!({"schema":"3dp/sim-uncertainty/1","runs":runs,"features":rows,
        "scope":"One-at-a-time endpoints and bounded joint scenarios; not a probability interval or a guaranteed bound.",
        "omissions":"Unmodelled mechanisms, measurement uncertainty and correlations are not included."}),
    )
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round_ties_even() / scale
}
fn observed_number(row: &Value, key: &str) -> Result<f64, SimFailure> {
    let value = row[key].as_f64().ok_or_else(|| {
        failure(
            "invalid_measurements",
            format!(
                "{} observation needs a number {key}.",
                row["kind"].as_str().unwrap_or("unknown")
            ),
            2,
        )
    })?;
    if !value.is_finite() {
        return Err(failure(
            "invalid_measurements",
            format!(
                "{} observation needs a number {key}.",
                row["kind"].as_str().unwrap_or("unknown")
            ),
            2,
        ));
    }
    Ok(value)
}
fn sag_from_compliance(
    compliance: f64,
    diameter_mm: f64,
    chord_mm: f64,
    rho: f64,
    scale: f64,
) -> f64 {
    let total = compliance * scale;
    let beam = rho * 9.81 * total / (72.0 * (diameter_mm * 1e-3).powi(2));
    let string = (3.0 * rho * 9.81 * total / 128.0).cbrt();
    (beam * 1e3).min(string * 1e3).min(chord_mm / 2.0)
}

/// Log least-squares compliance fit against matching bridge chords.
pub fn fit_compliance(
    report: &Value,
    measurements: &[Value],
    tolerance: f64,
) -> Result<Value, SimFailure> {
    if measurements.is_empty() {
        return Err(failure(
            "invalid_measurements",
            "Measurements must be a non-empty list of {span_mm, sag_mm}.",
            2,
        ));
    }
    let rho = report["model"]["density_kg_m3"]
        .as_f64()
        .ok_or_else(|| failure("invalid_simulation", "Report has no material density.", 2))?;
    let bridges = report["bridges"].as_array().ok_or_else(|| {
        failure(
            "no_matching_bridges",
            "No measured span matches a simulated bridge chord within 20%.",
            2,
        )
    })?;
    let mut pairs = Vec::new();
    for row in measurements {
        let (span, sag) = (
            observed_number(row, "span_mm")?,
            observed_number(row, "sag_mm")?,
        );
        if span <= 0.0 || sag <= 0.0 {
            return Err(failure(
                "invalid_measurements",
                "Bridge observations need positive span_mm and sag_mm.",
                2,
            ));
        }
        let group = bridges
            .iter()
            .filter(|b| {
                b["compliance_m4_pa"].as_f64().is_some_and(|c| c != 0.0)
                    && b["chord_mm"]
                        .as_f64()
                        .is_some_and(|chord| (chord - span).abs() <= tolerance * span)
            })
            .collect::<Vec<_>>();
        if !group.is_empty() {
            pairs.push((row, group));
        }
    }
    if pairs.is_empty() {
        return Err(failure(
            "no_matching_bridges",
            format!(
                "No measured span matches a simulated bridge chord within {:.0}%.",
                100.0 * tolerance
            ),
            2,
        ));
    }
    let predicted = |group: &Vec<&Value>, scale: f64| -> f64 {
        group
            .iter()
            .map(|b| {
                sag_from_compliance(
                    b["compliance_m4_pa"].as_f64().unwrap_or(0.0),
                    b["strand_mm"].as_f64().unwrap_or(0.0),
                    b["chord_mm"].as_f64().unwrap_or(0.0),
                    rho,
                    scale,
                )
            })
            .fold(0.0, f64::max)
    };
    let cost = |log_scale: f64| -> f64 {
        let scale = 10f64.powf(log_scale);
        pairs
            .iter()
            .map(|(row, group)| {
                let p = predicted(group, scale);
                (p.ln() - row["sag_mm"].as_f64().unwrap().ln()).powi(2)
            })
            .sum()
    };
    let (mut lo, mut hi) = (-4.0, 4.0);
    for _ in 0..80 {
        let a = hi - (hi - lo) / std::f64::consts::GOLDEN_RATIO;
        let b = lo + (hi - lo) / std::f64::consts::GOLDEN_RATIO;
        if cost(a) < cost(b) {
            hi = b;
        } else {
            lo = a;
        }
    }
    let log_scale = (lo + hi) / 2.0;
    let scale = 10f64.powf(log_scale);
    let residuals=pairs.iter().map(|(row,group)|json!({"span_mm":row["span_mm"],"measured_sag_mm":row["sag_mm"],
        "predicted_sag_mm":round(predicted(group,scale),3),"uncalibrated_sag_mm":round(predicted(group,1.0),3),
        "strands":group.len()})).collect::<Vec<_>>();
    Ok(
        json!({"compliance_scale":round(scale,4),"matched":pairs.len(),"unmatched":measurements.len()-pairs.len(),
        "rms_log_error":round((cost(log_scale)/pairs.len() as f64).sqrt(),4),"residuals":residuals,
        "at_bound":!(-3.9<log_scale && log_scale<3.9)}),
    )
}

/// Fit photograph observations against a frozen simulation report. This yields proposals only;
/// held-out family validation and profile adoption are separate decisions.
pub fn fit_observations(report: &Value, measured: &Value) -> Result<Value, SimFailure> {
    const KINDS: [&str; 9] = [
        "bridge_sag",
        "ringing",
        "strings",
        "shrink",
        "warp",
        "top_lines",
        "wall_lines",
        "seam",
        "nubs",
    ];
    let document = if let Some(rows) = measured.as_array() {
        json!({"schema":"3dp/sim-observation/1","observations":rows.iter().map(|r|{
            let mut r=r.clone();r["kind"]=json!("bridge_sag");r
        }).collect::<Vec<_>>()})
    } else {
        measured.clone()
    };
    if document["schema"] != "3dp/sim-observation/1" || !document["observations"].is_array() {
        return Err(failure(
            "invalid_measurements",
            "Measurements must be a 3dp/sim-observation/1 document with observations[].",
            2,
        ));
    }
    let rows = document["observations"].as_array().unwrap();
    let unknown = rows
        .iter()
        .filter_map(|r| {
            let kind = r["kind"].as_str().unwrap_or("None");
            (!KINDS.contains(&kind)).then_some(kind.to_owned())
        })
        .collect::<BTreeSet<_>>();
    if !unknown.is_empty() {
        return Err(failure(
            "invalid_measurements",
            format!("Unknown observation kinds {unknown:?}."),
            2,
        ));
    }
    let mut fitted = serde_json::Map::new();
    let mut compared = Vec::new();
    let mut warnings = Vec::new();
    let mut details = serde_json::Map::new();
    let sags=rows.iter().filter(|r|r["kind"]=="bridge_sag").map(|r|{
        Ok(json!({"span_mm":observed_number(r,"span_mm")?,"sag_mm":observed_number(r,"sag_mm")?}))
    }).collect::<Result<Vec<_>,SimFailure>>()?;
    if !sags.is_empty() {
        let result = fit_compliance(report, &sags, 0.2)?;
        fitted.insert(
            "compliance_scale".into(),
            result["compliance_scale"].clone(),
        );
        if result["at_bound"] == true {
            warnings.push(json!({"code":"fit_at_bound",
            "message":"The compliance scale sits at its search bound: the sag model does not explain these bridges."}));
        }
        if result["matched"].as_u64().unwrap_or(0) < 3 {
            warnings.push(json!({"code":"few_points",
            "message":format!("Only {} spans matched; fit at least three.",result["matched"])}));
        }
        details.insert("bridge_sag".into(), result);
    }
    for axis in ["x", "y"] {
        let ring = rows
            .iter()
            .filter(|r| r["kind"] == "ringing" && r["axis"] == axis)
            .collect::<Vec<_>>();
        if !ring.is_empty() {
            let frequencies = ring
                .iter()
                .map(|r| {
                    let speed = observed_number(r, "speed_mm_s")?;
                    let wavelength = observed_number(r, "wavelength_mm")?;
                    if wavelength <= 0.0 {
                        return Err(failure(
                            "invalid_measurements",
                            "Ringing wavelength_mm must be positive.",
                            2,
                        ));
                    }
                    Ok(speed / wavelength)
                })
                .collect::<Result<Vec<f64>, SimFailure>>()?;
            fitted.insert(
                format!("resonance_{axis}_hz"),
                json!(round(
                    frequencies.iter().sum::<f64>() / frequencies.len() as f64,
                    2
                )),
            );
            details.insert(format!("ringing_{axis}"),json!({"frequencies_hz":frequencies.iter().map(|&v|round(v,2)).collect::<Vec<_>>()}));
        }
    }
    let strings = rows
        .iter()
        .filter(|r| r["kind"] == "strings")
        .collect::<Vec<_>>();
    if let Some(last) = strings.last() {
        let seen = observed_number(last, "count")? as i64;
        let diameters = report["string_diameters_mm"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if seen == 0 {
            if let Some(first) = diameters.first().and_then(Value::as_f64) {
                fitted.insert(
                    "string_min_diameter_mm".into(),
                    json!(round(first * 1.1, 4)),
                );
            }
        } else if !diameters.is_empty() {
            let k = (seen.max(0) as usize).min(diameters.len());
            if k > 0 {
                let below = if k < diameters.len() {
                    diameters[k].as_f64().unwrap_or(0.0)
                } else {
                    diameters[k - 1].as_f64().unwrap_or(0.0) * 0.8
                };
                fitted.insert(
                    "string_min_diameter_mm".into(),
                    json!(round(
                        (diameters[k - 1].as_f64().unwrap_or(0.0) + below) / 2.0,
                        4
                    )),
                );
            }
            if seen as usize > diameters.len() {
                warnings.push(json!({"code":"more_strings_than_predicted",
                "message":format!("{seen} strings seen, {} predicted even at the lowest threshold: ooze is under-predicted (extrusion lag or retraction).",diameters.len())}));
            }
        } else {
            warnings.push(json!({"code":"no_predicted_strings",
            "message":format!("{seen} strings seen and none predicted: ooze is under-predicted.")}));
        }
        details.insert(
            "strings".into(),
            json!({"seen":seen,"predicted_at_current_threshold":diameters.len()}),
        );
    }
    let dims = &report["dimensions"];
    if let Some(shrink) = rows.iter().rfind(|r| r["kind"] == "shrink")
        && let Some(printed) = dims["printed_size_mm"].as_array()
    {
        let sizes = shrink["size_mm"].as_array().ok_or_else(|| {
            failure(
                "invalid_measurements",
                "shrink needs size_mm [x, y] or [x, y, z].",
                2,
            )
        })?;
        if sizes.len() < 2 || sizes.iter().any(|v| v.as_f64().is_none()) {
            return Err(failure(
                "invalid_measurements",
                "shrink needs size_mm [x, y] or [x, y, z].",
                2,
            ));
        }
        let eps = (0..2)
            .filter_map(|i| {
                printed
                    .get(i)
                    .and_then(Value::as_f64)
                    .filter(|&p| p > 0.0)
                    .map(|p| 1.0 - sizes[i].as_f64().unwrap() / p)
            })
            .collect::<Vec<_>>();
        let glass = report["conditions"]["glass_transition_c"]
            .as_f64()
            .unwrap_or(22.0);
        if !eps.is_empty() && glass > 22.0 {
            let mean = eps.iter().sum::<f64>() / eps.len() as f64;
            fitted.insert("cte_per_k".into(), json!(round(mean / (glass - 22.0), 7)));
            details.insert("shrink".into(),json!({"measured_percent":round(100.0*mean,3),"predicted_percent":dims["shrink_percent"]}));
        }
    }
    let appearance = &report["appearance"];
    for r in rows {
        match r["kind"].as_str().unwrap_or("") {
            "warp"=>compared.push(json!({"kind":"warp","seen":r.get("lift_mm"),"predicted":dims["warp_mm"],"unit":"mm"})),
            "top_lines"=>compared.push(json!({"kind":"top_lines","seen":r.get("visibility"),"predicted":appearance["top_groove_um_p50_p90"],
                "unit":"visibility 0-3 against groove um","fits_next":"appearance.squeeze_fill_top"})),
            "wall_lines"=>compared.push(json!({"kind":"wall_lines","seen":r.get("visibility"),"predicted":appearance["wall_layer_groove_um_p50"],
                "unit":"visibility 0-3 against groove um","fits_next":"appearance.squeeze_fill_free"})),
            "seam"=>compared.push(json!({"kind":"seam","seen":r.get("bump_mm"),"predicted":report["extrusion"]["flow_ratio_p05_p50_p95"],
                "unit":"mm bump against delivered/commanded flow","fits_next":"extrusion.pressure_advance_default_s"})),
            "nubs"=>compared.push(json!({"kind":"nubs","seen":r.get("count"),"predicted":report["nub_count"],"unit":"count"})),
            _=>{}
        }
    }
    Ok(
        json!({"fitted":fitted,"compared":compared,"details":details,"warnings":warnings,
        "photos":document["photos"].as_array().cloned().unwrap_or_default()}),
    )
}

#[cfg(test)]
mod tests {
    use super::{failure, same_support_identity, scenarios};
    use serde_json::json;

    #[test]
    fn scenarios_use_bounded_workers_and_preserve_order() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let barrier = Barrier::new(3);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let items = (0..12).collect::<Vec<_>>();
        let parallel = scenarios(&items, 3, |&i| {
            let count = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(count, Ordering::SeqCst);
            if i < 3 {
                barrier.wait();
            }
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!(i))
        })
        .unwrap();
        let serial = scenarios(&items, 1, |&i| Ok(json!(i))).unwrap();
        assert_eq!(parallel, serial);
        assert_eq!(peak.load(Ordering::SeqCst), 3);
        assert_eq!(
            scenarios(&items, 0, |&i| Ok(json!(i)))
                .unwrap_err()
                .exit_code,
            2
        );
        assert_eq!(
            scenarios(&items, 9, |&i| Ok(json!(i)))
                .unwrap_err()
                .exit_code,
            2
        );
    }

    #[test]
    fn scenarios_stop_after_failure_and_return_the_first_input_error() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let barrier = Barrier::new(2);
        let called = AtomicUsize::new(0);
        let error = scenarios(&[0, 1, 2, 3], 2, |&i| {
            called.fetch_add(1, Ordering::SeqCst);
            if i < 2 {
                barrier.wait();
            }
            Err(failure("test_failure", format!("scenario {i}"), 1))
        })
        .unwrap_err();
        assert_eq!(error.message, "scenario 0");
        assert_eq!(called.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn prospective_study_keeps_before_print_support_identity() {
        let baseline = json!({"analysis":{"sacrificial_support_objects":["pin-supports"]},
            "context":{"sacrificial_support_objects":["pin-supports"]}});
        assert!(same_support_identity(
            &json!({"context":{"sacrificial_support_objects":["pin-supports"]}}),
            &baseline
        ));
        assert!(!same_support_identity(&json!({"context":{}}), &baseline));
        assert!(!same_support_identity(
            &json!({"context":{"sacrificial_support_objects":["different"]}}),
            &baseline
        ));
    }
}
