//! Physical measurements enter the archive before any model fitting.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};

use crate::sim_engine::{run::SimOptions, study_command};
use crate::simulation::features;

use super::learning::{observations, prediction};
use super::store::{Store, identifier, read, resolve_ref, safe_id, sha, write};
use super::{CaptureError, Result};

pub fn measure(store: &Store, run: &str, specimen: &str, source: &Path) -> Result<Value> {
    store.check_specimen(run, specimen)?;
    let spec = read(source)?;
    let photo = spec
        .get("photo")
        .and_then(Value::as_str)
        .ok_or_else(|| CaptureError::new("missing_input", "Measurement needs a photo ID.", 2))?;
    let photo_path = store
        .run_path(run)?
        .join("photos")
        .join(format!("{}.json", safe_id(photo)?));
    let doc = read(&photo_path)?;
    if doc.get("specimen").and_then(Value::as_str) != Some(specimen) {
        return Err(CaptureError::new(
            "photo_mismatch",
            "Photo belongs to another specimen.",
            5,
        ));
    }
    resolve_ref(&doc["original"], &store.root)?;
    let measured = features::photo_measure(&spec)
        .map_err(|error| CaptureError::new(error.code, error.message, error.exit_code))?;
    let data = json!({"schema": "3dp/print-observation/1", "observations": [{
        "feature": spec["feature"], "feature_id": spec["feature"], "kind": "dimension",
        "method": measured["method"], "value": measured["value"],
        "uncertainty": measured["uncertainty"], "unit": "mm", "photos": [photo],
        "stage": spec.get("stage").unwrap_or(&doc["stage"]), "registration": measured,
        "registration_input": store.blob(source)?, "source_conversation": spec.get("source_conversation")}]});
    let path = store
        .root
        .join("measurements")
        .join(format!("{}.json", identifier("planar")));
    write(&path, &data)?;
    let result = store.observe(run, specimen, &path)?;
    Ok(json!({"observation": result["id"], "measurement": measured}))
}

fn artifact(path: &Path) -> Result<Value> {
    let path = path.canonicalize().map_err(super::io_error)?;
    if !path.is_file() || path.metadata().map_err(super::io_error)?.len() == 0 {
        return Err(CaptureError::new(
            "missing_artifact",
            format!("Missing or empty artifact: {}", path.display()),
            2,
        ));
    }
    Ok(json!({"path": path.to_string_lossy(), "sha256": sha(&path)?}))
}

pub(super) fn study_context(mut captured: Value, prediction: &Value) -> Result<Value> {
    fn names(value: Option<&Value>) -> Result<BTreeSet<String>> {
        let Some(value) = value else {
            return Ok(BTreeSet::new());
        };
        let items = value.as_array().ok_or_else(|| {
            CaptureError::new(
                "prediction_context_mismatch",
                "Support identity must be an array of exact G-code object names.",
                5,
            )
        })?;
        items
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        CaptureError::new(
                            "prediction_context_mismatch",
                            "Support identity contains an empty or nontext object name.",
                            5,
                        )
                    })
            })
            .collect()
    }
    let analysis = prediction.pointer("/analysis/sacrificial_support_objects");
    let original = prediction.pointer("/context/sacrificial_support_objects");
    let frozen = names(analysis.or(original))?;
    if analysis.is_some() && original.is_some() && names(analysis)? != names(original)? {
        return Err(CaptureError::new(
            "prediction_context_mismatch",
            "The before-print prediction contradicts itself about support identity.",
            5,
        ));
    }
    if let Some(current) = captured.get("sacrificial_support_objects") {
        if names(Some(current))? != frozen {
            return Err(CaptureError::new(
                "prediction_context_mismatch",
                "Captured support identity differs from the before-print prediction.",
                5,
            ));
        }
    } else if !frozen.is_empty() {
        captured["sacrificial_support_objects"] = json!(frozen);
    }
    Ok(captured)
}

