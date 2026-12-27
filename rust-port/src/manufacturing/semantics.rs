//! Every source-citing requirement retains the source's full semantics. Additional
//! requirements can constrain a feature, but cannot replace or weaken its carrier.
use super::*;

// At most four adjacent IEEE-754 values: decimal representation, not a physical
// tolerance. In particular this admits literal 0.1 for the arithmetic 0.3 - 0.2.
fn same_number(a: f64, b: f64) -> bool {
    a == b
        || (a.is_finite()
            && b.is_finite()
            && a.is_sign_negative() == b.is_sign_negative()
            && a.to_bits().abs_diff(b.to_bits()) <= 4)
}
fn lost(id: &str) -> ManufacturingFailure {
    fail(
        "lost_mapping",
        format!("Source-declared feature {id} is absent from the manufacturing requirements/map."),
        1,
        "Carry every source feature as a direct or explicitly unresolved binding, with its original requirement semantics.",
    )
}
fn changed(id: &str) -> ManufacturingFailure {
    fail(
        "requirement_mismatch",
        format!("Requirement for {id} changes or omits its source dimension/kind/text."),
        1,
        "Carry each dimension's complete stated bounds (or explicit unspecified tolerance), and each brief requirement's exact entry/text.",
    )
}
fn feature<'a>(request: &'a PlanRequest, id: &str) -> Result<&'a Feature, ManufacturingFailure> {
    request
        .features
        .iter()
        .find(|f| f.id == id)
        .ok_or_else(|| lost(id))
}
fn refers(requirement: &Requirement, document: &Artifact, pointer: &str) -> bool {
    requirement.origin.document == *document && requirement.origin.pointer == pointer
}
fn scoped(requirement: &Requirement, id: &str) -> Result<(), ManufacturingFailure> {
    if requirement.feature_ids != [id] || requirement.class != RequirementClass::HardGeometry {
        return Err(changed(id));
    }
    Ok(())
}
fn dimensional(
    requirement: &Requirement,
    dimension: &Value,
    id: &str,
    pointer: &str,
    diagnostics: &mut Vec<MappingDiagnostic>,
) -> Result<(), ManufacturingFailure> {
    scoped(requirement, id)?;
    if dimension["unit"] != "mm" {
        return Err(fail(
            "unit_mismatch",
            "Source dimension is not mm.",
            2,
            "Use an explicitly converted source brief.",
        ));
    }
    let Some(nominal) = dimension["value"].as_f64() else {
        if !matches!(requirement.criterion, Criterion::Qualitative { .. }) {
            return Err(fail(
                "unknown_dimension",
                format!("Source dimension {pointer} is unknown."),
                1,
                "Keep it qualitative until the nominal is explicitly declared.",
            ));
        }
        diagnostics.push(MappingDiagnostic {
            feature_id: id.into(),
            code: "dimension_unspecified".into(),
            message: format!("Source dimension {pointer} has no declared nominal."),
            hint: "Declare the intended nominal before evaluating dimensional acceptance.".into(),
        });
        return Ok(());
    };
    let equivalent = match (dimension.get("tolerance_mm"), &requirement.criterion) {
        (
            Some(tolerance),
            Criterion::Dimension {
                nominal_mm,
                minimum_mm,
                maximum_mm,
            },
        ) => {
            let tolerance = tolerance.as_f64().ok_or_else(|| changed(id))?;
            same_number(*nominal_mm, nominal)
                && same_number(*minimum_mm, nominal - tolerance)
                && same_number(*maximum_mm, nominal + tolerance)
        }
        (None, Criterion::NominalDimension { nominal_mm }) => {
            diagnostics.push(MappingDiagnostic {feature_id:id.into(),code:"tolerance_unspecified".into(),
                message:format!("Source dimension {pointer} declares nominal {nominal} mm but no tolerance."),
                hint:"Retain the nominal-only intent; explicitly declare tolerance before dimensional acceptance.".into()});
            same_number(*nominal_mm, nominal)
        }
        _ => false,
    };
    if !equivalent {
        return Err(changed(id));
    }
    Ok(())
}

