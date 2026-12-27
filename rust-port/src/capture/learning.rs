//! Comparisons bind physical measurements to a prospective prediction.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::store::{Store, identifier, json_paths, read, reference, resolve_ref, stamp, write};
use super::{CaptureError, Result};

pub fn prediction(store: &Store, run: &str) -> Result<(Value, Value, Value)> {
    let record = read(&store.run_path(run)?.join("run.json"))?;
    if record.get("state").and_then(Value::as_str) != Some("captured") {
        return Err(CaptureError::new(
            "capture_incomplete",
            "Finish this capture before creating a learning record.",
            1,
        ));
    }
    store.verify_run(run)?;
    if record
        .pointer("/quality/gcode_changed")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err(CaptureError::new(
            "gcode_changed",
            "The executed input is uncertain because the remote file changed.",
            5,
        ));
    }
    let matches = store.input_refs(run)?;
    if matches.len() != 1 {
        return Err(CaptureError::new(
            "prediction_identity_unknown",
            "Need one unambiguous before-print input package for this G-code.",
            1,
        ));
    }
    let prepared = read(&resolve_ref(&matches[0], &store.root)?)?;
    let reference = prepared.get("prediction_before_print").filter(|v| !v.is_null()).cloned()
        .ok_or_else(|| CaptureError::new("prediction_missing", "No prediction was archived before this print. Preserve observations for later analysis.", 1))?;
    let report = read(&resolve_ref(&reference, &store.root)?)?;
    if report.get("prediction_kind").and_then(Value::as_str) == Some("retrospective_replay") {
        return Err(CaptureError::new(
            "retrospective_prediction",
            "A replay cannot supply a prospective baseline.",
            1,
        ));
    }
    if report.pointer("/gcode/sha256") != record.pointer("/gcode/sha256") {
        return Err(CaptureError::new(
            "prediction_mismatch",
            "Prediction and captured G-code hashes differ.",
            5,
        ));
    }
    let registered = prepared
        .pointer("/meta/unix_ns")
        .and_then(Value::as_u64)
        .unwrap_or(u64::MAX);
    let first_seen = record
        .pointer("/meta/first_seen/unix_ns")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if registered > first_seen {
        return Err(CaptureError::new(
            "retrospective_prediction",
            "This prediction was registered after the run was first seen.",
            1,
        ));
    }
    Ok((record, report, reference))
}

pub fn observations(store: &Store, run: &str) -> Result<Vec<(PathBuf, Value)>> {
    json_paths(&store.run_path(run)?.join("observations"))?
        .iter()
        .map(|p| Ok((p.clone(), read(p)?)))
        .collect()
}

pub fn fit(store: &Store, run: &str) -> Result<Value> {
    let (record, report, baseline_ref) = prediction(store, run)?;
    let quality = record.get("quality").cloned().unwrap_or_else(|| json!({}));
    if quality.get("complete_telemetry").and_then(Value::as_bool) != Some(true)
        || quality
            .get("reconnect_identity_unconfirmed")
            .and_then(Value::as_bool)
            == Some(true)
        || quality
            .get("invalid_journal_lines")
            .and_then(Value::as_array)
            .is_some_and(|x| !x.is_empty())
    {
        return Err(CaptureError::new(
            "capture_coverage_incomplete",
            "This run has incomplete or uncertain acquisition. Keep it for diagnosis; resolve coverage before fitting.",
            1,
        ));
    }
    if store.dataset()?["rows"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|r| r["run"] == run && r["split"] == "validation")
    }) {
        return Err(CaptureError::new(
            "held_out_run",
            "This design family is reserved for validation and cannot supply fit data.",
            1,
        ));
    }
    let mut rows = Vec::new();
    let mut sources = Vec::new();
    for (path, doc) in observations(store, run)? {
        for row in doc
            .pointer("/data/observations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(simulator) = row.get("simulator_observation").filter(|x| !x.is_null()) {
                if row.get("uncertainty").is_none_or(Value::is_null)
                    || row
                        .get("photos")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty)
                {
                    return Err(CaptureError::new(
                        "measurement_evidence_missing",
                        "Fitting needs linked original photos and stated measurement uncertainty.",
                        1,
                    ));
                }
                rows.push(simulator.clone());
            }
        }
        sources.push(reference(&path, &store.root)?);
    }
    if rows.is_empty() {
        return Err(CaptureError::new(
            "no_fit_measurements",
            "Add simulator_observation to suitable measured features; photographs alone do not identify model parameters.",
            1,
        ));
    }
    let proposal = crate::simulation::study::fit_observations(
        &report,
        &json!({"schema": "3dp/sim-observation/1", "observations": rows}),
    )
    .map_err(|e| CaptureError::new(e.code, e.message, e.exit_code))?;
    let output = json!({"schema": "3dp/capture-fit/1", "id": identifier("candidate"), "run": run,
        "status": "candidate_unvalidated", "prediction": baseline_ref, "observations": sources,
        "run_record": reference(&store.run_path(run)?.join("run.json"), &store.root)?,
        "capture_quality": quality, "proposal": proposal,
        "limitations": ["Existing fitter does not propagate measurement uncertainty.",
            "A single production print cannot separate every confounded material/process parameter.",
            "Re-simulate and compare held-out design families before adopting any parameter."], "meta": stamp()});
    write(
        &store.run_path(run)?.join("learning").join(format!(
            "{}.json",
            output["id"].as_str().unwrap_or_default()
        )),
        &output,
    )?;
    Ok(output)
}

