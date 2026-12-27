use super::*;

pub(super) fn document(
    item: &Artifact,
    budget: &mut DocumentBudget,
) -> Result<Value, ManufacturingFailure> {
    let raw = budget.read(item)?;
    let raw = std::str::from_utf8(&raw).map_err(|e| {
        fail(
            "invalid_document",
            e.to_string(),
            2,
            "Use a UTF-8 source document.",
        )
    })?;
    let suffix = item.path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let parse_error = |e: String| {
        fail(
            "invalid_document",
            e,
            2,
            "Use existing JSON, TOML or single fenced-JSON source documents.",
        )
    };
    let value = match suffix {
        "md" | "markdown" => {
            let fences = regex::Regex::new(r"(?ms)^```json\s*$\n?(.*?)^```\s*$").unwrap();
            let blocks: Vec<_> = fences.captures_iter(raw).collect();
            if blocks.len() != 1 {
                return Err(parse_error(
                    "Expected exactly one fenced JSON block.".into(),
                ));
            }
            serde_json::from_str(&blocks[0][1]).map_err(|e| parse_error(e.to_string()))?
        }
        "toml" => {
            let value: toml::Value = toml::from_str(raw).map_err(|e| parse_error(e.to_string()))?;
            serde_json::to_value(value).map_err(|e| parse_error(e.to_string()))?
        }
        _ => serde_json::from_str(raw).map_err(|e| parse_error(e.to_string()))?,
    };
    Ok(value)
}

fn member(value: &Value, base: &Path) -> Result<Artifact, ManufacturingFailure> {
    let mut item: Artifact = serde_json::from_value(value.clone()).map_err(|e| {
        fail(
            "missing_binding",
            e.to_string(),
            2,
            "Supply the existing path and SHA-256 artifact record.",
        )
    })?;
    resolve(&mut item, base)?;
    Ok(item)
}

fn under(item: &Artifact, directory: &Path) -> Result<(), ManufacturingFailure> {
    if !item.path.starts_with(directory) {
        return Err(fail(
            "workspace_mismatch",
            format!(
                "{} is not under {}",
                item.path.display(),
                directory.display()
            ),
            2,
            "Choose the exact source record in this workspace; do not relocate the source layout.",
        ));
    }
    Ok(())
}

fn expected_file(item: &Artifact, path: &Path) -> Result<(), ManufacturingFailure> {
    if crate::native_slice::resolver::identity(path).ok().as_ref() != Some(&item.path) {
        return Err(fail(
            "workspace_mismatch",
            format!("Expected {}", path.display()),
            2,
            "Bind this workspace's own job.json or scene.json.",
        ));
    }
    Ok(())
}

fn schema(value: &Value, expected: &str) -> Result<(), ManufacturingFailure> {
    if value["schema"] != expected {
        return Err(fail(
            "workspace_schema",
            format!("Expected {expected}"),
            2,
            "Use an existing 3dp source document of the supported schema.",
        ));
    }
    Ok(())
}

fn scene_millimetres(units: &Value) -> bool {
    let (Some(scale), Some(factor)) = (
        units["scale_length"].as_f64(),
        units["scene_unit_to_mm"].as_f64(),
    ) else {
        return false;
    };
    // scene_worker.inventory records Blender's scale_length and its product by
    // 1000. Blender stores the assigned .001 in f32, then Python widens it:
    // .0010000000474974513 -> 1.0000000474974513. Admit that representation and
    // exact f64 .001, not the worker's broader authoring/export tolerance. This
    // is a representation bound, not permission to rescale the current STL
    // (the worker explicitly exports with use_scene_unit=false).
    let nominal_scale = 0.001_f64;
    let f32_scale = f64::from(0.001_f32);
    let scale_roundoff = (f32_scale - nominal_scale).abs();
    let factor_roundoff = (f32_scale * 1000.0 - 1.0).abs();
    let arithmetic_roundoff = 4.0 * f64::EPSILON;
    units["system"] == "METRIC"
        && scale.is_finite()
        && factor.is_finite()
        && (scale - nominal_scale).abs() <= scale_roundoff + arithmetic_roundoff * nominal_scale
        && (factor - 1.0).abs() <= factor_roundoff + arithmetic_roundoff
        && (factor - scale * 1000.0).abs() <= arithmetic_roundoff
}