pub(super) fn validate(
    request: &PlanRequest,
    binding: &SourceBinding,
    budget: &mut DocumentBudget,
) -> Result<Vec<MappingDiagnostic>, ManufacturingFailure> {
    if binding.layout == WorkspaceKind::Model {
        return super::model::validate(request, binding, budget);
    }
    let mut diagnostics = Vec::new();
    for document in &binding.intent_documents {
        let source = adapters::document(document, budget)?;
        let mut checked = BTreeSet::new();
        if source["schema"] == "3dp/brief/1" {
            for (index, interface) in source["interfaces"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let id = interface["id"]
                    .as_str()
                    .ok_or_else(|| changed("interface"))?;
                feature(request, id)?;
                let dimensions = interface["dims"].as_object().ok_or_else(|| changed(id))?;
                for (name, dimension) in dimensions {
                    let pointer = format!(
                        "/interfaces/{index}/dims/{}",
                        name.replace('~', "~0").replace('/', "~1")
                    );
                    let carriers: Vec<_> = request
                        .requirements
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| refers(r, document, &pointer))
                        .collect();
                    // A supplemental opening requirement cannot replace the
                    // exact full dimension (or explicit unspecified carrier).
                    if !carriers
                        .iter()
                        .any(|(_, r)| !matches!(r.criterion, Criterion::PreserveOpening { .. }))
                    {
                        return Err(changed(id));
                    }
                    for (rindex, requirement) in carriers {
                        if let Criterion::PreserveOpening {
                            minimum_clearance_mm,
                        } = requirement.criterion
                        {
                            scoped(requirement, id)?;
                            // This pointer names one dimension. A lower bound
                            // belonging to any other dimension is not evidence
                            // for this opening, even on the same interface.
                            if !matches!(
                                interface["contact"].as_str(),
                                Some("passes-through" | "slides")
                            ) || !dimension["value"]
                                .as_f64()
                                .zip(dimension["tolerance_mm"].as_f64())
                                .is_some_and(|(nominal, tolerance)| {
                                    same_number(minimum_clearance_mm, nominal - tolerance)
                                })
                            {
                                return Err(changed(id));
                            }
                        } else {
                            dimensional(requirement, dimension, id, &pointer, &mut diagnostics)?;
                        }
                        checked.insert(rindex);
                    }
                }
            }
            for (index, declared) in source["requirements"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let id = declared["id"]
                    .as_str()
                    .ok_or_else(|| changed("brief requirement"))?;
                let pointer = format!("/requirements/{index}");
                let carriers: Vec<_> = request
                    .requirements
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| refers(r, document, &pointer))
                    .collect();
                if carriers.is_empty() {
                    return Err(changed(id));
                }
                for (rindex, requirement) in carriers {
                    // The exact whole-entry origin preserves kind and verify,
                    // while the explicit criterion preserves its original text.
                    // HardGeometry is preservation policy, not an evaluator:
                    // functional/aesthetic/regulatory kind remains authoritative
                    // at this source origin, and qualitative intent is unmeasured.
                    if requirement.id != id
                        || requirement.class != RequirementClass::HardGeometry
                        || !matches!(&requirement.criterion,Criterion::Qualitative {criterion} if Some(criterion.as_str())==declared["text"].as_str())
                    {
                        return Err(changed(id));
                    }
                    checked.insert(rindex);
                }
            }
        } else if source["schema"] == "3dp/recipe/1" {
            for (index, declared) in source["protected_features"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let id = declared["name"]
                    .as_str()
                    .ok_or_else(|| changed("protected feature"))?;
                let feature = feature(request, id)?;
                let pointer = format!("/protected_features/{index}");
                let carriers: Vec<_> = request
                    .requirements
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| {
                        refers(r, document, &pointer)
                            || refers(r, document, &format!("{pointer}/intent"))
                    })
                    .collect();
                if carriers.is_empty() {
                    return Err(changed(id));
                }
                for (rindex, requirement) in carriers {
                    scoped(requirement, id)?;
                    if declared["kind"] == "opening"
                        && !matches!(requirement.criterion, Criterion::PreserveOpening { .. })
                    {
                        return Err(changed(id));
                    }
                    if declared["kind"] != "opening"
                        && !matches!(&requirement.criterion,Criterion::Qualitative {criterion}
                        if Some(criterion.as_str())==declared["intent"].as_str())
                    {
                        return Err(changed(id));
                    }
                    checked.insert(rindex);
                }
                if !declared["selection"].is_null() {
                    let mut selected: Artifact =
                        serde_json::from_value(declared["selection"].clone())
                            .map_err(|_| changed(id))?;
                    resolve(&mut selected, document.path.parent().unwrap())?;
                    match &feature.mapping {
                        FeatureMapping::UnresolvedRemesh { .. } => {}
                        FeatureMapping::Direct {
                            selector: Selector::SavedSelection { record, .. },
                            ..
                        } if *record == selected => {}
                        _ => {
                            return Err(fail(
                                "lost_mapping",
                                format!("Protected feature {id} dropped its saved selection."),
                                1,
                                "Retain the exact saved selection or explicitly mark its remesh mapping unresolved.",
                            ));
                        }
                    }
                }
            }
        } else if source["action"] == "feature" && binding.layout == WorkspaceKind::Scene {
            let id = source["name"]
                .as_str()
                .ok_or_else(|| changed("scene feature"))?;
            feature(request, id)?;
            let carriers: Vec<_> = request
                .requirements
                .iter()
                .enumerate()
                .filter(|(_, r)| refers(r, document, "/objects"))
                .collect();
            if carriers.is_empty() {
                return Err(lost(id));
            }
            for (rindex, requirement) in carriers {
                scoped(requirement, id)?;
                if !matches!(requirement.criterion, Criterion::Qualitative { .. }) {
                    return Err(changed(id));
                }
                checked.insert(rindex);
            }
        }
        for (rindex, requirement) in request.requirements.iter().enumerate() {
            if requirement.origin.document != *document || checked.contains(&rindex) {
                continue;
            }
            // Source dimensions/protected declarations cannot be cited through
            // an ancestor/prose pointer to bypass their exact-entry carrier.
            let pointer = &requirement.origin.pointer;
            if pointer.starts_with("/interfaces/")
                || pointer.starts_with("/requirements/")
                || pointer.starts_with("/protected_features/")
                || source["action"] == "feature"
                || !matches!(requirement.criterion, Criterion::Qualitative { .. })
            {
                return Err(changed(&requirement.id));
            }
        }
    }
    Ok(diagnostics)
}
