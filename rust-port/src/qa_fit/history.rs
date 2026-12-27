//! A read-only view of the original measurement records, rebuilt on each query.
//! A second reading or another copy of a record must never count as another print.

use super::{QaFailure, median, refuse, round};
use crate::{docs_authorisation, docs_input, docs_machine::moment, docs_other, evidence};
use chrono::{DateTime, FixedOffset};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

struct Sample {
    taken: DateTime<FixedOffset>,
    conditions: Value,
    source: evidence::Artifact,
    measurement: Value,
    approval: String,
    features: Vec<Feature>,
}

struct Feature {
    identity: Value,
    error: f64,
    spread: f64,
}

fn read_bound(base: &Path, item: &Value) -> Result<(PathBuf, Value), String> {
    let path = base.join(item["path"].as_str().ok_or("Missing evidence path")?);
    let (source, data) = docs_input::read_one(&path).map_err(|e| e.message)?;
    if item["sha256"] != evidence::digest(&source).map_err(|e| e.to_string())? {
        return Err(format!("Evidence changed: {}", source.display()));
    }
    Ok((source, data))
}

// A matching request filename and digest alone do not prove that these readings
// are the ones the operator confirmed. Compare by feature ID, not array position.
fn check_readback(doc: &Value, request: &Value) -> Result<(), String> {
    if request["id"] != doc["id"]
        || request["design_id"] != doc["part"]["design_id"]
        || request["cad_rev"] != doc["part"]["cad_rev"]
        || request["instrument"] != doc["instrument"]
        || request["stage"] != doc["stage"]
    {
        return Err("Readback identity, measurement stage or instrument differs".into());
    }
    let rows = request["feature"]
        .as_array()
        .ok_or("Request needs [[feature]] entries")?;
    for feature in doc["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["confidence"] == "measured")
    {
        let mut matches = rows.iter().filter(|r| r["id"] == feature["id"]);
        let row = matches
            .next()
            .ok_or_else(|| format!("Missing readback for {}", feature["id"]))?;
        let readings = row["measured_mm"].as_array().ok_or("Missing readings")?;
        if matches.next().is_some()
            || row["axis"] != feature["axis"]
            || row["kind"] != feature["kind"]
            || row["nominal_mm"].as_f64() != feature["nominal_mm"].as_f64()
            || !readings.iter().map(Value::as_f64).eq(feature["measured_mm"]
                .as_array()
                .unwrap()
                .iter()
                .map(Value::as_f64))
        {
            return Err(format!("Readback mismatch for {}", feature["id"]));
        }
    }
    Ok(())
}

fn sample(path: &Path) -> Result<Sample, String> {
    let source = evidence::artifact(path).map_err(|e| e.to_string())?;
    let (_, doc) = docs_input::read_one(&source.path).map_err(|e| e.message)?;
    if doc["schema"] != "3dp/measurement/1" {
        return Err("Expected 3dp/measurement/1".into());
    }
    let validated = docs_other::validate(&source.path, true)
        .map_err(|e| format!("{}: {}", e.field, e.message))?;
    evidence::verify(&source).map_err(|_| "Measurement changed during validation")?;
    // Scale/offset need multiple nominal sizes. Observing one feature over time
    // does not, and we never extrapolate these errors into settings.
    for gate in &validated.gates {
        if gate["ok"] != true
            && !matches!(
                gate["id"].as_str(),
                Some("two_nominals_per_axis" | "two_hole_sizes")
            )
        {
            return Err(format!("{}: {}", gate["id"], gate["detail"]));
        }
    }
    let base = source.path.parent().unwrap();
    let (_, request) = read_bound(base, &doc["readback"])?;
    check_readback(&doc, &request)?;
    let print = &doc["print"];
    let (auth_path, auth) = read_bound(base, &print["authorisation"])
        .map_err(|e| format!("print.authorisation: {e}"))?;
    let verified = docs_authorisation::validate(&auth_path, true).map_err(|e| e.message)?;
    if let Some(gate) = verified.gates.iter().find(|g| g["ok"] != true) {
        return Err(format!("Unmet print check: {}", gate["id"]));
    }
    if auth["gcode"]["sha256"] != print["gcode_sha256"] {
        return Err("Measurement and authorised G-code hashes differ".into());
    }
    let time = |v: &Value| moment(v, "timestamp").map_err(|e| e.message);
    let taken = time(&doc["taken_utc"])?;
    if taken < time(&auth["confirmation"]["utc"])?
        || taken > time(&doc["readback"]["confirmed_utc"])?
    {
        return Err("Expected approval, measurement, then confirmed readback in that order".into());
    }
    let profiles: Vec<_> = auth["input_profiles"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| json!({"role":p["role"],"sha256":p["sha256"]}))
        .collect();
    let materials: Vec<_> = auth["material"].as_array().unwrap().iter().map(|m| {
        json!({"tool": m["tool"], "name": m["name"], "type": m["type"], "box_slot": m["box_slot"]})
    }).collect();
    if !materials
        .iter()
        .any(|m| m["type"] == print["material"]["type"])
    {
        return Err("Measurement material type is absent from the authorised job".into());
    }
    let start = &auth["print_start"];
    let mut schedule = auth["temperature_schedule"].clone();
    schedule.sort_all_objects();
    let schedule_sha = evidence::digest_bytes(schedule.to_string().as_bytes());

    // Different profiles, mounting/finishing stages, and even revisions of a
    // coupon represent different experiments. Keep absent values visible.
    let mut conditions = json!({
        "design_id":doc["part"]["design_id"],"cad_rev":doc["part"]["cad_rev"],
        "params":doc["part"]["params"],"source_model_sha256":auth["source_model"]["sha256"],
        "printer":auth["printer"]["id"],"printer_software":auth["printer"]["software_version"],
        "profiles":profiles,"tool_materials":materials,"footprint":auth["footprint"],
        "temperature_schedule_sha256":schedule_sha,
        "print_start":{"bed_c":start["bed_c"],"hotend_c":start["hotend_c"],
            "chamber_c":start["chamber_c"],"extruder":start["extruder"]},
        "material":print["material"],"nozzle_mm":print["nozzle_mm"],
        "layer_height_mm":print["layer_height_mm"],"calibration_ref":print["calibration_ref"],
        "orientation":print["orientation"],"bed_position_mm":print["bed_position_mm"],
        "temps_c":print["temps_c"],"stage":doc["stage"],"instrument":doc["instrument"]
    });
    if doc["stage"].is_null()
        || print["orientation"].is_null()
        || auth["source_model"]["sha256"].is_null()
    {
        conditions["exact_gcode_sha256"] = print["gcode_sha256"].clone();
    }
    conditions.sort_all_objects();
    let mut features = Vec::new();
    for (feature, stats) in doc["features"].as_array().unwrap().iter().zip(
        validated.summary.as_ref().unwrap()["features"]
            .as_array()
            .unwrap(),
    ) {
        if feature["confidence"] == "measured" && feature["kind"] != "derived" {
            let mut key = json!({"id":feature["id"],"kind":feature["kind"],"axis":feature["axis"],
                "nominal_mm":feature["nominal_mm"].as_f64(),"z_mm":feature["z_mm"],"through":feature["through"],
                "instrument":feature["instrument"]});
            key.sort_all_objects();
            features.push(Feature {
                identity: key,
                error: stats["error_mm"].as_f64().unwrap(),
                spread: stats["spread_mm"].as_f64().unwrap(),
            });
        }
    }
    if features.is_empty() && doc["defects"].as_array().is_none_or(Vec::is_empty) {
        return Err("No directly measured features or reported defects".into());
    }
    Ok(Sample {
        taken,
        conditions,
        source,
        measurement: doc,
        approval: format!(
            "{}:{}",
            auth["gate"]["sha256"], auth["gate"]["rendered_utc"]
        ),
        features,
    })
}

fn summarize(mut samples: Vec<Sample>) -> Value {
    samples.sort_by_key(|s| s.taken);
    let conditions = &samples[0].conditions;
    let mut by_feature = BTreeMap::<String, Vec<(usize, &Feature)>>::new();
    let mut defects = BTreeMap::<String, BTreeSet<usize>>::new();
    let mut sources = Vec::new();
    for (index, s) in samples.iter().enumerate() {
        let d = &s.measurement;
        sources.push(json!({"measurement":s.source,"id":d["id"],"taken_utc":d["taken_utc"],
            "authorisation_sha256":d["print"]["authorisation"]["sha256"],"gcode_sha256":d["print"]["gcode_sha256"],
            "ambient_c":d["ambient_c"],"defects":d["defects"]}));
        for defect in d["defects"].as_array().into_iter().flatten() {
            defects
                .entry(defect["code"].as_str().unwrap().to_owned())
                .or_default()
                .insert(index);
        }
        for f in &s.features {
            by_feature
                .entry(f.identity.to_string())
                .or_default()
                .push((index, f));
        }
    }
    let mut features = Vec::new();
    for points in by_feature.into_values() {
        let feature = &points[0].1.identity;
        let mut errors: Vec<_> = points.iter().map(|(_, f)| f.error).collect();
        let readings: Vec<_> = points.iter().map(|(index,f)| {
            json!({"source_index": index, "error_mm": f.error, "spread_mm": f.spread})
        }).collect();
        let delta = errors.last().unwrap() - errors[0];
        let mid = median(&mut errors);
        let (lo, hi) = (errors[0], *errors.last().unwrap());
        let status = if errors.len() == 1 {
            "single_observation"
        } else if lo > 0.0 {
            "all_above_nominal"
        } else if hi < 0.0 {
            "all_below_nominal"
        } else {
            "mixed_or_on_nominal"
        };
        features.push(
            json!({"feature":feature,"measurements":readings,"observations":errors.len(),
            "median_error_mm":round(mid,4),"range_mm":[lo,hi],"direction":status,
            "last_minus_first_mm":(errors.len()>1).then(||round(delta,4))}),
        );
    }
    let defects: Vec<_> = defects.into_iter().map(|(code,indices)| {
        json!({"code":code,"source_indices":indices,"observations":indices.len(),"recurring":indices.len()>1})
    }).collect();
    let next = if samples.len() == 1 {
        "Compare another independently measured print under the same conditions before inferring repeatability."
    } else if defects.iter().any(|d| d["recurring"] == true) {
        "Compare the linked defect locations and photos. Isolate one process or design variable before adjusting compensation."
    } else {
        "Check error ranges against the feature tolerance and instrument resolution. Use qa fit on each source with two sizes per axis to investigate scale and offset."
    };
    json!({"conditions":conditions,"sources":sources,"features":features,"defects":defects,"next":next})
}

pub fn compare(projects: &[PathBuf], mut paths: Vec<PathBuf>) -> Result<Value, QaFailure> {
    for project in projects {
        let dir = project.join("qa/measurement");
        let fail =
            |e: std::io::Error| refuse("missing_input", format!("{}: {e}", dir.display()), 2);
        for item in std::fs::read_dir(&dir).map_err(fail)? {
            let path = item.map_err(fail)?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Err(refuse(
            "missing_input",
            "Give measurement JSON files or --project PATH with qa/measurement/*.json.",
            2,
        ));
    }
    let mut excluded = Vec::new();
    let mut seen = BTreeSet::new();
    let mut groups = BTreeMap::<String, Vec<Sample>>::new();
    for path in paths {
        match sample(&path) {
            Ok(s) => {
                if seen.insert(s.source.sha256.clone()) {
                    groups.entry(s.conditions.to_string()).or_default().push(s);
                }
            }
            Err(reason) => excluded.push(json!({"path":path,"reason":reason})),
        }
    }
    let mut reports = Vec::new();
    for group in groups.into_values() {
        // Refuse ambiguous replicates instead of selecting the most flattering
        // measurement or counting the same print/readback twice.
        let mut counts = BTreeMap::<String, usize>::new();
        let keys = |s: &Sample| {
            [
                s.approval.clone(),
                s.measurement["readback"]["sha256"].to_string(),
            ]
        };
        for sample in &group {
            for key in keys(sample) {
                *counts.entry(key).or_default() += 1;
            }
        }
        let mut keep = Vec::new();
        for sample in group {
            if keys(&sample).iter().any(|key| counts[key] > 1) {
                excluded.push(json!({"path":sample.source.path,
                    "reason":"Repeated print authorisation or readback. Supply one measurement record per print and stage."}));
            } else {
                keep.push(sample);
            }
        }
        if !keep.is_empty() {
            reports.push(summarize(keep));
        }
    }
    Ok(json!({"groups":reports,"excluded":excluded,
        "scope":"Reported measurements and defects, grouped by recorded conditions. Errors are measured minus nominal in mm. Missing conditions are unknown. Authorisation alone cannot establish physical success. No settings changed."}))
}