fn pointer_value(report: &Value, pointer: &str) -> Result<f64> {
    if !pointer.starts_with('/') {
        return Err(CaptureError::new(
            "invalid_pointer",
            "prediction.pointer must be an explicit JSON Pointer into simulation.json.",
            2,
        ));
    }
    report
        .pointer(pointer)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            CaptureError::new(
                "prediction_feature_missing",
                format!("No predicted numeric value at {pointer}"),
                2,
            )
        })
}

pub fn compare(store: &Store, run: &str, candidate: Option<&Path>) -> Result<Value> {
    let (record, baseline, baseline_ref) = prediction(store, run)?;
    let newer = candidate.map(read).transpose()?;
    if newer
        .as_ref()
        .is_some_and(|x| x.pointer("/gcode/sha256") != record.pointer("/gcode/sha256"))
    {
        return Err(CaptureError::new(
            "prediction_mismatch",
            "Candidate must predict the same captured G-code.",
            5,
        ));
    }
    let mut rows = Vec::new();
    let mut sources = Vec::new();
    for (path, doc) in observations(store, run)? {
        sources.push(reference(&path, &store.root)?);
        let specimen = doc.get("specimen").and_then(Value::as_str).unwrap_or("");
        for measurement in doc
            .pointer("/data/observations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let feature_id = measurement.get("feature_id").and_then(Value::as_str);
            let mut spec = measurement.get("prediction").cloned();
            if spec.is_none()
                && let Some(feature_id) = feature_id
                && let Some((index, feature)) = baseline
                    .pointer("/features/features")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .find(|(_, x)| x.get("id").and_then(Value::as_str) == Some(feature_id))
            {
                if feature
                    .get("specimen")
                    .and_then(Value::as_str)
                    .is_some_and(|x| x != specimen)
                {
                    return Err(CaptureError::new(
                        "prediction_specimen_mismatch",
                        "Feature prediction and measured physical specimen differ.",
                        5,
                    ));
                }
                spec = Some(
                    json!({"pointer": format!("/features/features/{index}/value"), "unit": feature["unit"]}),
                );
            }
            let Some(spec) = spec else {
                continue;
            };
            let Some(measured) = measurement.get("value").and_then(Value::as_f64) else {
                continue;
            };
            if spec.get("unit") != measurement.get("unit") {
                return Err(CaptureError::new(
                    "unit_mismatch",
                    "Prediction and observation units must match explicitly.",
                    2,
                ));
            }
            let pointer = spec.get("pointer").and_then(Value::as_str).ok_or_else(|| {
                CaptureError::new(
                    "invalid_pointer",
                    "prediction.pointer must be an explicit JSON Pointer into simulation.json.",
                    2,
                )
            })?;
            let before = pointer_value(&baseline, pointer)?;
            let after = if let Some(new) = &newer {
                if let Some(feature_id) = feature_id {
                    let feature = new
                        .pointer("/features/features")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .find(|x| x.get("id").and_then(Value::as_str) == Some(feature_id));
                    let feature = feature.ok_or_else(|| {
                        CaptureError::new(
                            "prediction_feature_missing",
                            "Candidate must contain the same named physical feature and unit.",
                            2,
                        )
                    })?;
                    if feature.get("unit") != measurement.get("unit")
                        || feature.get("value").is_none_or(Value::is_null)
                    {
                        return Err(CaptureError::new(
                            "prediction_feature_missing",
                            "Candidate must contain the same named physical feature and unit.",
                            2,
                        ));
                    }
                    Some(
                        feature
                            .get("value")
                            .and_then(Value::as_f64)
                            .ok_or_else(|| {
                                CaptureError::new(
                                    "prediction_feature_missing",
                                    "Candidate feature is not numeric.",
                                    2,
                                )
                            })?,
                    )
                } else {
                    Some(pointer_value(new, pointer)?)
                }
            } else {
                None
            };
            rows.push(json!({"specimen": specimen, "feature": measurement.get("feature"), "unit": measurement.get("unit"),
                "measured": measured, "uncertainty": measurement.get("uncertainty"), "pointer": pointer,
                "baseline": before, "baseline_residual": before - measured, "candidate": after,
                "candidate_residual": after.map(|x| x - measured), "stage": measurement.get("stage"),
                "method": measurement.get("method"), "feature_id": feature_id}));
        }
    }
    if rows.is_empty() {
        return Err(CaptureError::new(
            "no_comparable_measurements",
            "Add measured values with an explicit prediction pointer and unit.",
            1,
        ));
    }
    let output = json!({"schema": "3dp/capture-comparison/1", "id": identifier("comparison"), "run": run,
        "baseline": baseline_ref, "candidate": candidate.map(|p| store.blob(p)).transpose()?,
        "run_record": reference(&store.run_path(run)?.join("run.json"), &store.root)?,
        "observations": sources, "rows": rows, "capture_quality": record.get("quality"),
        "status": "diagnostic_comparison_not_validation", "meta": stamp()});
    write(
        &store.run_path(run)?.join("learning").join(format!(
            "{}.json",
            output["id"].as_str().unwrap_or_default()
        )),
        &output,
    )?;
    Ok(output)
}