/// Build the fully hash-bound study input from captured production prints.
/// The simulator owns fitting and held-out validation of this input.
pub fn learn_inputs(store: &Store, source: &Path) -> Result<(Value, Vec<Value>)> {
    let settings = read(source)?;
    let dataset = store.dataset()?;
    let rows = dataset["rows"].as_array().cloned().unwrap_or_default();
    let ids: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| row.get("run").and_then(Value::as_str).map(str::to_string))
        .collect();
    let mut cases = Vec::new();
    let mut excluded = Vec::new();
    for run in ids {
        let (record, report, before_print_ref) = match prediction(store, &run) {
            Ok(found) => found,
            Err(error) => {
                excluded.push(json!({"run": run, "reason": error.code}));
                continue;
            }
        };
        if record
            .pointer("/quality/complete_telemetry")
            .and_then(Value::as_bool)
            != Some(true)
        {
            excluded.push(json!({"run": run, "reason": "incomplete_telemetry"}));
            continue;
        }
        let context = match study_context(store.local_context(&run)?, &report) {
            Ok(context) => context,
            Err(error) => {
                excluded.push(json!({"run": run, "reason": error.code}));
                continue;
            }
        };
        let mut measured = Vec::new();
        let mut evidence = vec![artifact(&resolve_ref(&before_print_ref, &store.root)?)?];
        let mut selectors = Vec::<Value>::new();
        for (path, doc) in observations(store, &run)? {
            evidence.push(artifact(&path)?);
            for row in doc
                .pointer("/data/observations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(value) = row.get("value").and_then(Value::as_f64) else {
                    continue;
                };
                let Some(uncertainty) = row
                    .get("uncertainty")
                    .and_then(Value::as_f64)
                    .filter(|x| *x > 0.0)
                else {
                    continue;
                };
                if !["as_printed", "on-bed", "before-removal"]
                    .contains(&row.get("stage").and_then(Value::as_str).unwrap_or(""))
                {
                    continue;
                }
                let feature_id = row
                    .get("feature_id")
                    .or_else(|| row.get("feature"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(feature) = report
                    .pointer("/features/features")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|feature| feature.get("id").and_then(Value::as_str) == Some(feature_id))
                else {
                    continue;
                };
                if row
                    .get("photos")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
                {
                    continue;
                }
                if feature
                    .get("specimen")
                    .and_then(Value::as_str)
                    .is_some_and(|s| Some(s) != doc.get("specimen").and_then(Value::as_str))
                {
                    return Err(CaptureError::new(
                        "prediction_specimen_mismatch",
                        "Measured specimen differs from the predicted feature.",
                        5,
                    ));
                }
                if measured
                    .iter()
                    .any(|m: &Value| m.get("feature").and_then(Value::as_str) == Some(feature_id))
                {
                    return Err(CaptureError::new(
                        "duplicate_feature_measurements",
                        "Resolve repeated observations of the same feature before treating them as independent fit data.",
                        1,
                    ));
                }
                for photo in row["photos"].as_array().unwrap() {
                    let photo = photo.as_str().ok_or_else(|| {
                        CaptureError::new("invalid_id", "Photo IDs must be strings.", 2)
                    })?;
                    let photo_path = store
                        .run_path(&run)?
                        .join("photos")
                        .join(format!("{}.json", safe_id(photo)?));
                    let photo_doc = read(&photo_path)?;
                    if photo_doc.get("specimen") != doc.get("specimen") {
                        return Err(CaptureError::new(
                            "photo_mismatch",
                            "Photo and physical measurement identify different specimens.",
                            5,
                        ));
                    }
                    evidence.push(artifact(&photo_path)?);
                    evidence.push(artifact(&resolve_ref(
                        &photo_doc["original"],
                        &store.root,
                    )?)?);
                }
                measured.push(json!({"feature": feature_id, "value": value, "unit": row.get("unit"),
                    "uncertainty": uncertainty, "method": row.get("method"), "specimen": doc.get("specimen")}));
                if !selectors.contains(&feature["selector"]) {
                    selectors.push(feature["selector"].clone());
                }
            }
        }
        if measured.is_empty() {
            excluded.push(json!({"run": run, "reason": "no_eligible_measured_features"}));
            continue;
        }
        let group = rows
            .iter()
            .find(|row| row.get("run").and_then(Value::as_str) == Some(run.as_str()))
            .ok_or_else(|| {
                CaptureError::new("capture_artifact_changed", "Dataset row disappeared.", 5)
            })?;
        let prepared = store.input_refs(&run)?;
        let case = json!({"gcode": artifact(&resolve_ref(&record["gcode"], &store.root)?)?,
            "features": selectors, "context": context, "group": group["validation_group"], "split": group["split"],
            "observations": measured, "evidence": evidence, "prospective_evidence": true,
            "capture_record": artifact(&store.run_path(&run)?.join("run.json"))?,
            "before_print_prediction": evidence[0],
            "prepared_input": artifact(&resolve_ref(&prepared[0], &store.root)?)?});
        cases.push(case);
    }
    if cases.is_empty() {
        return Err(CaptureError::new(
            "no_learning_data",
            "No captured production print has eligible measured features yet. Preserve photos and measurements in its print thread.",
            1,
        ));
    }
    let spec = json!({"schema": "3dp/sim-study/1", "model": settings.get("model"),
        "parameters": settings.get("parameters").unwrap_or(&json!([])), "cases": cases,
        "iterations": settings.get("iterations").unwrap_or(&json!(4)),
        "simulation": settings.get("simulation").unwrap_or(&json!({}))});
    Ok((spec, excluded))
}

