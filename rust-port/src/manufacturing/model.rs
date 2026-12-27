//! Explicit native Model source. No inferred feature names, repaired geometry,
//! new requirement vocabulary or physical acceptance enters this adapter.
use super::*;
use crate::modeller::{
    adapters::export::read::{self as export_read, BoundExport, ReadLimits},
    intent::{self, FeatureIntent, IntentDocument, IntentLimits},
    mesh::ModelError,
};

fn model_failure(error: ModelError) -> ManufacturingFailure {
    fail(&error.code, error.message, error.exit_code, &error.hint)
}
fn into_model(error: ManufacturingFailure) -> ModelError {
    let mut result = ModelError::new(error.code, error.message, error.exit_code);
    result.hint = error.hint;
    result
}
fn lost(message: impl Into<String>) -> ManufacturingFailure {
    fail(
        "model_intent_mismatch",
        message,
        1,
        "Carry the exact export's native feature IDs, complete face memberships and original requirements; revise the model explicitly to change intent.",
    )
}

fn bound(
    root: &Path,
    export: &Artifact,
    budget: &mut DocumentBudget,
) -> Result<BoundExport, ManufacturingFailure> {
    let relative = export
        .path
        .strip_prefix(root)
        .map_err(|_| lost("Model export is outside this workspace"))?;
    let limits = ReadLimits {
        max_document_bytes: budget.per_document,
        max_admitted_bytes: budget.memory_bytes,
        max_elapsed_ms: budget.remaining_ms()?,
        cancellation: None,
    };
    let relative = Artifact {
        path: relative.to_path_buf(),
        sha256: export.sha256.clone(),
    };
    export_read::read_export(root, &relative, &limits, |item, cap| {
        // The existing outer reader enforces aggregate source bytes and, in
        // source-only replay, its reserved parser arena. A child cannot enlarge it.
        let original = budget.per_document;
        budget.per_document = original.min(cap);
        let result = budget.read(item);
        budget.per_document = original;
        result.map_err(into_model)
    })
    .map_err(model_failure)
}

pub(super) fn adapt(
    root: &Path,
    export: &mut Artifact,
    budget: &mut DocumentBudget,
) -> Result<SourceBinding, ManufacturingFailure> {
    resolve(export, root)?;
    let document_root = root_of_export(export)?;
    if !document_root.starts_with(root) {
        return Err(lost(
            "Native model document is outside the declared workspace",
        ));
    }
    let document_root =
        crate::native_slice::resolver::workspace_identity(document_root).map_err(io_failure)?;
    if !document_root.starts_with(root) {
        return Err(lost(
            "Native document resolves outside the declared workspace",
        ));
    }
    let root = document_root.as_path();
    let bound = bound(root, export, budget)?;
    let mut mesh = export_read::resolve_member(root, &bound.record.mesh).map_err(model_failure)?;
    resolve(&mut mesh, root)?; // actual geometry bytes, using existing verified source resolver
    let mut intent_documents = vec![
        export_read::resolve_member(root, &bound.record.source_revision).map_err(model_failure)?,
    ];
    for source in &bound.revision.intent_sources {
        intent_documents
            .push(export_read::resolve_member(root, &source.artifact).map_err(model_failure)?);
    }
    Ok(SourceBinding {
        layout: WorkspaceKind::Model,
        model_export: Some(ModelExportBinding {
            export_record: export.clone(),
            triangles: bound.record.triangles,
        }),
        records: bound.records,
        accepted_nominal: mesh,
        source_to_nominal: IDENTITY,
        declared_geometry_checks_passed: Some(true),
        scene_objects: Vec::new(),
        scene_features: Default::default(),
        intent_documents,
    })
}

fn root_of_export(export: &Artifact) -> Result<&Path, ManufacturingFailure> {
    export
        .path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| lost("Model export has no document root"))
}

fn relative_requirement(
    root: &Path,
    requirement: &Requirement,
) -> Result<Requirement, ManufacturingFailure> {
    let mut result = requirement.clone();
    result.origin.document.path = result
        .origin
        .document
        .path
        .strip_prefix(root)
        .map_err(|_| lost("Requirement origin is outside the native document"))?
        .to_path_buf();
    if let Some(qualification) = &mut result.qualification {
        qualification.path = qualification
            .path
            .strip_prefix(root)
            .map_err(|_| {
                lost("Qualification does not use the export's preserved relative identity")
            })?
            .to_path_buf();
    }
    Ok(result)
}

