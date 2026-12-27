use super::*;
use std::collections::BTreeMap;

fn invalid(message: impl Into<String>) -> ManufacturingFailure {
    fail(
        "invalid_request",
        message,
        2,
        "Correct the explicit declaration; slice-plan does not infer missing intent.",
    )
}

fn nonempty(text: &str, what: &str) -> Result<(), ManufacturingFailure> {
    if text.trim().is_empty() {
        return Err(invalid(format!("{what} must be nonempty.")));
    }
    Ok(())
}

fn unique<'a>(
    values: impl Iterator<Item = &'a str>,
    what: &str,
) -> Result<(), ManufacturingFailure> {
    let mut found = BTreeSet::new();
    for value in values {
        nonempty(value, what)?;
        if !found.insert(value) {
            return Err(invalid(format!("Duplicate {what}: {value}")));
        }
    }
    Ok(())
}

pub(super) fn validate_transform(matrix: &Transform) -> Result<(), ManufacturingFailure> {
    let m = matrix;
    let determinant = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if !m.iter().flatten().all(|n| n.is_finite())
        || m[3] != [0.0, 0.0, 0.0, 1.0]
        || !determinant.is_finite()
        || determinant == 0.0
    {
        return Err(fail(
            "transform_mismatch",
            "Expected a finite invertible affine transform with explicit handedness.",
            2,
            "Supply the complete known source-to-part and part-to-plate matrices; do not substitute identity.",
        ));
    }
    Ok(())
}

fn geometry(root: &Path, geometry: &mut Geometry) -> Result<(), ManufacturingFailure> {
    if geometry.units != "mm" {
        return Err(fail(
            "unit_mismatch",
            format!("Geometry units are {:?}, expected mm.", geometry.units),
            2,
            "Normalize units explicitly in the authoring/export route and bind the resulting artifact and transform.",
        ));
    }
    validate_transform(&geometry.source_to_part)?;
    validate_transform(&geometry.part_to_plate)?;
    resolve(&mut geometry.artifact, root)
}

fn transformed(point: [f64; 3], m: &Transform) -> Result<[f64; 3], ManufacturingFailure> {
    let result = std::array::from_fn(|row| {
        m[row][0] * point[0] + m[row][1] * point[1] + m[row][2] * point[2] + m[row][3]
    });
    if result.iter().any(|n: &f64| !n.is_finite()) {
        return Err(fail(
            "transform_mismatch",
            "Feature coordinate overflow under the declared transform.",
            2,
            "Use an explicit finite local coordinate frame.",
        ));
    }
    Ok(result)
}

fn budget_bytes(value: &Value, seen: &mut BTreeSet<PathBuf>) -> Result<u64, ManufacturingFailure> {
    let mut total = 0_u64;
    if let Some(path) = value
        .get("path")
        .and_then(Value::as_str)
        .filter(|_| value.get("sha256").is_some())
    {
        if seen.insert(PathBuf::from(path)) {
            return Ok(crate::native_slice::resolver::metadata(path)
                .map_err(io_failure)?
                .len());
        }
    } else {
        let children: Vec<&Value> = match value {
            Value::Array(items) => items.iter().collect(),
            Value::Object(map) => map.values().collect(),
            _ => vec![],
        };
        for child in children {
            total = total
                .checked_add(budget_bytes(child, seen)?)
                .ok_or_else(|| invalid("Input byte count overflow."))?;
        }
    }
    Ok(total)
}