pub fn learn(store: &Store, source: &Path, output: &Path) -> Result<Value> {
    let (spec, excluded) = learn_inputs(store, source)?;
    let temp = std::env::temp_dir().join(format!(
        "3dp-capture-study-{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| {
        write(&temp, &spec)?;
        let mut result = study_command::study_command(&temp, output, &SimOptions::default())
            .map_err(|error| CaptureError::new(error.code, error.message, error.exit_code))?;
        result["excluded_runs"] = json!(excluded);
        Ok(result)
    })();
    let _ = std::fs::remove_file(temp);
    result
}

#[cfg(test)]
mod tests {
    use super::study_context;
    use serde_json::json;

    #[test]
    fn learning_retains_frozen_sacrificial_support_identity() {
        let captured = json!({"project":"pin test", "material":{"polymer":"PLA"}});
        let predicted = json!({"context":{"sacrificial_support_objects":["pin-supports"]},
            "analysis":{"sacrificial_support_objects":["pin-supports"]}});
        let merged = study_context(captured.clone(), &predicted).unwrap();
        assert_eq!(merged["material"], captured["material"]);
        assert_eq!(
            merged["sacrificial_support_objects"],
            json!(["pin-supports"])
        );
        let changed = json!({"sacrificial_support_objects":["other-support"]});
        assert_eq!(
            study_context(changed, &predicted).unwrap_err().code,
            "prediction_context_mismatch"
        );
        let omitted_in_prediction = json!({"analysis":{"sacrificial_support_objects":[]}});
        assert_eq!(
            study_context(
                json!({"sacrificial_support_objects":["pin-supports"]}),
                &omitted_in_prediction
            )
            .unwrap_err()
            .code,
            "prediction_context_mismatch"
        );
        assert_eq!(
            study_context(
                json!({"sacrificial_support_objects":["pin-supports"]}),
                &json!({})
            )
            .unwrap_err()
            .code,
            "prediction_context_mismatch"
        );
        assert_eq!(
            study_context(
                json!({}),
                &json!({"analysis":{"sacrificial_support_objects":[]},
                "context":{"sacrificial_support_objects":["pin-supports"]}})
            )
            .unwrap_err()
            .code,
            "prediction_context_mismatch"
        );
    }
}