pub(super) fn validate(
    request: &PlanRequest,
    binding: &SourceBinding,
    budget: &mut DocumentBudget,
) -> Result<Vec<MappingDiagnostic>, ManufacturingFailure> {
    let native = binding
        .model_export
        .as_ref()
        .ok_or_else(|| lost("Native export binding is missing"))?;
    let WorkspaceSource::Model { export_record } = &request.source else {
        return Err(lost("Workspace kind and source disagree"));
    };
    if export_record != &native.export_record {
        return Err(lost("Export source changed since adaptation"));
    }
    let root = root_of_export(export_record)?;
    let bound = bound(root, export_record, budget)?;
    if native.triangles != bound.record.triangles {
        return Err(lost("Export triangle count changed since adaptation"));
    }
    let model_object = request
        .objects
        .iter()
        .find(|object| object.role == ObjectRole::FinishedModel)
        .ok_or_else(|| lost("Native export requires its finished model object"))?;
    if model_object.geometry.artifact != binding.accepted_nominal
        || model_object.geometry.source_to_part != IDENTITY
        || model_object.geometry.units != "mm"
    {
        return Err(lost(
            "Native export is already world millimetres; do not reapply import or normalization transforms",
        ));
    }
    let mappings = bound.feature_map_value["features"]
        .as_array()
        .ok_or_else(|| lost("Native feature map missing"))?;
    // Additional explicit pin features remain governed by the existing pin path.
    // Every feature attached to the finished model must be present in its export.
    let model_features: Vec<_> = request
        .features
        .iter()
        .filter(|f| f.object_id == model_object.id)
        .collect();
    if model_features.len() != mappings.len() {
        return Err(lost("Native feature inventory was omitted or extended"));
    }
    for mapped in mappings {
        budget.remaining_ms()?;
        let id = mapped["feature_id"]
            .as_str()
            .ok_or_else(|| lost("Native feature ID missing"))?;
        let feature = model_features
            .iter()
            .find(|f| f.id == id)
            .ok_or_else(|| lost(format!("Native feature {id} is absent")))?;
        let mapping = &mapped["mapping"];
        match (&feature.mapping, mapping["mapping"].as_str()) {
            (
                FeatureMapping::Direct {
                    geometry,
                    selector: Selector::Faces { indices },
                },
                Some("direct"),
            ) => {
                if geometry != &model_object.geometry {
                    return Err(lost(format!("Feature {id} geometry/frame changed")));
                }
                let count = mapping["faces"]
                    .as_u64()
                    .ok_or_else(|| lost("Native membership count missing"))?;
                if indices.len() as u64 != count {
                    return Err(lost(format!("Feature {id} membership count changed")));
                }
                let runs = mapping["runs"]
                    .as_array()
                    .ok_or_else(|| lost("Native face runs missing"))?;
                let mut offset = 0_usize;
                for run in runs {
                    let start = run[0]
                        .as_u64()
                        .ok_or_else(|| lost("Native face run invalid"))?;
                    let end = run[1]
                        .as_u64()
                        .ok_or_else(|| lost("Native face run invalid"))?;
                    for expected in start..end {
                        if offset % 1024 == 0 {
                            budget.remaining_ms()?;
                        }
                        if indices.get(offset) != Some(&expected) {
                            return Err(lost(format!(
                                "Feature {id} membership changed; source faces cannot be replaced by a bounds selector"
                            )));
                        }
                        offset += 1;
                    }
                }
                if offset != indices.len() {
                    return Err(lost("Native membership extent differs"));
                }
            }
            (FeatureMapping::UnresolvedRemesh { .. }, Some("unresolved")) => {
                return Err(lost(
                    "Native unresolved feature has no verified prior geometric export; reselect on the current revision before manufacturing handoff",
                ));
            }
            _ => {
                return Err(lost(format!(
                    "Native feature {id} loses its exact export correspondence"
                )));
            }
        }
    }
    let requirements: Vec<_> = request
        .requirements
        .iter()
        .map(|r| relative_requirement(root, r))
        .collect::<Result<_, _>>()?;
    if requirements.len() != bound.record.requirements.len()
        || requirements
            .iter()
            .any(|r| !bound.record.requirements.contains(r))
    {
        return Err(lost(
            "A source-bound exported requirement was changed, dropped or invented",
        ));
    }
    let sources: Vec<_> = bound
        .revision
        .intent_sources
        .iter()
        .zip(&bound.intent_bytes)
        .map(|(source, bytes)| IntentDocument { source, bytes })
        .collect();
    let features: Vec<_> = bound
        .revision
        .features
        .iter()
        .map(|f| FeatureIntent {
            id: &f.id,
            protect: f.protect,
            constraints: &f.constraints,
            source_bindings: &f.source_bindings,
        })
        .collect();
    let limits = IntentLimits {
        max_admitted_bytes: request
            .resources
            .memory_bytes
            .saturating_sub(bound.peak_admitted_bytes),
        max_total_bytes: request.resources.max_input_bytes,
        max_elapsed_ms: budget.remaining_ms()?,
        ..IntentLimits::default()
    };
    // Zero requirements is valid only if this byte-verified revision and every
    // original source really impose none. The same verifier rejects lost carriers
    // and protected features lacking complete constraints.
    let audit = intent::verify_intent(
        &bound.record.source_revision,
        &bound.revision_bytes,
        &sources,
        &features,
        &requirements,
        &limits,
    )
    .map_err(model_failure)?;
    if serde_json::to_value(&audit).map_err(|e| lost(e.to_string()))? != bound.record.intent_audit {
        return Err(lost(
            "Export intent audit differs from the independently verified original sources",
        ));
    }
    budget.remaining_ms()?;
    Ok(audit.diagnostics)
}
