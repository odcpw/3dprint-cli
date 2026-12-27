//! Exact-revision, read-only boundary for bounded native model measurements.
use super::{
    document::MAX_MANIFEST_BYTES,
    intent::IntentLimits,
    measure::{self, Work, basic, stability, thickness},
    measure_profiles::{self, ParameterSource},
    mesh::{ImportLimits, ModelAsset, ModelError, ModelResult},
    observation::ModelBinding,
    requests,
    select::FaceSet,
    select_store::{self, SelectionRef, SelectionStoreLimits},
    spatial::{FaceRef, SpatialIndex, SpatialLimits},
    store, transaction_budget,
};
use crate::evidence::Artifact;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{mem::size_of, path::Path, time::Instant};

const REQUEST_SCHEMA: &str = "3dp/model-measure-request/1";
const MAX_QUERIES: usize = 32;
const MAX_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;
const SELECTION_META_EXPANSION: u64 = 128;
const SELECTION_READER_BYTES: u64 = 64 * 1024;

fn source_limits(work: &Work<'_>) -> ModelResult<IntentLimits> {
    Ok(IntentLimits {
        max_elapsed_ms: work.remaining_ms()?,
        cancellation: work.limits().cancellation.clone(),
        ..IntentLimits::default()
    })
}

pub fn contract() -> Value {
    json!({
        "request_schema": REQUEST_SCHEMA,
        "command": "model measure --document DOC --request FILE [--revision R]",
        "query_kinds": ["distance", "section", "thickness", "stability"],
        "query_ids": "1..32 unique ASCII letters/digits/_/-, at most 64 bytes each",
        "limits": measure::MeasureLimits::default(),
        "profile_sources": "Every supplied thickness/clearance threshold and density/contact/margin assumption has exactly one declared-design or hash-verified artifact origin; values are never substituted.",
        "revision": "Exact request model may name an older immutable revision; an explicit CLI revision must match it. The accepted head is not changed.",
        "reply": "model, exact request Artifact, implementation_sha256, measurements[{kind,id,result}], verified parameter_sources, resource, manufacturing_checks",
        "coverage": "Local sections are clipped triangle-soup segments. Thickness and clearance are bounded samples with explicit missed/uncertain statuses, not certified global minima or physical fit; open-shell stability remains uncertified.",
        "resource_scope": "One aggregate Work admits request, decoded asset, optional shared spatial index, selection membership and output. Existing bounded readers/checkers retain their own caps and checkpoint behavior; reported peak is conservative admitted bytes, not measured RSS."
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasureRequest {
    pub schema: String,
    pub model: ModelBinding,
    pub queries: Vec<MeasureQuery>,
    #[serde(default)]
    pub limits: measure::MeasureLimits,
    #[serde(default)]
    pub spatial_limits: SpatialLimits,
    #[serde(default)]
    pub selection_limits: SelectionStoreLimits,
    #[serde(default)]
    pub parameter_sources: Vec<ParameterSource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MeasureQuery {
    Distance {
        id: String,
        options: basic::DistanceOptions,
    },
    Section {
        id: String,
        options: basic::LocalSectionOptions,
    },
    Thickness {
        id: String,
        selection: SelectionRef,
        options: thickness::ThicknessOptions,
    },
    Stability {
        id: String,
        options: stability::StabilityOptions,
    },
}

impl MeasureQuery {
    pub fn id(&self) -> &str {
        match self {
            Self::Distance { id, .. }
            | Self::Section { id, .. }
            | Self::Thickness { id, .. }
            | Self::Stability { id, .. } => id,
        }
    }

    pub fn numeric_parameter(&self, field: &str) -> Option<f64> {
        match self {
            Self::Thickness { options, .. } => match field {
                "min_thickness_mm" => options.min_thickness_mm,
                "min_clearance_mm" => options.min_clearance_mm,
                _ => None,
            },
            Self::Stability { options, .. } => match field {
                "density_g_per_cm3" => Some(options.density_g_per_cm3),
                "contact_tolerance_mm" => Some(options.contact_tolerance_mm),
                "required_margin_mm" => options.required_margin_mm,
                _ => None,
            },
            Self::Distance { .. } | Self::Section { .. } => None,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Measurement<'a> {
    Distance {
        id: &'a str,
        result: basic::DistanceReport,
    },
    Section {
        id: &'a str,
        result: basic::LocalSectionReport,
    },
    Thickness {
        id: &'a str,
        result: thickness::ThicknessReport,
    },
    Stability {
        id: &'a str,
        result: stability::StabilityReport,
    },
}

#[derive(Serialize)]
struct Resources {
    peak_admitted_bytes: u64,
    resident_at_publication_bytes: u64,
    work_steps: u64,
    asset_admitted_bytes: u64,
    spatial_index_bytes: u64,
    output_admitted_bytes: u64,
    elapsed_ms: f64,
    accounting_scope: &'static str,
}

#[derive(Serialize)]
struct Response<'a> {
    model: &'a ModelBinding,
    request: &'a Artifact,
    implementation_sha256: &'a str,
    measurements: &'a [Measurement<'a>],
    parameter_sources: &'a Value,
    resource: Resources,
    manufacturing_checks: &'static str,
}

fn changed(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("model_artifact_changed", message, 5);
    error.field = Some(field.into());
    error.hint =
        "Use the exact document, revision, selection and source hashes supplied in the request."
            .into();
    error
}

fn remap(mut error: ModelError) -> ModelError {
    if error.code == "edit_budget_exceeded" {
        error.code = "measure_budget_exceeded".into();
    } else if error.code == "edit_invalid" {
        error.code = "measure_invalid_input".into();
    }
    error
}

fn add(a: u64, b: u64) -> ModelResult<u64> {
    a.checked_add(b)
        .ok_or_else(|| measure::budget("limits.max_bytes", "Measurement admission overflow"))
}

fn mul(a: u64, b: u64) -> ModelResult<u64> {
    a.checked_mul(b)
        .ok_or_else(|| measure::budget("limits.max_bytes", "Measurement admission overflow"))
}

fn validate(request: &MeasureRequest, revision: Option<&str>) -> ModelResult<()> {
    requests::require_schema(&request.schema, REQUEST_SCHEMA)?;
    if request.queries.is_empty() || request.queries.len() > MAX_QUERIES {
        return Err(measure::invalid("queries", "Require 1..=32 measurements"));
    }
    for (index, query) in request.queries.iter().enumerate() {
        let id = query.id();
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            || request.queries[..index]
                .iter()
                .any(|prior| prior.id() == id)
        {
            return Err(measure::invalid(
                "queries.id",
                "Query IDs must be unique, short ASCII names",
            ));
        }
    }
    if revision.is_some_and(|value| value != request.model.revision) {
        return Err(changed(
            "revision",
            "CLI revision differs from the exact request model revision",
        ));
    }
    Ok(())
}

/// Admit the index's byte allowance before construction. The observed builder
/// returns actual node/candidate work even on refusal, so only performed work
/// is charged after it runs. This builder currently spends only node work;
/// ray/pair query budgets remain independently responsible for both counters.
fn build_index(
    asset: &ModelAsset,
    limits: &SpatialLimits,
    work: &mut Work<'_>,
) -> ModelResult<SpatialIndex> {
    let reserved = limits.max_bytes.min(work.bytes_left());
    if reserved == 0 {
        return Err(measure::budget(
            "limits.max_bytes",
            "No room for spatial index",
        ));
    }
    work.admit(reserved)?;
    let remaining = work.limits().max_work_steps.saturating_sub(work.steps());
    if remaining == 0 {
        work.release(reserved);
        return Err(measure::budget(
            "limits.max_work_steps",
            "No shared work remains for spatial index construction",
        ));
    }
    let mut child = limits.clone();
    child.max_bytes = reserved;
    child.max_node_visits = limits.max_node_visits.min(remaining);
    child.max_candidate_tests = 0;
    child.max_elapsed_ms = match work.remaining_ms() {
        Ok(remaining) => child.max_elapsed_ms.min(remaining),
        Err(error) => {
            work.release(reserved);
            return Err(error);
        }
    };
    child.cancellation = work
        .limits()
        .cancellation
        .clone()
        .or_else(|| limits.cancellation.clone());
    let (built, observed) = SpatialIndex::build_observed(asset, &child);
    let performed = observed
        .node_visits
        .checked_add(observed.candidate_tests)
        .ok_or_else(|| measure::budget("limits.max_work_steps", "Observed spatial work overflow"));
    if let Err(error) = performed.and_then(|steps| work.step(steps)) {
        drop(built);
        work.release(reserved);
        return Err(error);
    }
    let index = match built {
        Ok(index) => index,
        Err(error) => {
            work.release(reserved);
            return Err(error);
        }
    };
    let actual = index.allocated_bytes();
    if actual > reserved {
        drop(index);
        work.release(reserved);
        return Err(measure::budget(
            "limits.max_bytes",
            "Spatial index exceeded its pre-admitted bytes",
        ));
    }
    work.release(reserved - actual);
    Ok(index)
}

/// The verified selection reader has independent per-reader caps, but does not
/// yet expose a Work callback. Admit its maximum parsed metadata, the exact
/// bound revision metadata and a doubled FaceRef allocation before invoking it.
fn read_selection_accounted(
    document: &Path,
    reference: &SelectionRef,
    asset: &ModelAsset,
    model: &ModelBinding,
    limits: &SelectionStoreLimits,
    revision_metadata_bytes: u64,
    work: &mut Work<'_>,
) -> ModelResult<(FaceSet, u64)> {
    if &reference.model != model {
        return Err(changed(
            "selection",
            "Selection belongs to another revision",
        ));
    }
    if !select_store::valid_handle(&reference.id) {
        return Err(measure::invalid(
            "selection.id",
            "Malformed selection handle",
        ));
    }
    let meta_cap = limits.max_manifest_bytes.min(MAX_MANIFEST_BYTES);
    let meta_reserve = mul(meta_cap, SELECTION_META_EXPANSION)?;
    work.admit(meta_reserve)?;
    if let Err(error) = work.step(meta_cap) {
        work.release(meta_reserve);
        return Err(error);
    }
    let mut child = limits.clone();
    child.max_elapsed_ms = match work.remaining_ms() {
        Ok(remaining) => child.max_elapsed_ms.min(remaining),
        Err(error) => {
            work.release(meta_reserve);
            return Err(error);
        }
    };
    child.cancellation = work
        .limits()
        .cancellation
        .clone()
        .or_else(|| limits.cancellation.clone());
    let resolved = select_store::resolve_handle(document, &reference.id, &child);
    let (resolved_ref, record) = match resolved {
        Ok(pair) => pair,
        Err(error) => {
            work.release(meta_reserve);
            return Err(error);
        }
    };
    if resolved_ref != *reference {
        drop(record);
        work.release(meta_reserve);
        return Err(changed(
            "selection",
            "Stored selection differs from requested handle",
        ));
    }
    let count = record.membership.count;
    drop(record);
    work.release(meta_reserve);

    let faces = mul(count, size_of::<FaceRef>() as u64)?;
    let face_reserve = mul(faces, 2)?;
    let reader_reserve = add(
        add(meta_reserve, revision_metadata_bytes)?,
        add(face_reserve, SELECTION_READER_BYTES)?,
    )?;
    work.admit(reader_reserve)?;
    let read_steps = count
        .checked_mul(3)
        .ok_or_else(|| measure::budget("limits.max_work_steps", "Selection work overflows"));
    if let Err(error) = read_steps.and_then(|steps| work.step(steps)) {
        work.release(reader_reserve);
        return Err(error);
    }
    child.max_elapsed_ms = match work.remaining_ms() {
        Ok(remaining) => child.max_elapsed_ms.min(remaining),
        Err(error) => {
            work.release(reader_reserve);
            return Err(error);
        }
    };
    let loaded = select_store::read_selection(document, reference, asset, model, &child);
    let (record, set) = match loaded {
        Ok(value) => value,
        Err(error) => {
            work.release(reader_reserve);
            return Err(error);
        }
    };
    if let Err(error) = work.check() {
        drop(record);
        drop(set);
        work.release(reader_reserve);
        return Err(error);
    }
    let actual = set.allocated_bytes();
    drop(record);
    if actual > face_reserve || actual > reader_reserve {
        drop(set);
        work.release(reader_reserve);
        return Err(measure::budget(
            "limits.max_bytes",
            "Selection allocation exceeded pre-admitted membership bytes",
        ));
    }
    work.release(reader_reserve - actual);
    Ok((set, actual))
}

/// Exact immutable revision may be older than HEAD. The request and all source
/// profiles are bound to their own bytes; this function changes no document file.
pub fn measure_from_request(
    document: &Path,
    revision: Option<&str>,
    request_path: &Path,
    import_limits: &ImportLimits,
) -> ModelResult<Value> {
    let started = Instant::now();
    let (request, artifact): (MeasureRequest, Artifact) =
        requests::read_request_bound(request_path)?;
    validate(&request, revision)?;
    let mut work = Work::new(&request.limits)?;
    let request_reserve =
        transaction_budget::json_reserve(&request, MAX_OUTPUT_BYTES).map_err(remap)?;
    // The parsed request and its bound Artifact remain live together. The
    // source path/hash and implementation digest are small but owned strings.
    let identity_reserve = add(
        add(4096, artifact.path.as_os_str().len() as u64)?,
        artifact.sha256.len() as u64 + 64,
    )?;
    work.admit(add(request_reserve.peak_bytes, identity_reserve)?)?;
    work.step(request.queries.len() as u64)?;

    let parameter_sources = measure_profiles::verify_sources(
        &request.queries,
        &request.parameter_sources,
        request_path,
        &mut work,
    )?;
    work.check()?;
    let preflight = transaction_budget::preflight_revision_with_intent_limits(
        document,
        &request.model,
        import_limits,
        work.bytes_left(),
        &source_limits(&work)?,
    )
    .map_err(remap)?;
    work.check()?;
    work.admit(preflight.minimum_load_peak_bytes)?;
    let loaded = store::load_document_with_status_with_intent_limits(
        document,
        Some(&request.model.revision),
        import_limits,
        &source_limits(&work)?,
    );
    let (asset, status) = match loaded {
        Ok(value) => value,
        Err(error) => {
            work.release(preflight.minimum_load_peak_bytes);
            return Err(error);
        }
    };
    work.check()?;
    let loaded_model = ModelBinding::from_status(&status)?;
    if loaded_model != request.model {
        return Err(changed(
            "model",
            "Loaded revision differs from exact request binding",
        ));
    }
    drop(status);
    work.release(preflight.metadata_peak_bytes);

    let mut measurements = work.vec::<Measurement<'_>>(request.queries.len())?;
    let mut index: Option<SpatialIndex> = None;
    for (query_index, query) in request.queries.iter().enumerate() {
        let result = (|| -> ModelResult<Measurement<'_>> {
            work.check()?;
            Ok(match query {
                MeasureQuery::Distance { id, options } => Measurement::Distance {
                    id,
                    result: basic::distance(&asset, options, &mut work)?,
                },
                MeasureQuery::Section { id, options } => {
                    if index.is_none() {
                        index = Some(build_index(&asset, &request.spatial_limits, &mut work)?);
                    }
                    Measurement::Section {
                        id,
                        result: basic::local_section(
                            &asset,
                            index.as_ref().expect("just built"),
                            options,
                            &mut work,
                        )?,
                    }
                }
                MeasureQuery::Thickness {
                    id,
                    selection,
                    options,
                } => {
                    if selection.model != request.model {
                        return Err(changed(
                            "selection",
                            "Selection belongs to another revision",
                        ));
                    }
                    if index.is_none() {
                        index = Some(build_index(&asset, &request.spatial_limits, &mut work)?);
                    }
                    let (set, set_bytes) = read_selection_accounted(
                        document,
                        selection,
                        &asset,
                        &request.model,
                        &request.selection_limits,
                        preflight.metadata_peak_bytes,
                        &mut work,
                    )?;
                    let screening = thickness::screen_thickness(
                        &asset,
                        index.as_ref().expect("just built"),
                        &set,
                        options,
                        &mut work,
                    );
                    drop(set);
                    work.release(set_bytes);
                    Measurement::Thickness {
                        id,
                        result: screening?,
                    }
                }
                MeasureQuery::Stability { id, options } => Measurement::Stability {
                    id,
                    result: stability::nominal_stability(&asset, options, &mut work)?,
                },
            })
        })()
        .map_err(|mut error| {
            error.message = format!(
                "Measurement query index {query_index} id {}: {}",
                query.id(),
                error.message
            );
            error
        })?;
        measurements.push(result);
    }
    work.check()?;
    let implementation_sha256 = requests::implementation_sha256()?;
    work.check()?;
    let mut response = Response {
        model: &request.model,
        request: &artifact,
        implementation_sha256: &implementation_sha256,
        measurements: &measurements,
        parameter_sources: &parameter_sources,
        resource: Resources {
            // Maximal decimal widths keep the pre-publication sizing safe when
            // these values are replaced by actual counters after admission.
            peak_admitted_bytes: u64::MAX,
            resident_at_publication_bytes: u64::MAX,
            work_steps: u64::MAX,
            asset_admitted_bytes: preflight.asset_resident_bytes,
            spatial_index_bytes: index.as_ref().map_or(0, SpatialIndex::allocated_bytes),
            output_admitted_bytes: u64::MAX,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            accounting_scope: "conservative admitted resident bytes and bounded work caps; borrowed source and reader internals have separate declared limits",
        },
        manufacturing_checks: "unchecked",
    };
    let output_reserve =
        transaction_budget::json_reserve(&response, MAX_OUTPUT_BYTES).map_err(remap)?;
    work.admit(output_reserve.peak_bytes)?;
    response.resource.peak_admitted_bytes = work.peak_bytes();
    response.resource.resident_at_publication_bytes = work.resident_bytes();
    response.resource.work_steps = work.steps();
    response.resource.output_admitted_bytes = output_reserve.peak_bytes;
    work.check()?;
    let value = serde_json::to_value(&response).map_err(|error| {
        measure::invalid("measurements", format!("Cannot encode output: {error}"))
    })?;
    work.check()?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::super::mesh::{IDENTITY, Mesh, ModelObject};
    use super::super::selection_requests;
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-measure-tests"));
            fs::create_dir_all(&base).unwrap();
            let path = base.join(format!("requests-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn write(&self, name: &str, value: &Value) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
            path
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn model() -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "tri".into(),
                positions: vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "one".into(),
                name: "one".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn fixture(scratch: &Scratch) -> (PathBuf, ModelBinding) {
        let document = scratch.0.join("document");
        let source = scratch.0.join("input.stl");
        let bytes = b"solid tri\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 2 0 0\nvertex 0 2 0\nendloop\nendfacet\nendsolid tri\n";
        fs::write(&source, bytes).unwrap();
        let status = store::create_document(&document, &source, bytes, "stl", &model()).unwrap();
        (document, ModelBinding::from_status(&status).unwrap())
    }

    fn scalar(binding: &ModelBinding) -> Value {
        json!({
            "schema": REQUEST_SCHEMA, "model": binding,
            "queries": [{"kind":"distance","id":"known-3-4-5","options":{
                "source":{"kind":"world","point_mm":[0.0,0.0,0.0]},
                "target":{"kind":"point","point":{"kind":"world","point_mm":[3.0,4.0,0.0]}}
            }}],
            "spatial_limits":{"max_bytes":1}
        })
    }

    #[test]
    fn scalar_request_is_bound_and_works_without_bvh_or_document_mutation() {
        let scratch = Scratch::new();
        let (document, binding) = fixture(&scratch);
        let request = scratch.write("distance.json", &scalar(&binding));
        let raw = fs::read(&request).unwrap();
        let manifest_before = fs::read(document.join("model.json")).unwrap();
        let result =
            measure_from_request(&document, None, &request, &ImportLimits::default()).unwrap();
        assert_eq!(result["model"], serde_json::to_value(&binding).unwrap());
        assert_eq!(
            result["request"]["sha256"],
            crate::evidence::digest_bytes(&raw)
        );
        assert_eq!(result["measurements"][0]["kind"], "distance");
        assert_eq!(result["measurements"][0]["result"]["distance_mm"], 5.0);
        assert_eq!(result["measurements"][0]["result"]["frame"], "world_mm");
        assert_eq!(result["resource"]["spatial_index_bytes"], 0);
        assert_eq!(result["manufacturing_checks"], "unchecked");
        assert_eq!(
            fs::read(document.join("model.json")).unwrap(),
            manifest_before
        );
    }

    #[test]
    fn tiny_indexed_section_charges_observed_build_work_under_default_spatial_caps() {
        let scratch = Scratch::new();
        let (document, binding) = fixture(&scratch);
        let request = scratch.write(
            "indexed-section.json",
            &json!({
                "schema": REQUEST_SCHEMA, "model": binding,
                "limits": {"max_work_steps": 1000},
                "queries": [{"kind": "section", "id": "one-cut", "options": {
                    "plane": [1.0, 0.0, 0.0, -1.0],
                    "center": {"kind": "world", "point_mm": [1.0, 0.5, 0.0]},
                    "radius_mm": 1.0
                }}]
            }),
        );
        let result =
            measure_from_request(&document, None, &request, &ImportLimits::default()).unwrap();
        assert_eq!(result["measurements"][0]["kind"], "section");
        assert_eq!(
            result["measurements"][0]["result"]["segments"][0]["length_mm"],
            1.0
        );
        assert_eq!(
            result["measurements"][0]["result"]["segments"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(result["resource"]["spatial_index_bytes"].as_u64().unwrap() > 0);
        assert!(result["resource"]["work_steps"].as_u64().unwrap() < 1000);
    }

    #[test]
    fn index_build_can_use_all_remaining_node_work_without_candidate_share() {
        let mut asset = model();
        let mesh = &mut asset.meshes[0];
        mesh.positions.clear();
        mesh.triangles.clear();
        mesh.face_materials.clear();
        for i in 0..16_u32 {
            let x = f64::from(i) * 3.0;
            mesh.positions
                .extend([[x, 0.0, 0.0], [x + 1.0, 0.0, 0.0], [x, 1.0, 0.0]]);
            mesh.triangles.push([3 * i, 3 * i + 1, 3 * i + 2]);
            mesh.face_materials.push(None);
        }
        let spatial = SpatialLimits::default();
        let (observed, spent) = SpatialIndex::build_observed(&asset, &spatial);
        observed.unwrap();
        assert!(spent.node_visits > 6);
        assert_eq!(spent.candidate_tests, 0);
        let limits = measure::MeasureLimits {
            max_work_steps: spent.node_visits,
            ..measure::MeasureLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let index = build_index(&asset, &spatial, &mut work).unwrap();
        assert_eq!(index.triangles().len(), 16);
        assert_eq!(work.steps(), spent.node_visits);
        assert_eq!(work.resident_bytes(), index.allocated_bytes());
    }

    #[test]
    fn exact_older_revision_remains_measurable_after_a_feature_head_advances() {
        let scratch = Scratch::new();
        let (document, original) = fixture(&scratch);
        let selected = scratch.write(
            "select.json",
            &json!({
                "schema":"3dp/model-selection-request/1", "model":&original,
                "query":{"kind":"all"}
            }),
        );
        let selection = selection_requests::select_from_request(
            &document,
            None,
            &selected,
            &ImportLimits::default(),
        )
        .unwrap();
        let feature = scratch.write(
            "feature.json",
            &json!({
                "schema":"3dp/model-feature-request/1", "expected_parent":&original,
                "declaration":{"name":"analytic-face","selections":[selection["selection"]["id"]],
                               "protect":true}
            }),
        );
        let newer = selection_requests::feature_from_request(&document, &feature).unwrap();
        assert_ne!(newer["model"]["revision"], original.revision);
        let before = fs::read(document.join("model.json")).unwrap();
        let old_request = scratch.write("old.json", &scalar(&original));
        let result = measure_from_request(
            &document,
            Some(&original.revision),
            &old_request,
            &ImportLimits::default(),
        )
        .unwrap();
        assert_eq!(result["model"], serde_json::to_value(&original).unwrap());
        assert_eq!(result["measurements"][0]["result"]["distance_mm"], 5.0);
        assert_eq!(fs::read(document.join("model.json")).unwrap(), before);

        let stale_selection = scratch.write(
            "stale-selection.json",
            &json!({
                "schema":REQUEST_SCHEMA, "model":newer["model"],
                "spatial_limits":{"max_bytes":1},
                "queries":[{"kind":"thickness","id":"wrong-revision-region",
                    "selection":selection["selection"],
                    "options":{"mode":"thickness","max_distance_mm":2.0,
                               "agreement_tolerance_mm":0.01}}]
            }),
        );
        let error =
            measure_from_request(&document, None, &stale_selection, &ImportLimits::default())
                .unwrap_err();
        assert_eq!(error.code, "model_artifact_changed");
        assert_eq!(error.field.as_deref(), Some("selection"));
        assert_eq!(fs::read(document.join("model.json")).unwrap(), before);
    }

    #[test]
    fn invalid_request_shapes_and_cli_revision_refuse_before_asset_use() {
        let scratch = Scratch::new();
        let (document, binding) = fixture(&scratch);
        let request = scalar(&binding);
        let wrong_revision = scratch.write("wrong-revision.json", &request);
        let error = measure_from_request(
            &document,
            Some("r9999"),
            &wrong_revision,
            &ImportLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "model_artifact_changed");
        assert_eq!(error.field.as_deref(), Some("revision"));
        let mut duplicate = request.clone();
        duplicate["queries"]
            .as_array_mut()
            .unwrap()
            .push(request["queries"][0].clone());
        let duplicate = scratch.write("duplicate.json", &duplicate);
        assert_eq!(
            measure_from_request(&document, None, &duplicate, &ImportLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("queries.id")
        );
        let mut unknown = request.clone();
        unknown["limitz"] = json!({"max_bytes":1});
        let unknown = scratch.write("unknown.json", &unknown);
        assert_eq!(
            measure_from_request(&document, None, &unknown, &ImportLimits::default())
                .unwrap_err()
                .code,
            "invalid_model_request"
        );
        let mut zero = request;
        zero["limits"] = json!({"max_bytes":0});
        let zero = scratch.write("zero.json", &zero);
        assert_eq!(
            measure_from_request(&document, None, &zero, &ImportLimits::default())
                .unwrap_err()
                .code,
            "measure_invalid_input"
        );
    }

    #[test]
    fn second_query_failure_names_id_and_zero_based_index_without_changing_document() {
        let scratch = Scratch::new();
        let (document, binding) = fixture(&scratch);
        let mut batch = scalar(&binding);
        batch["queries"].as_array_mut().unwrap().push(json!({
            "kind": "distance", "id": "bad-second", "options": {
                "source": {"kind": "world", "point_mm": [1.0, 0.0, 0.0]},
                "target": {"kind": "plane", "equation": [0.0, 0.0, 0.0, 1.0]}
            }
        }));
        let path = scratch.write("two-queries.json", &batch);
        let head_before = fs::read(document.join("model.json")).unwrap();
        let error =
            measure_from_request(&document, None, &path, &ImportLimits::default()).unwrap_err();
        assert_eq!(error.code, "measure_invalid_input");
        assert_eq!(error.field.as_deref(), Some("equation"));
        assert_eq!(error.exit_code, 2);
        assert!(error.message.contains("index 1"), "{}", error.message);
        assert!(error.message.contains("bad-second"), "{}", error.message);
        assert_eq!(fs::read(document.join("model.json")).unwrap(), head_before);
        assert_eq!(
            ModelBinding::from_status(&store::status(&document).unwrap()).unwrap(),
            binding
        );
    }

    #[test]
    fn missing_extra_and_duplicate_parameter_sources_are_refused() {
        let scratch = Scratch::new();
        let (document, binding) = fixture(&scratch);
        let mut required = json!({
            "schema":REQUEST_SCHEMA, "model":binding,
            "queries":[{"kind":"stability","id":"base","options":{
                "density_g_per_cm3":1.2,
                "support":{"point_mm":[0.0,0.0,0.0],"up":[0.0,0.0,1.0]},
                "contact_tolerance_mm":0.05
            }}]
        });
        let missing = scratch.write("missing-source.json", &required);
        assert_eq!(
            measure_from_request(&document, None, &missing, &ImportLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("parameter_sources")
        );
        let origin = json!({"query_id":"base","field":"density_g_per_cm3",
                            "origin":{"kind":"declared_design","profile":"analytic slab"}});
        required["parameter_sources"] = json!([
            origin,
            {"query_id":"base","field":"contact_tolerance_mm",
             "origin":{"kind":"declared_design","profile":"analytic slab"}}
        ]);
        let mut extra = required.clone();
        extra["parameter_sources"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "query_id":"base","field":"min_clearance_mm",
                "origin":{"kind":"declared_design","profile":"analytic slab"}
            }));
        let extra = scratch.write("extra-source.json", &extra);
        assert_eq!(
            measure_from_request(&document, None, &extra, &ImportLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("parameter_sources")
        );
        let mut duplicate = required;
        let repeated = duplicate["parameter_sources"][0].clone();
        duplicate["parameter_sources"]
            .as_array_mut()
            .unwrap()
            .push(repeated);
        let duplicate = scratch.write("duplicate-source.json", &duplicate);
        assert_eq!(
            measure_from_request(&document, None, &duplicate, &ImportLimits::default())
                .unwrap_err()
                .field
                .as_deref(),
            Some("parameter_sources")
        );
    }

    #[test]
    fn stale_binding_and_insufficient_resident_limit_refuse() {
        let scratch = Scratch::new();
        let (document, binding) = fixture(&scratch);
        let mut stale = scalar(&binding);
        stale["model"]["revision_sha256"] = json!("0".repeat(64));
        let stale = scratch.write("stale.json", &stale);
        assert_eq!(
            measure_from_request(&document, None, &stale, &ImportLimits::default())
                .unwrap_err()
                .exit_code,
            5
        );
        let mut small = scalar(&binding);
        small["limits"] = json!({"max_bytes":128});
        let small = scratch.write("small.json", &small);
        let error =
            measure_from_request(&document, None, &small, &ImportLimits::default()).unwrap_err();
        assert_eq!(error.code, "measure_budget_exceeded");
    }
}