pub(super) fn adapt(
    root: &Path,
    source: &mut WorkspaceSource,
    budget: &mut DocumentBudget,
) -> Result<SourceBinding, ManufacturingFailure> {
    match source {
        WorkspaceSource::Model { export_record } => {
            super::model::adapt(root, export_record, budget)
        }
        WorkspaceSource::Engineered {
            brief,
            cad,
            export_index,
        } => {
            resolve(brief, root)?;
            resolve(cad, root)?;
            under(brief, &root.join("brief"))?;
            under(cad, &root.join("cad"))?;
            let b = document(brief, budget)?;
            let c = document(cad, budget)?;
            schema(&b, "3dp/brief/1")?;
            schema(&c, "3dp/cad-part/1")?;
            let base = cad.path.parent().unwrap();
            let editable = member(&c["source"], base)?;
            let export = c["exports"]
                .as_array()
                .and_then(|items| items.get(*export_index))
                .ok_or_else(|| {
                    fail(
                        "missing_export",
                        "CAD export_index is absent.",
                        2,
                        "Choose an explicit existing exports[] index in the CAD record.",
                    )
                })?;
            if !matches!(export["format"].as_str(), Some("stl" | "3mf")) {
                return Err(fail(
                    "unsupported_geometry",
                    "The initial plan requires a recorded STL or 3MF export.",
                    2,
                    "Export the accepted CAD using the existing CAD record workflow.",
                ));
            }
            let mesh = member(&export["file"], base)?;
            let mut records = vec![brief.clone(), cad.clone(), editable];
            if c["brief"].is_null() {
                return Err(fail(
                    "missing_binding",
                    "CAD record has no bound brief.",
                    2,
                    "Record the exact design brief with the CAD export before freezing its intent.",
                ));
            }
            if !c["brief"].is_null() {
                let declared = member(&c["brief"], base)?;
                if declared != *brief {
                    return Err(fail(
                        "intent_mismatch",
                        "CAD record binds a different brief.",
                        5,
                        "Use the exact recorded brief or record a new CAD revision.",
                    ));
                }
            }
            for key in ["export_check", "measure", "manufacturing", "printability"] {
                if !c["checks"][key].is_null() {
                    let report = member(&c["checks"][key], base)?;
                    let parsed = document(&report, budget)?;
                    if key == "export_check" {
                        crate::docs_cad::export_verdict(&parsed, &json!(mesh.sha256)).map_err(|message|
                            fail("export_unclean", message, 1, "Restore the matching export check or record a new accepted CAD export."))?;
                    }
                    records.push(report);
                }
            }
            crate::docs_brief::validate(&brief.path, true).map_err(|e|
                fail("invalid_brief", e.message, 2, "Repair the existing design brief document without discarding its requirements."))?;
            let checked = crate::docs_cad::validate(&cad.path, true).map_err(|e| {
                fail(
                    "invalid_cad_record",
                    e.message,
                    2,
                    "Use a structurally valid CAD record and its exact export-check artifacts.",
                )
            })?;
            let qualified = checked.gates.iter().all(|gate| gate["ok"] == true);
            Ok(SourceBinding {
                layout: WorkspaceKind::Engineered,
                model_export: None,
                records,
                accepted_nominal: mesh,
                source_to_nominal: IDENTITY,
                declared_geometry_checks_passed: Some(qualified),
                scene_objects: vec![],
                scene_features: Default::default(),
                intent_documents: vec![brief.clone()],
            })
        }
        WorkspaceSource::Artwork {
            job,
            candidate_record,
            source_to_nominal,
        } => {
            resolve(job, root)?;
            resolve(candidate_record, root)?;
            expected_file(job, &root.join("job.json"))?;
            under(candidate_record, &root.join("attempts"))?;
            if candidate_record.path.file_name().and_then(|s| s.to_str()) != Some("result.json") {
                return Err(fail(
                    "invalid_candidate",
                    "Artwork requires a terminal result.json.",
                    2,
                    "Choose an exact completed or needs_attention candidate attempt, never newest implicitly.",
                ));
            }
            let j = document(job, budget)?;
            let c = document(candidate_record, budget)?;
            schema(&j, "3dp/job/1")?;
            schema(&c, "3dp/attempt/1")?;
            if j["units"] != "mm" || j["up"] != "Z" {
                return Err(fail(
                    "unit_mismatch",
                    "Artwork job must explicitly use mm and Z-up.",
                    2,
                    "Normalize through an explicit authoring revision; slice-plan does not rescale geometry.",
                ));
            }
            if !matches!(c["state"].as_str(), Some("completed" | "needs_attention"))
                || c["candidate"]["id"].as_str().is_none()
                || c["attempt"] != c["candidate"]["id"]
                || candidate_record
                    .path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|s| s.to_str())
                    != c["attempt"].as_str()
            {
                return Err(fail(
                    "invalid_candidate",
                    "The record is not a terminal exact candidate.",
                    2,
                    "Finish the source attempt and select its exact candidate ID.",
                ));
            }
            if member(&c["job_spec"], root)? != *job {
                return Err(fail(
                    "stale_source",
                    "Candidate binds a different job specification.",
                    5,
                    "Choose a candidate produced from this immutable job.json.",
                ));
            }
            let actual: Transform = serde_json::from_value(c["candidate"]["source_matrix"].clone())
                .map_err(|_| fail("transform_mismatch", "Candidate lacks an explicit source_matrix.", 2,
                    "Bind a normalization record with its complete source-to-nominal transform."))?;
            validate_transform(&actual)?;
            if &actual != source_to_nominal {
                return Err(fail(
                    "transform_mismatch",
                    "Declared normalization differs from candidate source_matrix.",
                    5,
                    "Copy the exact known transform; never infer identity from a missing transform.",
                ));
            }
            let mut ancestry = Vec::new();
            let mut current = c.clone();
            let mut seen = BTreeSet::new();
            let mut ancestry_records = Vec::new();
            loop {
                let id = current["candidate"]["id"].as_str().ok_or_else(|| {
                    fail(
                        "invalid_candidate",
                        "Candidate ancestry lacks an ID.",
                        2,
                        "Restore exact candidate ancestry.",
                    )
                })?;
                if !seen.insert(id.to_owned()) {
                    return Err(fail(
                        "candidate_cycle",
                        "Candidate ancestry cycles.",
                        5,
                        "Restore the immutable acyclic source history.",
                    ));
                }
                ancestry.push(current.clone());
                let Some(parent) = current["candidate"]["parent"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                else {
                    break;
                };
                if parent.contains('/') || parent.contains('\\') || parent == "." || parent == ".."
                {
                    return Err(fail(
                        "invalid_candidate",
                        "Invalid ancestor ID.",
                        2,
                        "Use the original attempt identifier.",
                    ));
                }
                let parent_record =
                    evidence::artifact(&root.join("attempts").join(parent).join("result.json"))
                        .map_err(io_failure)?;
                let prior = document(&parent_record, budget)?;
                if prior["candidate"]["id"] != parent
                    || prior["candidate"]["mesh"] != current["candidate"]["parent_mesh"]
                    || member(&prior["job_spec"], root)? != *job
                    || !matches!(
                        prior["state"].as_str(),
                        Some("completed" | "needs_attention")
                    )
                {
                    return Err(fail(
                        "parent_changed",
                        "Candidate ancestry no longer matches its bound parent mesh/job.",
                        5,
                        "Restore the exact parent attempt.",
                    ));
                }
                ancestry_records.push(parent_record);
                current = prior;
            }
            // effective_spec scans in reverse; ancestry is newest-to-oldest here.
            ancestry.reverse();
            let effective = crate::jobs::effective_spec(&j, &ancestry).map_err(|e| {
                fail(
                    e.code,
                    e.message,
                    e.exit_code,
                    "Restore the selected candidate's generation source artifacts.",
                )
            })?;
            let mesh = member(&c["candidate"]["mesh"], root)?;
            let mut records = vec![
                job.clone(),
                candidate_record.clone(),
                member(&effective["source"], root)?,
            ];
            records.extend(ancestry_records);
            for row in &ancestry {
                if let Some(fields) = row["generation_source"].as_object() {
                    for value in fields
                        .values()
                        .filter(|v| v.get("path").is_some() && v.get("sha256").is_some())
                    {
                        records.push(member(value, root)?);
                    }
                }
            }
            let mut intent = vec![job.clone()];
            if !j["recipe"].is_null() {
                let recipe = member(&j["recipe"], root)?;
                let recipe_document = document(&recipe, budget)?;
                let normalized_recipe =
                    crate::recipe::validate(&recipe_document, recipe.path.parent().unwrap())
                        .map_err(|e| {
                            fail(
                                e.code,
                                e.message,
                                e.exit_code,
                                "Use the existing validated artwork recipe format.",
                            )
                        })?;
                fn collect(
                    value: &Value,
                    root: &Path,
                    records: &mut Vec<Artifact>,
                ) -> Result<(), ManufacturingFailure> {
                    if value.get("path").is_some() && value.get("sha256").is_some() {
                        records.push(member(value, root)?);
                    } else if let Some(map) = value.as_object() {
                        for child in map.values() {
                            collect(child, root, records)?;
                        }
                    } else if let Some(items) = value.as_array() {
                        for child in items {
                            collect(child, root, records)?;
                        }
                    }
                    Ok(())
                }
                collect(
                    &normalized_recipe,
                    recipe.path.parent().unwrap(),
                    &mut records,
                )?;
                if recipe_document["construction"]["openings"] == "may_close"
                    && recipe_document["protected_features"]
                        .as_array()
                        .is_some_and(|features| {
                            features.iter().any(|feature| feature["kind"] == "opening")
                        })
                {
                    return Err(fail(
                        "conflicting_intent",
                        "The recipe permits closing openings but also protects an opening.",
                        1,
                        "Resolve the conflicting intent in an explicit recipe revision before freezing a plan.",
                    ));
                }
                records.push(recipe.clone());
                intent.push(recipe);
            }
            for key in ["inspection", "export_check", "regions"] {
                if !c["candidate"][key].is_null() {
                    records.push(member(&c["candidate"][key], root)?);
                }
            }
            Ok(SourceBinding {
                layout: WorkspaceKind::Artwork,
                model_export: None,
                records,
                accepted_nominal: mesh,
                source_to_nominal: actual,
                declared_geometry_checks_passed: c["candidate"]["checks_passed"].as_bool(),
                scene_objects: vec![],
                scene_features: Default::default(),
                intent_documents: intent,
            })
        }
        WorkspaceSource::Scene {
            export_record,
            feature_records,
        } => {
            // scene.json is mutable and is used only to identify the workspace.
            // All semantic input below comes from immutable feature attempts.
            if !root.join("scene.json").is_file() {
                return Err(fail(
                    "workspace_schema",
                    "Scene workspace requires scene.json.",
                    2,
                    "Use the existing scene workspace.",
                ));
            }
            resolve(export_record, root)?;
            under(export_record, &root.join("attempts"))?;
            let e = document(export_record, budget)?;
            if e["action"] != "export" {
                return Err(fail(
                    "unsupported_scene_export",
                    "Expected the existing scene export record.",
                    2,
                    "Export an exact scene selection; construction/material-volume exports need their own adapter.",
                ));
            }
            let exported_scene = member(&e["scene"], root)?;
            let report = member(&e["report"], root)?;
            let r = document(&report, budget)?;
            let names = r["source_objects"].as_array().ok_or_else(|| {
                fail(
                    "lost_mapping",
                    "Scene export lacks source_objects.",
                    1,
                    "Re-export with the source-object inventory intact.",
                )
            })?;
            let mut objects = Vec::new();
            for name in names {
                let name = name.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                    fail(
                        "lost_mapping",
                        "Invalid scene object membership.",
                        1,
                        "Re-export the exact scene objects.",
                    )
                })?;
                objects.push(name.to_owned());
            }
            if objects.is_empty() {
                return Err(fail(
                    "lost_mapping",
                    "Empty scene export membership.",
                    1,
                    "Export the explicitly selected source objects.",
                ));
            }
            // Only immutable feature declarations at or before this export can
            // contribute intent. Later revisions/features never invalidate a
            // retained export, and supplied subsets cannot hide earlier intent.
            let export_index = export_record
                .path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .and_then(|s| s.split('-').next())
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| {
                    fail(
                        "invalid_scene_export",
                        "Export is not in a numbered scene attempt.",
                        2,
                        "Choose an existing attempts/NNNN-export/record.json.",
                    )
                })?;
            let mut history = std::collections::BTreeMap::new();
            for entry in fs::read_dir(root.join("attempts")).map_err(io_failure)? {
                let entry = entry.map_err(io_failure)?;
                let name = entry.file_name();
                let Some(index) = name
                    .to_str()
                    .and_then(|s| s.split('-').next())
                    .and_then(|s| s.parse::<u64>().ok())
                else {
                    continue;
                };
                if index > export_index || !entry.file_type().map_err(io_failure)?.is_dir() {
                    continue;
                }
                let path = entry.path().join("record.json");
                if path.is_file() && history.insert(index, path).is_some() {
                    return Err(fail(
                        "ambiguous_scene_history",
                        "Duplicate scene attempt index before the selected export.",
                        5,
                        "Restore the original immutable scene attempt history.",
                    ));
                }
            }
            let mut applicable = Vec::new();
            for path in history.values() {
                let record = evidence::artifact(path).map_err(io_failure)?;
                let value = document(&record, budget)?;
                if value["action"] != "feature" {
                    continue;
                }
                let members: Vec<String> = serde_json::from_value(value["objects"].clone())
                    .map_err(|_| {
                        fail(
                            "lost_mapping",
                            "Scene feature history lacks object membership.",
                            1,
                            "Restore the original scene feature record.",
                        )
                    })?;
                if !members.is_empty() && members.iter().all(|name| objects.contains(name)) {
                    applicable.push(record);
                }
            }
            for supplied in feature_records.iter_mut() {
                resolve(supplied, root)?;
                if !applicable.contains(supplied) {
                    return Err(fail(
                        "scene_intent_mismatch",
                        "Supplied feature does not belong to the selected export's applicable history.",
                        5,
                        "Use feature records at or before this export whose complete object membership is exported.",
                    ));
                }
            }
            *feature_records = applicable;
            let mut records = vec![export_record.clone(), exported_scene, report];
            if !e["policy"].is_null() {
                records.push(member(&e["policy"], root)?);
            }
            let mut scene_features = std::collections::BTreeMap::new();
            for record in feature_records.iter_mut() {
                resolve(record, root)?;
                under(record, &root.join("attempts"))?;
                let f = document(record, budget)?;
                if f["action"] != "feature" {
                    return Err(fail(
                        "missing_binding",
                        "Expected an immutable scene feature record.",
                        2,
                        "Use attempts/NNNN-feature/record.json, not mutable scene.json.",
                    ));
                }
                let name = f["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| {
                        fail(
                            "lost_mapping",
                            "Scene feature record lacks a name.",
                            1,
                            "Restore the original feature record.",
                        )
                    })?;
                let members: Vec<String> =
                    serde_json::from_value(f["objects"].clone()).map_err(|_| {
                        fail(
                            "lost_mapping",
                            "Scene feature lacks object membership.",
                            1,
                            "Restore the original feature record.",
                        )
                    })?;
                let inventory = member(&f["inventory"], root)?;
                let inv = document(&inventory, budget)?;
                if !scene_millimetres(&inv["units"]) {
                    return Err(fail(
                        "unit_mismatch",
                        "Feature inventory does not declare millimetre coordinates.",
                        2,
                        "Correct the authoring units and record a new scene feature/export revision.",
                    ));
                }
                if members.is_empty()
                    || members.iter().any(|member| {
                        !inv["objects"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|item| item["name"] == *member))
                    })
                {
                    return Err(fail(
                        "lost_mapping",
                        "Feature membership is absent from its bound inventory.",
                        1,
                        "Restore or explicitly revise the feature's source inventory.",
                    ));
                }
                if scene_features.insert(name.to_owned(), members).is_some() {
                    return Err(fail(
                        "lost_mapping",
                        "Ambiguous duplicate scene feature records.",
                        1,
                        "Select one exact immutable definition per semantic feature.",
                    ));
                }
                records.extend([record.clone(), inventory]);
            }
            Ok(SourceBinding {
                layout: WorkspaceKind::Scene,
                model_export: None,
                records,
                accepted_nominal: member(&e["mesh"], root)?,
                source_to_nominal: IDENTITY,
                declared_geometry_checks_passed: r["geometry_gate_passed"].as_bool(),
                scene_objects: objects,
                scene_features,
                intent_documents: feature_records.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_units_accept_blender_f32_roundoff_but_reject_real_scale_changes() {
        let scale = f64::from(0.001_f32);
        assert_ne!(scale * 1000.0, 1.0);
        assert!(scene_millimetres(
            &json!({"system":"METRIC", "scale_length":scale,
            "scene_unit_to_mm":scale * 1000.0})
        ));
        assert!(scene_millimetres(
            &json!({"system":"METRIC", "scale_length":0.001,
            "scene_unit_to_mm":1.0})
        ));

        for scale in [0.0001_f64, 0.01, 1.0, 0.001000001] {
            assert!(
                !scene_millimetres(&json!({"system":"METRIC", "scale_length":scale,
                "scene_unit_to_mm":scale * 1000.0})),
                "accepted changed scale {scale}"
            );
        }
        // Neither a nominal factor pasted onto centimetre units nor an
        // inconsistent captured product can establish a millimetre frame.
        assert!(!scene_millimetres(
            &json!({"system":"METRIC", "scale_length":0.01,
            "scene_unit_to_mm":1.0})
        ));
        assert!(!scene_millimetres(
            &json!({"system":"METRIC", "scale_length":0.001,
            "scene_unit_to_mm":scale * 1000.0})
        ));
        assert!(!scene_millimetres(
            &json!({"system":"IMPERIAL", "scale_length":scale,
            "scene_unit_to_mm":scale * 1000.0})
        ));
        assert!(!scene_millimetres(
            &json!({"system":"METRIC", "scene_unit_to_mm":1.0})
        ));
    }
}
