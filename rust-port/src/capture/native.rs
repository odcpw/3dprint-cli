//! Offline native prediction -> the existing capture Store. No transport,
//! selection, authorization, printer access or new archive format. Native and
//! simulator qualification remain separate from successful local retention.
use super::{CaptureError, Result, io_error, store::Store};
use crate::{
    deposition as d, evidence, native_slice as n,
    sim_engine::{direct, input, run},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Box-compatible simulator metrics admitted by both file preflight and the
/// source-bound adapter. Empty/opening selectors retain their separate refusal.
pub(crate) const BOX_METRICS: &[&str] = &[
    "extent",
    "volume",
    "width",
    "height",
    "sag",
    "ringing",
    "weld",
    "flow_ratio",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeFeatureObservation {
    pub feature_id: String,
    pub specimen_id: String,
    /// Existing simulation/features kind. Geometry/object identity is derived.
    pub kind: String,
    pub axis: Option<u8>,
}
#[derive(Clone, Debug)]
pub struct NativePrepareOptions {
    pub package_directory: PathBuf,
    pub expected_package_sha256: String,
    pub context: PathBuf,
    pub fresh_output_directory: PathBuf,
    pub reader: n::ReaderResources,
    pub simulation: run::SimOptions,
    pub direct: direct::DirectOptions,
    pub features: Vec<NativeFeatureObservation>,
}
fn fail(code: &str, message: impl Into<String>, exit: i32) -> CaptureError {
    CaptureError::new(code, message, exit)
}
fn sim(e: crate::simulation::SimFailure) -> CaptureError {
    fail(e.code, e.message, e.exit_code)
}
fn native(e: n::NativeFailure) -> CaptureError {
    fail(&e.code, e.message, e.exit_code)
}
fn read(path: &Path, maximum: u64) -> Result<Vec<u8>> {
    let f = File::open(path).map_err(io_error)?;
    let metadata = f.metadata().map_err(io_error)?;
    if maximum == 0 || !metadata.is_file() || metadata.len() > maximum {
        return Err(fail(
            "input_budget",
            format!(
                "{} is not a regular file within input allowance",
                path.display()
            ),
            2,
        ));
    }
    let mut bytes = Vec::new();
    f.take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > maximum {
        return Err(fail(
            "input_budget",
            "Input grew past its byte allowance",
            2,
        ));
    }
    Ok(bytes)
}
fn json_read(path: &Path, maximum: u64) -> Result<Value> {
    serde_json::from_slice(&read(path, maximum)?)
        .map_err(|e| fail("capture_json_invalid", e.to_string(), 2))
}
fn artifact(path: &Path) -> Result<Value> {
    evidence::artifact(path).map(|a| json!(a)).map_err(io_error)
}
/// Snapshot writes are exclusive; failures retain partial work in the new
/// directory. Serialized document ceilings apply before writing excess bytes.
fn json_write(path: &Path, value: &impl Serialize, maximum: u64) -> Result<()> {
    struct Limited {
        file: File,
        remaining: u64,
        exceeded: bool,
    }
    impl Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() as u64 > self.remaining {
                self.exceeded = true;
                return Err(std::io::Error::other("document byte allowance"));
            }
            self.file.write_all(bytes)?;
            self.remaining -= bytes.len() as u64;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }
    let mut writer = Limited {
        file: OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(io_error)?,
        remaining: maximum,
        exceeded: false,
    };
    let result = serde_json::to_writer_pretty(&mut writer, value);
    if writer.exceeded {
        return Err(fail(
            "input_budget",
            "Snapshot exceeds document allowance",
            2,
        ));
    }
    result.map_err(|e| fail("capture_json_invalid", e.to_string(), 2))?;
    writer.file.sync_all().map_err(io_error)
}
struct Inputs {
    directory: PathBuf,
    remaining: u64,
    maximum_document: u64,
    copies: Vec<Value>,
    frozen: Vec<Value>,
}
impl Inputs {
    fn copy(&mut self, source: &Path, name: &str) -> Result<PathBuf> {
        let bytes = read(source, self.remaining.min(self.maximum_document))?;
        self.remaining -= bytes.len() as u64;
        let target = self.directory.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(io_error)?;
        file.write_all(&bytes).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        let captured = json!({"path":target,"sha256":evidence::digest_bytes(&bytes)});
        self.copies.push(json!({"original":{"path":source.canonicalize().map_err(io_error)?,"sha256":captured["sha256"]},"snapshot":captured}));
        self.frozen.push(captured);
        Ok(target)
    }
    fn json(&mut self, name: &str, value: &impl Serialize) -> Result<PathBuf> {
        let target = self.directory.join(name);
        json_write(&target, value, self.maximum_document)?;
        self.frozen.push(artifact(&target)?);
        Ok(target)
    }
    fn verify(&self) -> Result<()> {
        for v in &self.frozen {
            let a: evidence::Artifact = serde_json::from_value(v.clone())
                .map_err(|e| fail("capture_json_invalid", e.to_string(), 2))?;
            evidence::verify(&a).map_err(|e| fail("input_changed", e.to_string(), 5))?;
        }
        Ok(())
    }
}

fn selectors(
    intent: &d::DepositionPlan,
    context: &Value,
    requests: &[NativeFeatureObservation],
) -> Result<Value> {
    if requests.is_empty() || requests.len() > 256 {
        return Err(fail(
            "invalid_features",
            "Request 1..256 explicit source features",
            2,
        ));
    }
    let specimens = context["specimens"]
        .as_array()
        .ok_or_else(|| fail("invalid_context", "Context needs specimens", 2))?;
    let mut specimen_ids = BTreeSet::new();
    for row in specimens {
        let id = row["id"]
            .as_str()
            .ok_or_else(|| fail("invalid_context", "Specimen needs id", 2))?;
        super::store::safe_id(id)?;
        if !specimen_ids.insert(id) {
            return Err(fail("invalid_context", "Duplicate specimen id", 2));
        }
    }
    let mut seen = BTreeSet::new();
    let plate = match (&intent.manufacturing, &intent.plate_bindings) {
        (d::NativeManufacturingSource::Single(_), None) => None,
        (d::NativeManufacturingSource::Plate(plate), Some(bindings)) => Some((plate, bindings)),
        _ => {
            return Err(fail(
                "plate_identity",
                "Native source and plate feature bindings differ",
                5,
            ));
        }
    };
    let mut instance_specimen = BTreeMap::<&str, &str>::new();
    let mut specimen_instance = BTreeMap::<&str, &str>::new();
    let mut out = Vec::new();
    for r in requests {
        if !seen.insert(&r.feature_id) {
            return Err(fail(
                "invalid_features",
                "One measurement per distinct source feature",
                2,
            ));
        }
        if !specimen_ids.contains(r.specimen_id.as_str()) {
            return Err(fail(
                "specimen_mismatch",
                "Feature specimen is absent from frozen context",
                5,
            ));
        }
        let feature = intent
            .features
            .features
            .iter()
            .find(|f| f.id == r.feature_id)
            .ok_or_else(|| {
                fail(
                    "unknown_feature",
                    format!("No verified source feature {}", r.feature_id),
                    2,
                )
            })?;
        if matches!(feature.rule, d::CoverageRule::Empty { .. }) || r.kind == "opening" {
            return Err(fail(
                "unsupported_selector",
                "An empty opening box cannot identify its surrounding measurement surfaces",
                1,
            ));
        }
        if !BOX_METRICS.contains(&r.kind.as_str())
            || (r.kind == "extent" && r.axis.is_none_or(|a| a > 2))
            || (r.kind != "extent" && r.axis.is_some())
        {
            return Err(fail(
                "invalid_features",
                "Use an existing box-compatible metric; extent requires axis 0..2",
                2,
            ));
        }
        let object = intent
            .objects
            .iter()
            .find(|o| o.id == feature.object_id)
            .ok_or_else(|| fail("unknown_feature", "Verified feature object is missing", 5))?;
        let native_feature = if let Some((plate, bindings)) = plate {
            let pair = bindings.features.get(&feature.id).ok_or_else(|| {
                fail(
                    "plate_identity",
                    "Verified feature lacks an instance/local binding",
                    5,
                )
            })?;
            if crate::native_plate::scoped(&pair.instance, &pair.local) != feature.id {
                return Err(fail(
                    "plate_identity",
                    "Feature scope differs from plate binding",
                    5,
                ));
            }
            if instance_specimen
                .insert(pair.instance.as_str(), r.specimen_id.as_str())
                .is_some_and(|prior| prior != r.specimen_id.as_str())
                || specimen_instance
                    .insert(r.specimen_id.as_str(), pair.instance.as_str())
                    .is_some_and(|prior| prior != pair.instance.as_str())
            {
                return Err(fail(
                    "specimen_instance_mismatch",
                    "One specimen must identify exactly one plate instance",
                    2,
                ));
            }
            let instance = plate
                .instance(&pair.instance)
                .map_err(|e| fail("plate_identity", e.message, 5))?;
            let source = plate
                .request()
                .sources
                .get(&instance.source_sha256)
                .ok_or_else(|| {
                    fail(
                        "plate_identity",
                        "Instance lacks its verified original source",
                        5,
                    )
                })?;
            let placed = plate
                .placed(&pair.instance)
                .map_err(|e| fail("plate_identity", e.message, 5))?;
            let target = plate
                .target_sha256(&pair.instance)
                .map_err(|e| fail("plate_identity", e.message, 5))?;
            json!({"request_sha256":source.frozen.request_sha256(),
                "plate_request_sha256":intent.manufacturing_request_sha256,
                "instance":pair.instance,"local_feature":pair.local,
                "source_sha256":instance.source_sha256,
                "placed_candidate_sha256":placed.candidate_sha256(),
                "target_sha256":target,"geometry_sha256":feature.geometry_sha256})
        } else {
            json!({"request_sha256":intent.manufacturing_request_sha256,
                "geometry_sha256":feature.geometry_sha256})
        };
        let mut row = json!({"id":feature.id,"specimen":r.specimen_id,"kind":r.kind,
            "object":feature.object_id,"box_mm":[feature.bounds.min.0,feature.bounds.max.0],
            "include_support":matches!(object.role,d::ObjectRole::SacrificialPin|d::ObjectRole::GeneratedSupport),
            "native_feature":native_feature,
            "scope":"Existing simulator bead-midpoint selection in the exact source-derived plate box; not complete-feature or physical acceptance"});
        if let Some(axis) = r.axis {
            row["axis"] = json!(axis);
        }
        out.push(row);
    }
    Ok(json!({"features":out}))
}

/// Local persistent staging only. Returns the ordinary capture-input/1 record;
/// receipt metadata explicitly says remote archival and selection did not occur.
/// The same bytes at another path have a different evaluation identity, because
/// the existing FS09 identity includes the absolute G-code Artifact path.
pub fn prepare(store: &Store, options: &NativePrepareOptions) -> Result<Value> {
    fs::create_dir(&options.fresh_output_directory).map_err(|e| {
        fail(
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                "output_exists"
            } else {
                "capture_io_failed"
            },
            e.to_string(),
            5,
        )
    })?;
    let output = options
        .fresh_output_directory
        .canonicalize()
        .map_err(io_error)?;
    let result = prepare_inner(store, options, &output);
    if let Err(e) = &result {
        // Failure retention never masks the real error (including budgets).
        let _ = json_write(
            &output.join("failure.json"),
            &json!({"code":e.code,"message":e.message,"exit":e.exit,"scope":"offline native capture preparation; no remote archive or print"}),
            options.direct.limits.max_document_bytes,
        );
    }
    result
}
fn prepare_inner(store: &Store, o: &NativePrepareOptions, output: &Path) -> Result<Value> {
    let max = o.direct.limits.max_document_bytes;
    let directory = o.package_directory.canonicalize().map_err(io_error)?;
    let manifest_path = directory.join("native-package.json");
    let manifest_bytes = read(&manifest_path, max)?;
    if evidence::digest_bytes(&manifest_bytes) != o.expected_package_sha256 {
        return Err(fail("stale_hash", "Native manifest changed", 5));
    }
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| fail("invalid_package", e.to_string(), 2))?;
    let reopened = n::read_package_with_resources(
        &directory,
        &o.expected_package_sha256,
        &o.direct.limits,
        &o.reader,
    )
    .map_err(native)?;
    // Reader validated this exact complete graph, paths and alias identities.
    // Use the same immutable manifest bytes to locate its own G-code member.
    if evidence::digest(&manifest_path).map_err(io_error)? != o.expected_package_sha256 {
        return Err(fail(
            "stale_hash",
            "Native manifest changed during replay",
            5,
        ));
    }
    let member_path = manifest["members"]["native.gcode"]["path"]
        .as_str()
        .ok_or_else(|| fail("invalid_package", "Native G-code member missing", 5))?;
    let gcode = directory.join(member_path);
    let d::ScheduleSource::Native { intent } = &reopened.execution.schedule.source else {
        return Err(fail("not_native_intent", "Native source required", 5));
    };
    let mut snapshots = Inputs {
        directory: output.to_path_buf(),
        remaining: o.direct.limits.max_input_bytes,
        maximum_document: max,
        copies: Vec::new(),
        frozen: Vec::new(),
    };
    let original_context = snapshots.copy(&o.context, "context-source.json")?;
    let mut context = json_read(&original_context, max)?;
    if context["schema"] != "3dp/capture-context/1"
        || context["project"].as_str().is_none_or(str::is_empty)
    {
        return Err(fail(
            "invalid_context",
            "Use capture-context/1 with project",
            2,
        ));
    }
    if o.simulation.context != json!({}) && o.simulation.context != context {
        return Err(fail(
            "prediction_context_mismatch",
            "Simulation and capture contexts differ",
            5,
        ));
    }
    if o.simulation.features.is_some() || context.get("features").is_some() {
        return Err(fail(
            "unsupported_selector",
            "Native capture derives selectors; caller feature geometry is not authority",
            2,
        ));
    }
    if o.simulation.region.is_some() {
        return Err(fail(
            "partial_prediction",
            "Native capture needs a whole-file prediction",
            1,
        ));
    }
    let supports: Vec<_> = intent
        .objects
        .iter()
        .filter(|x| {
            matches!(
                x.role,
                d::ObjectRole::SacrificialPin | d::ObjectRole::GeneratedSupport
            )
        })
        .map(|x| x.id.clone())
        .collect();
    if context
        .get("sacrificial_support_objects")
        .is_some_and(|v| *v != json!(supports))
    {
        return Err(fail(
            "prediction_context_mismatch",
            "Support object context differs from native source",
            5,
        ));
    }
    context["sacrificial_support_objects"] = json!(supports);
    let features = selectors(intent, &context, &o.features)?;
    let context_path = snapshots.json("context.json", &context)?;
    let features_path = snapshots.json("features.json", &features)?;
    let mut opts = o.simulation.clone();
    if !opts.element_mm.is_finite()
        || !opts.raster_mm.is_finite()
        || opts.ambient_c.is_some_and(|x| !x.is_finite())
    {
        return Err(fail(
            "invalid_argument",
            "Finite simulation inputs required",
            2,
        ));
    }
    if opts.ambient_c.is_some() && opts.printer_state.is_some() {
        return Err(fail(
            "conflicting_input",
            "Ambient and printer snapshot are mutually exclusive",
            2,
        ));
    }
    opts.context = json_read(&context_path, max)?;
    opts.features = Some(json_read(&features_path, max)?);
    let thresholds_original = opts
        .thresholds
        .clone()
        .unwrap_or_else(|| opts.root.join("profiles/thresholds-default.toml"));
    let thresholds = snapshots.copy(&thresholds_original, "thresholds.toml")?;
    let expected_thresholds = input::load_thresholds_path(&thresholds).map_err(sim)?;
    opts.thresholds = Some(thresholds);
    let expected_snapshot_ambient = if let Some(path) = &opts.printer_state {
        let path = snapshots.copy(path, "printer-state.json")?;
        let ambient = input::ambient_from_state(&path)
            .map_err(sim)?
            .ok_or_else(|| {
                fail(
                    "invalid_printer_state",
                    "Snapshot has no finite chamber reading",
                    2,
                )
            })?;
        opts.printer_state = Some(path);
        Some(ambient)
    } else {
        None
    };
    if let Some(loads) = &opts.loads {
        let path = snapshots.json("loads.json", loads)?;
        opts.loads = Some(json_read(&path, max)?);
    }
    let model = if let Some(model) = &opts.model_value {
        if opts.model.is_some() || opts.calibration.is_some() {
            return Err(fail(
                "conflicting_input",
                "An effective model and model/calibration paths cannot both be supplied",
                2,
            ));
        }
        model.clone()
    } else {
        let raw = opts.model.as_deref().unwrap_or("q2-pla-generic");
        let mut source = PathBuf::from(raw);
        if source.extension().is_none() && !source.exists() {
            source = opts.root.join("profiles/sim").join(format!("{raw}.toml"));
        }
        let model_path = snapshots.copy(&source, "model-source.toml")?;
        let calibration = opts
            .calibration
            .as_ref()
            .map(|p| {
                snapshots.copy(
                    p,
                    if p.extension().is_some_and(|x| x == "json") {
                        "calibration-source.json"
                    } else {
                        "calibration-source.toml"
                    },
                )
            })
            .transpose()?;
        let policy_path = snapshots.copy(
            &opts.root.join("profiles/thresholds-default.toml"),
            "calibration-policy.toml",
        )?;
        let table: toml::Value = toml::from_str(
            std::str::from_utf8(&read(&policy_path, max)?)
                .map_err(|e| fail("invalid_input", e.to_string(), 2))?,
        )
        .map_err(|e| fail("missing_thresholds", e.to_string(), 3))?;
        let policy =
            serde_json::to_value(table.get("simulate_learning").ok_or_else(|| {
                fail("missing_thresholds", "Missing simulate_learning policy", 3)
            })?)
            .map_err(|e| fail("missing_thresholds", e.to_string(), 3))?;
        input::load_model(
            &opts.root,
            model_path.to_str(),
            calibration.as_deref(),
            &opts.context,
            &run::implementation_signature(),
            &policy,
        )
        .map_err(sim)?
    };
    let model_path = snapshots.json("effective-model.json", &model)?;
    opts.model_value = Some(json_read(&model_path, max)?);
    opts.model = None;
    opts.calibration = None;
    let direct_path = snapshots.json("direct-options.json", &o.direct)?;
    let direct: direct::DirectOptions = serde_json::from_slice(&read(&direct_path, max)?)
        .map_err(|e| fail("invalid_input", e.to_string(), 2))?;
    snapshots.json("simulation-options.json", &opts)?;
    snapshots.verify()?;
    // The public reader's resolver scope has ended. Actual FS09 audit performs
    // source validation again. Reuse its exact already-checked archive aliases
    // for this synchronous audit only, with no fallback to original files.
    let mut mapping = BTreeMap::new();
    for (alias, canonical) in manifest["aliases"]
        .as_object()
        .ok_or_else(|| fail("invalid_package", "Missing aliases", 5))?
    {
        let canonical = canonical
            .as_str()
            .ok_or_else(|| fail("invalid_package", "Invalid alias", 5))?;
        let physical = manifest["sources"][canonical]["path"]
            .as_str()
            .ok_or_else(|| fail("invalid_package", "Missing alias source", 5))?;
        mapping.insert(
            PathBuf::from(alias),
            n::resolver::ReadBinding {
                identity: PathBuf::from(canonical),
                physical: directory.join(physical),
            },
        );
    }
    let prepared = n::resolver::with_sources(mapping, || {
        direct::prepare_emitted(&reopened.execution, &reopened.output, &direct)
    })
    .map_err(io_error)?
    .map_err(sim)?;
    let result = run::run_prepared_file(&prepared, &gcode, &opts, direct.limits.max_input_bytes)
        .map_err(sim)?;
    snapshots.verify()?;
    if result.report["analysis"]["thresholds"] != expected_thresholds {
        return Err(fail(
            "input_changed",
            "Report thresholds differ from frozen inputs",
            5,
        ));
    }
    if let Some(c) = expected_snapshot_ambient {
        if result.report["conditions"]["ambient_source"]
            != "recorded printer state (heater_generic chamber)"
            || result.report["conditions"]["ambient_c"] != json!((c * 10.).round() / 10.)
        {
            return Err(fail(
                "input_changed",
                "Report ambient differs from frozen snapshot",
                5,
            ));
        }
    }
    let expected_model = crate::manufacturing::canonical_hash(&(
        &opts.model_value,
        &prepared.settings,
        &opts.context,
        &opts.features,
        &opts.loads,
    ))
    .map_err(|e| fail("invalid_model", e.message, 2))?;
    if result.report["model_input_sha256"] != expected_model {
        return Err(fail(
            "input_changed",
            "Report model inputs differ from frozen model/context/selectors",
            5,
        ));
    }
    let report = snapshots.json("simulation.json", &result.report)?;
    let binding = json!({"kind":"native_capture_binding","scope":"Local offline numerical prediction and retention only; no remote archive, selection, authorization or physical qualification", "archive_state":"local_only","remote_archived":false,
        "package":{"path":manifest_path,"sha256":o.expected_package_sha256},"inspection":reopened.inspection,
        "gcode":result.report["gcode"],"prediction":artifact(&report)?,
        "feature_requests":o.features,"verified_source_features":intent.features,
        "frozen_inputs":snapshots.frozen,"original_inputs":snapshots.copies,
        "evaluation_identity_scope":"Absolute G-code path and bytes are bound; relocating identical bytes changes evaluation_input_sha256",
        "measurement_scope":"Source identities preserved; existing bead-midpoint simulator selectors are not whole-feature physical acceptance"});
    let binding_path = snapshots.json("native-capture.json", &binding)?;
    snapshots.verify()?;
    let mut record = store.prepare_checked(
        &gcode,
        &context_path,
        &[manifest_path, binding_path],
        Some(&report),
        |record| {
            // Check the actual retained refs against every already-verified package
            // pin, not just still-present source paths. Generic capture follows refs but
            // does not itself know this complete native inventory requirement.
            let retained: BTreeSet<_> = record["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["sha256"].as_str())
                .chain(record["gcode"]["sha256"].as_str())
                .collect();
            if !retained.contains(o.expected_package_sha256.as_str()) {
                return Err(fail(
                    "input_changed",
                    "Archive did not retain the exact native manifest",
                    5,
                ));
            }
            for collection in ["members", "sources"] {
                for row in manifest[collection]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                {
                    if !row["sha256"]
                        .as_str()
                        .is_some_and(|sha| retained.contains(sha))
                    {
                        return Err(fail(
                            "input_changed",
                            "Archive lacks an exact native member/source",
                            5,
                        ));
                    }
                }
            }
            snapshots.verify()
        },
    )?;
    // Returned receipt metadata only; the existing capture-input/1 archive bytes
    // and historical before-print matching semantics remain unchanged.
    record["local_preparation"] = json!({"archive_state":"local_only","remote_archived":false,"selected":false,"print_authorized":false,"output_directory":output});
    Ok(record)
}