pub(super) fn validate_request(
    root: &Path,
    request: &mut PlanRequest,
    binding: &SourceBinding,
    budget: &mut DocumentBudget,
) -> Result<(Vec<FeatureBounds>, Vec<MappingDiagnostic>), ManufacturingFailure> {
    if request.schema != "3dp/manufacturing-request/1" {
        return Err(invalid("Expected schema 3dp/manufacturing-request/1."));
    }
    nonempty(&request.family_id, "family_id")?;
    let r = &request.resources;
    if r.memory_bytes == 0
        || r.wall_time_seconds == 0
        || r.max_candidates == 0
        || r.max_input_bytes == 0
    {
        return Err(invalid("All resource budgets must be positive."));
    }
    let slabs = &request.slabs;
    if !slabs.origin_z_mm.is_finite()
        || slabs.origin_z_mm < 0.0
        || !slabs.height_mm.is_finite()
        || slabs.height_mm <= 0.0
        || slabs.count == 0
        || !(slabs.origin_z_mm + slabs.height_mm * f64::from(slabs.count)).is_finite()
    {
        return Err(invalid(
            "Fixed slabs need finite nonnegative origin, positive height and count.",
        ));
    }
    for profile in [
        &mut request.machine,
        &mut request.material,
        &mut request.process,
    ] {
        nonempty(&profile.id, "profile id")?;
        resolve(&mut profile.profile, root)?;
    }
    if let Some(policy) = &request.layer_policy {
        for reference in [
            &policy.first_height,
            &policy.regular_height,
            &policy.minimum_height,
            &policy.maximum_height,
        ] {
            if !reference.pointer.starts_with('/')
                || reference
                    .pointer
                    .as_bytes()
                    .windows(2)
                    .any(|pair| pair[0] == b'~' && !matches!(pair[1], b'0' | b'1'))
                || reference.pointer.ends_with('~')
            {
                return Err(invalid(
                    "Layer policy references need explicit valid JSON pointers into bound profiles.",
                ));
            }
        }
    }
    geometry(root, &mut request.finished_target.geometry)?;
    geometry_input::units(&request.finished_target.geometry, &request.resources)?;
    unique(
        request
            .finished_target
            .assembly_datums
            .iter()
            .map(String::as_str),
        "assembly datum",
    )?;
    if request
        .objects
        .iter()
        .filter(|o| o.role == ObjectRole::FinishedModel)
        .count()
        != 1
    {
        return Err(fail(
            "unsupported_object_scope",
            "The initial subset requires exactly one finished model plus separate predesigned pins.",
            2,
            "Keep parts and pins distinct; general multi-model assembly planning is outside this subset.",
        ));
    }
    unique(request.objects.iter().map(|o| o.id.as_str()), "object ID")?;
    unique(
        request.objects.iter().map(|o| o.instance_id.as_str()),
        "instance ID",
    )?;
    for object in &mut request.objects {
        geometry(root, &mut object.geometry)?;
        geometry_input::units(&object.geometry, &request.resources)?;
        if object.material_id != request.material.id {
            return Err(invalid(format!(
                "Object {} references a different material.",
                object.id
            )));
        }
        match object.role {
            ObjectRole::FinishedModel => {
                if object.geometry.artifact != binding.accepted_nominal {
                    return Err(fail(
                        "source_mismatch",
                        "The finished-model candidate is not the exact adapter-selected export.",
                        5,
                        "Bind the accepted nominal export; geometry alternatives require a fresh authoring/source record.",
                    ));
                }
                if !object.pin_contacts.is_empty() {
                    return Err(invalid(
                        "A finished model cannot carry sacrificial pin contacts.",
                    ));
                }
            }
            ObjectRole::SacrificialPin => {
                if object.geometry.artifact.sha256 == binding.accepted_nominal.sha256
                    || object.pin_contacts.is_empty()
                {
                    return Err(invalid(
                        "A sacrificial pin requires distinct geometry and explicit feature contacts.",
                    ));
                }
                for contact in &object.pin_contacts {
                    if !contact.gap_mm.is_finite()
                        || contact.gap_mm < 0.0
                        || contact.removal_stage != AcceptanceStage::AfterRemoval
                    {
                        return Err(invalid(
                            "Pin contact gap must be finite/nonnegative, with acceptance after_removal.",
                        ));
                    }
                }
            }
        }
    }
    let objects: BTreeMap<_, _> = request.objects.iter().map(|o| (o.id.as_str(), o)).collect();
    unique(request.features.iter().map(|f| f.id.as_str()), "feature ID")?;
    let mut bounds = Vec::new();
    let mut unresolved = Vec::new();
    for feature in &mut request.features {
        nonempty(&feature.description, "feature description")?;
        unique(
            feature.lineage.iter().map(String::as_str),
            "feature lineage",
        )?;
        let object = objects.get(feature.object_id.as_str()).ok_or_else(|| {
            fail(
                "lost_mapping",
                format!(
                    "Feature {} names missing object {}.",
                    feature.id, feature.object_id
                ),
                1,
                "Rebind the feature to its exact manufacturing object; never guess from a label.",
            )
        })?;
        match &mut feature.mapping {
            FeatureMapping::UnresolvedRemesh {
                previous_geometry,
                reason,
            } => {
                resolve(previous_geometry, root)?;
                nonempty(reason, "remesh reason")?;
                unresolved.push(MappingDiagnostic { feature_id: feature.id.clone(), code: "unresolved_remesh".into(),
                    message: reason.clone(), hint: "Reselect this semantic feature on the current geometry and record an explicit revision-specific binding.".into() });
            }
            FeatureMapping::Direct {
                geometry: mapped,
                selector,
            } => {
                geometry(root, mapped)?;
                if mapped.artifact != object.geometry.artifact {
                    return Err(fail(
                        "lost_mapping",
                        format!(
                            "Feature {} selects a different geometry revision.",
                            feature.id
                        ),
                        1,
                        "Rebind against the current mesh or use unresolved_remesh with the prior artifact; old face indices cannot transfer implicitly.",
                    ));
                }
                if mapped.units != object.geometry.units
                    || mapped.source_to_part != object.geometry.source_to_part
                    || mapped.part_to_plate != object.geometry.part_to_plate
                {
                    return Err(fail(
                        "transform_mismatch",
                        format!("Feature {} and object transforms disagree.", feature.id),
                        1,
                        "Carry both exact known transforms through the feature binding.",
                    ));
                }
                match selector {
                    Selector::Bounds { min_mm, max_mm } => {
                        if (0..3).any(|i| {
                            !min_mm[i].is_finite()
                                || !max_mm[i].is_finite()
                                || min_mm[i] >= max_mm[i]
                        }) {
                            return Err(invalid(
                                "Feature bounds need finite min < max on every axis.",
                            ));
                        }
                        let mut corners = [[0.0; 3]; 8];
                        for (index, corner) in corners.iter_mut().enumerate() {
                            let point = std::array::from_fn(|axis| {
                                if index & (1 << axis) == 0 {
                                    min_mm[axis]
                                } else {
                                    max_mm[axis]
                                }
                            });
                            *corner = transformed(
                                transformed(point, &mapped.source_to_part)?,
                                &mapped.part_to_plate,
                            )?;
                        }
                        bounds.push(FeatureBounds {
                            feature_id: feature.id.clone(),
                            plate_corners_mm: corners,
                        });
                    }
                    Selector::Faces { indices } => {
                        let count = if binding.layout == WorkspaceKind::Model {
                            let model = binding
                                .model_export
                                .as_ref()
                                .ok_or_else(|| invalid("Model export binding missing"))?;
                            if mapped.artifact != binding.accepted_nominal {
                                return Err(invalid("Model feature selects a different export"));
                            }
                            model.triangles
                        } else {
                            geometry_input::stl_triangles(mapped)?
                        };
                        if indices.iter().any(|index| *index >= count) {
                            return Err(fail(
                                "lost_mapping",
                                format!(
                                    "Face selector refers outside the {count} bound mesh triangles."
                                ),
                                1,
                                "Reselect the feature on the exact mesh revision.",
                            ));
                        }
                        if indices.is_empty()
                            || indices.iter().collect::<BTreeSet<_>>().len() != indices.len()
                        {
                            return Err(invalid(
                                "Face selectors need nonempty unique indices; their geometric coverage remains declared.",
                            ));
                        }
                    }
                    Selector::SavedSelection {
                        record,
                        triangles: bound_triangles,
                    } => {
                        resolve(record, root)?;
                        let selection = adapters::document(record, budget)?;
                        if selection["schema"] != "3dp/selection/1"
                            || !selection["geometry_sha256"].is_string()
                        {
                            return Err(invalid(
                                "Saved selection must be an existing 3dp/selection/1 record.",
                            ));
                        }
                        if selection["geometry_sha256"] != mapped.artifact.sha256 {
                            unresolved.push(MappingDiagnostic { feature_id: feature.id.clone(), code: "unresolved_remesh".into(),
                                message: "Saved selection belongs to a different geometry revision; an affine alone does not transfer triangle identity.".into(),
                                hint: "Reselect on the exact candidate mesh or provide an independently verified topology transfer.".into() });
                        }
                        let mut triangles: Artifact = serde_json::from_value(
                            selection["triangles"].clone(),
                        )
                        .map_err(|_| {
                            invalid(
                                "Saved selection requires its hash-bound triangles.npz artifact.",
                            )
                        })?;
                        resolve(&mut triangles, record.path.parent().unwrap())?;
                        if let Some(prior) = bound_triangles.as_mut() {
                            resolve(prior, root)?;
                            if *prior != triangles {
                                return Err(fail(
                                    "lost_mapping",
                                    "Saved selection NPZ binding changed.",
                                    1,
                                    "Restore the original saved selection artifact.",
                                ));
                            }
                        }
                        *bound_triangles = Some(triangles);
                        if selection["selected_faces"].as_u64().is_none_or(|n| n == 0)
                            || selection["canonical_triangles_sha256"]
                                .as_str()
                                .is_none_or(|hash| hash.len() != 64)
                        {
                            return Err(invalid(
                                "Saved selection lacks canonical triangle identity and nonempty coverage.",
                            ));
                        }
                        // FS01 freezes the original NPZ identity. Decoding/revalidating
                        // Blender's triangle ordering belongs to the geometry importer.
                        unresolved.push(MappingDiagnostic { feature_id: feature.id.clone(), code: "selection_geometry_unchecked".into(),
                            message: "Saved selection bytes are bound; NPZ triangle ordering/coverage has not been independently checked.".into(),
                            hint: "Validate the saved selection against the importer before attributing deposited geometry.".into() });
                    }
                    Selector::SceneObjects { names } => {
                        unique(names.iter().map(String::as_str), "scene object")?;
                        if binding.layout != WorkspaceKind::Scene
                            || names.is_empty()
                            || names
                                .iter()
                                .any(|name| !binding.scene_objects.contains(name))
                        {
                            return Err(fail(
                                "lost_mapping",
                                format!(
                                    "Feature {} is not present in the exact scene export membership.",
                                    feature.id
                                ),
                                1,
                                "Export all required objects and rebind the feature; material or feature names are not geometry proof.",
                            ));
                        }
                        let members = binding.scene_features.get(&feature.id);
                        if !members.is_some_and(|items| {
                            items.len() == names.len()
                                && names.iter().all(|name| items.contains(name))
                        }) {
                            return Err(fail(
                                "lost_mapping",
                                format!(
                                    "Feature {} differs from immutable scene feature membership.",
                                    feature.id
                                ),
                                1,
                                "Use the exact named scene feature or supply an explicit current-mesh bounds/face selector.",
                            ));
                        }
                        unresolved.push(MappingDiagnostic { feature_id: feature.id.clone(), code: "unresolved_scene_lineage".into(),
                            message: "The merged STL export records object names but has no object-to-triangle map.".into(),
                            hint: "Select a region on the exact exported mesh; object names alone cannot establish geometric coverage.".into() });
                    }
                }
            }
        }
    }
    let features: BTreeMap<_, _> = request
        .features
        .iter()
        .map(|f| (f.id.as_str(), f))
        .collect();
    let require_features = |ids: &[String]| -> Result<(), ManufacturingFailure> {
        if ids.is_empty() {
            return Err(invalid(
                "A requirement or design freedom must name at least one feature.",
            ));
        }
        unique(ids.iter().map(String::as_str), "feature reference")?;
        for id in ids {
            if !features.contains_key(id.as_str()) {
                return Err(fail(
                    "lost_mapping",
                    format!("Required feature {id} has no binding."),
                    1,
                    "Restore the feature mapping, or retain its semantic ID with an explicit unresolved_remesh binding.",
                ));
            }
        }
        Ok(())
    };
    if request.requirements.is_empty() && binding.layout != WorkspaceKind::Model {
        return Err(invalid("At least one explicit requirement is required."));
    }
    // Model-only empty intent is checked against its immutable revision below;
    // an omitted exported requirement still refuses in model::validate.

    unique(
        request.requirements.iter().map(|r| r.id.as_str()),
        "requirement ID",
    )?;
    for requirement in &mut request.requirements {
        require_features(&requirement.feature_ids)?;
        nonempty(&requirement.purpose, "requirement purpose")?;
        nonempty(&requirement.evidence_method, "evidence method")?;
        nonempty(&requirement.origin.conversation, "source conversation")?;
        resolve(&mut requirement.origin.document, root)?;
        if !binding
            .intent_documents
            .contains(&requirement.origin.document)
        {
            return Err(fail(
                "intent_mismatch",
                "Requirement origin is not a bound brief, job recipe or scene.",
                2,
                "Reference a source document retained by this workspace adapter.",
            ));
        }
        let origin = adapters::document(&requirement.origin.document, budget)?;
        if !requirement.origin.pointer.starts_with('/')
            || origin
                .pointer(&requirement.origin.pointer)
                .is_none_or(Value::is_null)
        {
            return Err(fail(
                "lost_requirement",
                format!(
                    "Requirement {} origin pointer is absent or null.",
                    requirement.id
                ),
                1,
                "Bind the requirement to an existing source-intent field; an absent value is unknown.",
            ));
        }
        let source_value = origin.pointer(&requirement.origin.pointer).unwrap();
        if !matches!(requirement.criterion, Criterion::Qualitative { .. })
            && source_value.is_object()
            && (source_value.get("value").is_some_and(Value::is_null)
                || source_value["confidence"] == "unknown")
        {
            return Err(fail(
                "unknown_dimension",
                "An unknown source dimension cannot become a numeric requirement.",
                1,
                "Retain an explicit qualitative condition until its intended dimension is declared.",
            ));
        }
        if requirement.class == RequirementClass::QualifiedProcess
            && requirement.qualification.is_none()
        {
            return Err(invalid(
                "A qualified process constraint requires an explicit qualification artifact.",
            ));
        }
        if let Some(item) = &mut requirement.qualification {
            resolve(item, root)?;
        }
        match &requirement.criterion {
            Criterion::NominalDimension { nominal_mm } => {
                if !nominal_mm.is_finite() || *nominal_mm < 0.0 {
                    return Err(invalid("Nominal dimension must be finite and nonnegative."));
                }
            }
            Criterion::Dimension {
                nominal_mm,
                minimum_mm,
                maximum_mm,
            } => {
                if ![nominal_mm, minimum_mm, maximum_mm]
                    .into_iter()
                    .all(|n| n.is_finite())
                    || *minimum_mm < 0.0
                    || minimum_mm > nominal_mm
                    || nominal_mm > maximum_mm
                {
                    return Err(invalid(
                        "Dimension bounds must be finite, nonnegative and enclose the nominal.",
                    ));
                }
            }
            Criterion::PreserveOpening {
                minimum_clearance_mm,
            } => {
                if !minimum_clearance_mm.is_finite() || *minimum_clearance_mm <= 0.0 {
                    return Err(invalid(
                        "A protected opening needs finite positive minimum clearance in mm.",
                    ));
                }
            }
            Criterion::Qualitative { criterion } => nonempty(criterion, "qualitative criterion")?,
        }
    }
    for freedom in &request.design_freedom {
        require_features(&freedom.feature_ids)?;
        nonempty(&freedom.parameter, "design parameter")?;
        nonempty(&freedom.unit, "design parameter unit")?;
        if !freedom.minimum.is_finite()
            || !freedom.maximum.is_finite()
            || freedom.minimum > freedom.maximum
        {
            return Err(invalid("Design freedom needs ordered finite bounds."));
        }
    }
    for object in &request.objects {
        for contact in &object.pin_contacts {
            require_features(std::slice::from_ref(&contact.model_feature))?;
            require_features(std::slice::from_ref(&contact.pin_feature))?;
            let model = features[contact.model_feature.as_str()];
            let pin = features[contact.pin_feature.as_str()];
            if objects[model.object_id.as_str()].role != ObjectRole::FinishedModel
                || pin.object_id != object.id
            {
                return Err(fail(
                    "role_mismatch",
                    "A pin contact must bind its own sacrificial feature to a finished-model feature.",
                    1,
                    "Restore separate pin/model identity; a support cannot satisfy a finished-model requirement.",
                ));
            }
        }
    }
    unresolved.extend(semantics::validate(request, binding, budget)?);
    let bytes = budget_bytes(
        &json!({"request":request,"source_binding":binding}),
        &mut BTreeSet::new(),
    )?;
    if bytes > request.resources.max_input_bytes {
        return Err(fail(
            "resource_budget",
            format!(
                "Bound inputs need {bytes} bytes; budget is {}.",
                request.resources.max_input_bytes
            ),
            1,
            "Supply an explicit sufficient input budget or a smaller accepted source revision.",
        ));
    }
    Ok((bounds, unresolved))
}
