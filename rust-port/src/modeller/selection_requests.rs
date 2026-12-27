//! Agent requests joining verified views, bounded selection and immutable storage.
use super::mesh::{ImportLimits, ModelError, ModelResult};
use super::observation::{ModelBinding, ObservationLimits, PresentedImage};
use super::{feature, observation, requests, select, select_store, selection_view, store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn elapsed_default() -> u64 {
    60_000
}
fn input_default() -> u64 {
    256 * 1024 * 1024
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BindingSource {
    Selection {
        selection: select_store::SelectionRef,
    },
    ViewPolygon {
        request: selection_view::ViewPolygonRequest,
        #[serde(default)]
        limits: selection_view::ViewPolygonLimits,
    },
    /// A named feature's membership, resolved on the request's exact model revision (carried
    /// state included). Use it as `{"kind":"bound","name":...}` inside compound queries, for
    /// example a difference that leaves defect neighbourhoods out of a protected feature.
    Feature {
        feature: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HighlightRequest {
    pub observation: PathBuf,
    pub manifest_sha256: String,
    pub view: String,
    pub image: PresentedImage,
    #[serde(default)]
    pub observation_limits: ObservationLimits,
    #[serde(default = "input_default")]
    pub max_input_bytes: u64,
    #[serde(default)]
    pub limits: observation::HighlightLimits,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionRequest {
    pub schema: String,
    pub model: ModelBinding,
    pub query: select::Query,
    #[serde(default)]
    pub options: select::SelectOptions,
    #[serde(default)]
    pub store_limits: select_store::SelectionStoreLimits,
    #[serde(default)]
    pub bindings: BTreeMap<String, BindingSource>,
    #[serde(default)]
    pub highlight: Option<HighlightRequest>,
    #[serde(default = "elapsed_default")]
    pub max_elapsed_ms: u64,
}
fn failure(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Use the exact model binding and original saved view; inspect the located limit or conflict before repeating.".into();
    e
}
struct Deadline {
    start: Instant,
    max_ms: u64,
}
impl Deadline {
    fn new(max_ms: u64) -> ModelResult<Self> {
        if max_ms == 0 {
            return Err(failure(
                "invalid_selection_request",
                "max_elapsed_ms",
                "Elapsed limit must be positive.",
                2,
            ));
        }
        Ok(Self {
            start: Instant::now(),
            max_ms,
        })
    }
    fn remaining(&self) -> ModelResult<u64> {
        let used = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.max_ms
            .checked_sub(used)
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                failure(
                    "selection_budget_exceeded",
                    "max_elapsed_ms",
                    "Selection request exhausted its aggregate deadline before publication.",
                    2,
                )
            })
    }
}
fn remaining_bytes(max: u64, retained: u64) -> ModelResult<u64> {
    max.checked_sub(retained).filter(|n| *n > 0).ok_or_else(|| {
        failure(
            "selection_budget_exceeded",
            "max_bytes",
            "Retained selection bindings exhaust the request working memory allowance.",
            2,
        )
    })
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn select_from_request(
    document: &Path,
    revision: Option<&str>,
    request_path: &Path,
    import_limits: &ImportLimits,
) -> ModelResult<Value> {
    let mut request: SelectionRequest = requests::read_request(request_path)?;
    requests::require_schema(&request.schema, "3dp/model-selection-request/1")?;
    let deadline = Deadline::new(request.max_elapsed_ms)?;
    let implementation_sha256 = requests::implementation_sha256()?;
    if request.bindings.len() > 8 || request.bindings.keys().any(|name| !valid_name(name)) {
        return Err(failure(
            "invalid_selection_request",
            "bindings",
            "At most eight bound sources with short ASCII names are supported.",
            2,
        ));
    }
    if revision.is_some_and(|r| r != request.model.revision) {
        return Err(failure(
            "selection_conflict",
            "revision",
            "CLI revision differs from the explicitly requested model binding.",
            5,
        ));
    }
    let (asset, status) =
        store::load_document_with_status(document, Some(&request.model.revision), import_limits)?;
    deadline.remaining()?; // The existing byte/count-bounded loader is not preemptible mid-read.
    let model = ModelBinding::from_status(&status)?;
    if model != request.model {
        return Err(failure(
            "selection_conflict",
            "model",
            "Loaded document differs from the exact selection-request model.",
            5,
        ));
    }
    let mut sets = BTreeMap::new();
    let mut source_records = BTreeMap::new();
    let mut bound_selections = Vec::new();
    let mut retained = 0_u64;
    for (name, source) in &mut request.bindings {
        let available = remaining_bytes(request.options.limits.max_bytes, retained)?;
        let set = match source {
            BindingSource::Selection { selection } => {
                let mut limits = request.store_limits.clone();
                limits.max_bytes = limits.max_bytes.min(available);
                limits.max_elapsed_ms = limits.max_elapsed_ms.min(deadline.remaining()?);
                let (_, set) =
                    select_store::read_selection(document, selection, &asset, &model, &limits)?;
                source_records.insert(
                    name.clone(),
                    json!({"kind":"selection","selection":selection}),
                );
                bound_selections.push(selection.clone());
                set
            }
            BindingSource::Feature { feature: wanted } => {
                let (_, record) =
                    store::read_records(document, Some(&model.revision), import_limits)?;
                let resolved = feature::resolve_features(
                    document,
                    &record,
                    &model,
                    &asset,
                    &feature::FeatureLimits::default(),
                )?;
                let found = resolved.into_iter().find(|f| f.name == *wanted).ok_or_else(|| {
                    failure(
                        "selection_feature_missing",
                        "bindings",
                        format!("No feature named {wanted:?} on {}.", model.revision),
                        2,
                    )
                })?;
                match found.status {
                    feature::Resolution::Resolved { set, .. } => {
                        source_records.insert(
                            name.clone(),
                            json!({"kind":"feature","feature":wanted,"feature_id":found.feature_id,"faces":set.len()}),
                        );
                        set
                    }
                    feature::Resolution::Unresolved { reason } => {
                        return Err(failure(
                            "selection_feature_unresolved",
                            "bindings",
                            format!("Feature {wanted:?} is unresolved on {}: {reason}", model.revision),
                            1,
                        ));
                    }
                }
            }
            BindingSource::ViewPolygon {
                request: polygon,
                limits,
            } => {
                requests::resolve_relative(&mut polygon.observation, request_path);
                requests::resolve_relative(&mut polygon.image.path, request_path);
                let mut bounded = limits.clone();
                bounded.max_bytes = bounded.max_bytes.min(available);
                bounded.max_input_bytes = bounded.max_input_bytes.min(available);
                bounded.max_elapsed_ms = bounded.max_elapsed_ms.min(deadline.remaining()?);
                let selected =
                    selection_view::select_visible_polygon(&asset, &model, polygon, &bounded)?;
                source_records.insert(
                    name.clone(),
                    json!({"kind":"view_polygon","provenance":selected.provenance}),
                );
                selected.set
            }
        };
        retained = retained.checked_add(set.allocated_bytes()).ok_or_else(|| {
            failure(
                "selection_budget_exceeded",
                "max_bytes",
                "Bound membership allocation overflow.",
                2,
            )
        })?;
        remaining_bytes(request.options.limits.max_bytes, retained)?;
        sets.insert(name.clone(), set);
    }
    let mut options = request.options.clone();
    options.limits.max_bytes = remaining_bytes(options.limits.max_bytes, retained)?;
    options.limits.max_elapsed_ms = options.limits.max_elapsed_ms.min(deadline.remaining()?);
    let selection = select::select_bound(&asset, &request.query, &sets, &options)?;
    drop(sets);
    let pending_highlight = if let Some(highlight) = &mut request.highlight {
        requests::resolve_relative(&mut highlight.observation, request_path);
        requests::resolve_relative(&mut highlight.image.path, request_path);
        let available = remaining_bytes(
            request.options.limits.max_bytes,
            selection.set.allocated_bytes(),
        )?;
        let mut checkpoint = |_| deadline.remaining().map(|_| ());
        let view = observation::read_bound_view(
            &highlight.observation,
            &highlight.manifest_sha256,
            &model,
            &highlight.view,
            &highlight.image,
            &highlight.observation_limits,
            highlight.max_input_bytes.min(available),
            &mut checkpoint,
        )?;
        validate_highlight_faces(&asset, &view.face_table, &deadline)?;
        let view_bytes = (view.face_ids.capacity() as u64)
            .saturating_mul(4)
            .saturating_add((view.depth_mm.capacity() as u64).saturating_mul(4))
            .saturating_add(
                (view.face_table.capacity() as u64)
                    .saturating_mul(std::mem::size_of::<super::spatial::FaceRef>() as u64),
            );
        let png = observation::read_original_png(
            &view,
            &highlight.image,
            highlight
                .limits
                .max_png_bytes
                .min(remaining_bytes(available, view_bytes)?),
            &mut checkpoint,
        )?;
        let mut limits = highlight.limits.clone();
        let resident = view_bytes
            .saturating_add(png.capacity() as u64)
            .saturating_add(limits.max_output_bytes);
        limits.max_working_bytes = limits
            .max_working_bytes
            .min(remaining_bytes(available, resident)?);
        limits.max_elapsed_ms = limits.max_elapsed_ms.min(deadline.remaining()?);
        let mut encoded =
            observation::render_selection_highlight(&view, &selection.set, &model, &png, &limits)?;
        encoded.metadata["observation_manifest_sha256"] = json!(highlight.manifest_sha256);
        encoded.metadata["source_view"] = json!(highlight.view);
        encoded.metadata["source_observation"] = json!(highlight.observation);
        Some(select_store::PendingHighlight {
            png: encoded.png,
            metadata: encoded.metadata,
        })
    } else {
        None
    };
    // Prepare the compact reply before publication. Do not reopen a successfully
    // published record and turn a later read failure into a failed-create response.
    let picture = pending_highlight.as_ref().map(|h| {
        let sha = crate::evidence::digest_bytes(&h.png);
        json!({"path":document.join("blobs").join(&sha),"sha256":sha,
            "byte_length":h.png.len(),"metadata":h.metadata})
    });
    let coverage: BTreeMap<_, _> = source_records.iter().map(|(name, source)| {
        let value = if source["kind"] == "view_polygon" {
            let p = &source["provenance"];
            json!({"kind":"view_polygon","mode":p["mode"],"scope":p["face_scope"],
                "bound_faces":p["selected_faces"],"selected_faces_cpu_checked":p["cpu_checked_faces"],
                "centroid_visibility_coverage":p["centroid_visibility_coverage"],
                "unresolved_centroids_excluded":p["centroid_unresolved_faces"],
                "tied_centroids_excluded":p["centroid_tied_faces"],
                "representative_faces_unchecked":p["representative_faces_unchecked"],
                "ambiguous_representatives":p["ambiguous_representatives"]})
        } else {
            json!({"kind":"stored_selection","selection":source["selection"]})
        };
        (name.clone(),value)
    }).collect();
    let provenance = select_store::QueryProvenance {
        request: json!({"request":request,"resolved_sources":source_records,"implementation_sha256":implementation_sha256}),
        query_sha256: selection.report.query_sha256.clone(),
        bound_selections,
    };
    let mut store_limits = request.store_limits.clone();
    store_limits.max_elapsed_ms = store_limits.max_elapsed_ms.min(deadline.remaining()?);
    let reference = select_store::save_selection(
        document,
        &model,
        &selection.set,
        provenance,
        &selection.report,
        pending_highlight,
        &store_limits,
    )?;
    let boundary_warnings: Vec<Value> = serde_json::to_value(&selection.report)
        .ok()
        .and_then(|metrics| select_store::boundary_warning(None, &reference.id, &metrics, &Value::Null))
        .into_iter()
        .collect();
    Ok(
        json!({"model":model,"selection":reference,"record_path":document.join(format!("selections/{}.json",reference.id)),
        "report":selection.report,"highlight":picture,"boundary_warnings":boundary_warnings,"implementation_sha256":implementation_sha256,"elapsed_ms":deadline.start.elapsed().as_secs_f64()*1000.,
        "resource_scope":resource_scope(),"bound_source_coverage":coverage,
        "coverage_scope":"Counters concern the bound source sets before query composition. Unresolved or tied centroid rays are excluded, never admitted as confidently visible; full located provenance is in the selection record.",
        "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}}),
    )
}

fn resource_scope() -> Value {
    json!({"elapsed":"Cooperative request deadline: checked after byte/count-bounded model loading and between kernel/read/publication phases; cannot interrupt an individual filesystem call.",
        "input":"Each bound view has its own max_input_bytes limit. Highlight original-PNG reread is separately bounded by max_png_bytes. At most eight bindings; these are per-reader limits, not one aggregate I/O byte cap.",
        "memory":"Numeric-buffer admission excludes the already loaded asset (bounded by ImportLimits), capped diagnostic/string metadata and allocator overhead; retained sets reduce subsequent kernel/highlight allowances.",
        "cancellation":"CLI process interruption stops this request; library kernels also accept in-process cancellation tokens."})
}
fn validate_highlight_faces(
    asset: &super::mesh::ModelAsset,
    faces: &[super::spatial::FaceRef],
    deadline: &Deadline,
) -> ModelResult<()> {
    for (index, face) in faces.iter().enumerate() {
        if index % 4096 == 0 {
            deadline.remaining()?;
        }
        if asset
            .objects
            .get(face.object)
            .is_none_or(|o| o.mesh != face.mesh)
            || asset
                .meshes
                .get(face.mesh)
                .is_none_or(|m| face.face >= m.triangles.len())
        {
            return Err(failure(
                "selection_conflict",
                "face_table",
                format!(
                    "Saved face-table entry {index} does not name a face of the exact loaded object/mesh."
                ),
                5,
            ));
        }
    }
    deadline.remaining()?;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FeatureRequest {
    schema: String,
    expected_parent: ModelBinding,
    declaration: feature::FeatureInput,
    #[serde(default)]
    limits: feature::FeatureLimits,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FeatureReviseRequest {
    schema: String,
    expected_parent: ModelBinding,
    revise: feature::FeatureRevisionInput,
    #[serde(default)]
    limits: feature::FeatureLimits,
}
pub const FEATURE_REVISE_SCHEMA: &str = "3dp/model-feature-revise-request/1";

pub fn feature_from_request(document: &Path, path: &Path) -> ModelResult<Value> {
    feature_with_confirmation(document, path, None)
}

pub(super) fn feature_with_confirmation(document: &Path, path: &Path, confirmation: Option<&str>) -> ModelResult<Value> {
    // The schema selects the request type; each is then read with the ordinary typed reader,
    // so malformed requests keep the usual `invalid_model_request` refusal.
    let raw: Value = requests::read_request(path)?;
    if raw.get("schema").and_then(Value::as_str) == Some(FEATURE_REVISE_SCHEMA) {
        let request: FeatureReviseRequest = requests::read_request(path)?;
        requests::require_schema(&request.schema, FEATURE_REVISE_SCHEMA)?;
        let result = feature::revise_feature(
            document,
            &request.expected_parent,
            request.revise,
            confirmation,
            &request.limits,
        )?;
        let warnings = declared_boundary_warnings(document, &result.feature, &request.limits)?;
        return Ok(json!({"model":result.model,"feature":result.feature,"revised":true,
            "boundary_warnings":warnings,
            "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}}));
    }
    if confirmation.is_some() {
        return Err(ModelError::new("invalid_model_request", "A confirmation only applies to a feature revision.", 2));
    }
    let request: FeatureRequest = requests::read_request(path)?;
    requests::require_schema(&request.schema, "3dp/model-feature-request/1")?;
    let result = feature::declare_feature(
        document,
        &request.expected_parent,
        request.declaration,
        &request.limits,
    )?;
    let warnings = declared_boundary_warnings(document, &result.feature, &request.limits)?;
    Ok(json!({"model":result.model,"feature":result.feature,"boundary_warnings":warnings,
        "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}}))
}

/// Protected and fragile features whose boundary is a box, plane or distance cut are named in
/// `boundary_warnings` (and the envelope warnings): the part beyond the cut is not in them.
pub fn declared_boundary_warnings(
    document: &Path,
    feature: &feature::FeatureDeclaration,
    limits: &feature::FeatureLimits,
) -> ModelResult<Vec<Value>> {
    if !(feature.protect || feature.kind.as_deref() == Some("fragile")) {
        return Ok(Vec::new());
    }
    select_store::feature_boundary_warnings(document, &feature.name, &feature.selections, &limits.selection)
}

pub fn selection_page(
    document: &Path,
    handle: &str,
    offset: u64,
    limit: usize,
) -> ModelResult<Value> {
    let limits = select_store::SelectionStoreLimits::default();
    let (reference, record) = select_store::resolve_handle(document, handle, &limits)?;
    let page = select_store::page_selection(document, &reference, offset, limit, &limits)?;
    Ok(
        json!({"selection":reference,"page":page,"membership":record.membership,"report":record.metrics,
        "read_scope":"Every page verifies the full membership stream. Bulk consumers should read the bound membership once.",
        "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}}),
    )
}

pub fn features(
    document: &Path,
    revision: Option<&str>,
    name: Option<&str>,
    offset: usize,
    limit: usize,
) -> ModelResult<Value> {
    if limit == 0 || limit > 256 {
        return Err(failure(
            "invalid_feature_request",
            "limit",
            "Feature page limit must be between 1 and 256.",
            2,
        ));
    }
    let status = store::status_revision(document, revision)?;
    let model = ModelBinding::from_status(&status)?;
    let (_, record) =
        store::read_records(document, Some(&model.revision), &ImportLimits::default())?;
    let matches: Vec<_> = record
        .features
        .iter()
        .filter(|f| name.is_none_or(|n| f.name == n))
        .collect();
    let end = offset.saturating_add(limit).min(matches.len());
    let page = &matches[offset.min(matches.len())..end];
    Ok(
        json!({"model":model,"features":page,"total":matches.len(),"offset":offset,
        "next_offset":(end < matches.len()).then_some(end)}),
    )
}

pub fn contract() -> Value {
    let model = json!({"document_id":"REPLACE_FROM_MODEL_STATUS","revision":"r0001","revision_sha256":"0".repeat(64)});
    let query = json!({"kind":"bounds","frame":"world","lo_mm":[-10,-10,0],"hi_mm":[10,10,3],"rule":"all_corners"});
    let image = json!({"path":"original-view.png","width":1024,"height":1024,"pixel_origin":"top_left","image_to_render":[[1,0,0],[0,1,0],[0,0,1]]});
    let view = json!({"schema":selection_view::SCHEMA,"observation":"saved-observation","manifest_sha256":"0".repeat(64),"model":model,"view":"overview","image":image,"mode":"centroid_visible","polygon":[[100,100],[200,100],[200,200],[100,200]]});
    json!({"selection_schema":"3dp/model-selection-request/1",
        "feature_schema":"3dp/model-feature-request/1",
        "selection_required":["schema","model","query"],"resource_scope":resource_scope(),
        "feature_required":["schema","expected_parent","declaration"],
        "binding":"Exact document ID, revision and digest required; no silent remapping.",
        "membership":"Immutable hashed object/mesh/face tuples; bounded pages verify the entire membership stream.",
        "highlight":"Optional exact original-image view; annotated review image is not pickable.",
        "feature":"Naming/protection creates a semantic revision sharing unchanged geometry and attributes.",
        "geometry_qualification":"unchecked","manufacturing_qualification":"unchecked",
        "default_options":select::SelectOptions::default(),
        "default_store_limits":select_store::SelectionStoreLimits::default(),
        "default_view_polygon_limits":selection_view::ViewPolygonLimits::default(),
        "default_feature_limits":feature::FeatureLimits::default(),
        "examples_are_templates":"Replace all model/observation/image bindings and coordinates with values from model status/observe; zero digests are placeholders.",
        "selection_example":{"schema":"3dp/model-selection-request/1","model":model,"query":query},
        "view_selection_example":{"schema":"3dp/model-selection-request/1","model":model,
            "query":{"kind":"bound","name":"visible"},"bindings":{"visible":{"kind":"view_polygon","request":view}},
            "highlight":{"observation":"saved-observation","manifest_sha256":"0".repeat(64),"view":"overview","image":image}},
        "feature_binding_example":{"schema":"3dp/model-selection-request/1","model":model,
            "bindings":{"keep":{"kind":"feature","feature":"face"}},
            "query":{"kind":"difference","base":{"kind":"bound","name":"keep"},
                "minus":{"kind":"union","of":[{"kind":"bounds","frame":"world","lo_mm":[-1,-1,9],"hi_mm":[1,1,11],"rule":"any_corner"}]}}},
        "binding_kinds":{"selection":"a stored selection on the same revision","view_polygon":"faces visible inside a polygon of a saved view",
            "feature":"a named feature's membership resolved on the request's revision (carried state included)"},
        "feature_example":{"schema":"3dp/model-feature-request/1","expected_parent":model,
            "declaration":{"name":"base","selections":["s0001"],"protect":true,"kind":"base"}},
        "query_examples":[{"kind":"all"},{"kind":"objects","objects":[0]},
            {"kind":"materials","materials":[0],"unassigned":false},
            {"kind":"faces","faces":[{"object":0,"mesh":0,"face":0}]},
            {"kind":"bound","name":"visible"},query,
            {"kind":"half_space","frame":"world","normal":[0,0,1],"offset_mm":3,"rule":"all_corners"},
            {"kind":"slab","frame":"world","normal":[0,0,1],"offset_mm":3,"half_width_mm":0.25,"rule":"any_corner"},
            {"kind":"normal_cone","frame":"world","direction":[0,0,1],"max_angle_degrees":20},
            {"kind":"components","seeds":[{"object":0,"mesh":0,"face":0}],"connectivity":"exact_position"},
            {"kind":"part","seed":{"object":0,"mesh":0,"face":0},"connectivity":"exact_position"},
            {"kind":"part","seed":{"object":0,"mesh":0,"face":0},"choose":1},
            {"kind":"grow","seeds":[{"object":0,"mesh":0,"face":0}],"connectivity":"exact_position","max_distance_mm":2,"max_normal_turn_degrees":30,"require_single_component":true},
            {"kind":"union","of":[query,{"kind":"faces","faces":[]}]},
            {"kind":"intersection","of":[query,{"kind":"all"}]},
            {"kind":"difference","base":query,"minus":{"kind":"faces","faces":[]}}],
        "frames":["world",{"object_local":{"object":0}}],"corner_rules":["all_corners","any_corner","centroid"],
        "connectivity":{"indexed":"Shared vertex indices within one mesh/object.","exact_position":"Exact equal positions define query adjacency only; no stored weld and no crossing objects/nonmanifold edges."},
        "view_modes":{"centroid_visible":"Neutral view; CPU checks each included face centroid. Numerically unresolved and tied rays are excluded with explicit coverage and located provenance. Whole faces can extend beyond the polygon or have hidden portions.","pixel_ids":"Saved pixel-centre IDs with representative CPU checks; small faces without sampled centres can be absent."},
        "growth_metric":select::GROWTH_METHOD,"normal_side":select::NORMAL_SIDE_CONVENTION,
        "part":{"method":select::PART_METHOD,"default_profile":select::PartProfile::default_profile(),
            "statuses":{"part":"published; report.parts[0] has the neck, confidence and ranked candidates",
                "ambiguous":"exit 2 selection_part_ambiguous, nothing published; part.candidates ranked; repeat with choose","none":"exit 1 selection_part_none, nothing published; part.candidates lists parts nearby"},
            "boundary":"report.boundary classifies every boundary edge: cut (bounds, half_space, slab, within, distance) or natural; grows report within_truncated/distance_truncated and located cuts",
            "warnings":"boundary_warnings (and envelope warnings) name selections and protected/fragile features whose boundary is a geometric cut"},
        "examples":[["3dp","model","select","--document","part-model","--request","selection.json"],
        ["3dp","model","select","--document","part-model","--selection","s0001","--limit","32"],
        ["3dp","model","feature","--document","part-model","--request","feature.json"],
        ["3dp","model","feature","--document","part-model","--name","base"]]})
}

#[cfg(test)]
#[path = "selection_requests/tests.rs"]
mod tests;

#[cfg(test)]
mod contract_tests {
    use super::*;
    #[test]
    fn published_request_examples_deserialize_in_the_actual_command_types() {
        let value = contract();
        for key in ["selection_example", "view_selection_example"] {
            let _: SelectionRequest = serde_json::from_value(value[key].clone()).unwrap();
        }
        let _: FeatureRequest = serde_json::from_value(value["feature_example"].clone()).unwrap();
        for query in value["query_examples"].as_array().unwrap() {
            let _: select::Query = serde_json::from_value(query.clone()).unwrap();
        }
    }
}
