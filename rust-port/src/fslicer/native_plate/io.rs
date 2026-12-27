//! Bounded offline source-alias request -> ordinary FrozenPlate file.
//! The existing plate/placement producers own all geometry and target semantics.
use super::{AssemblyBinding, PlateInstance, PlateRequest, PlateSource};
use crate::{
    deposition as d,
    evidence::{self, Artifact},
    manufacturing as m, native_placement as place, native_slice as n, planar as p,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const SCHEMA: &str = "3dp/native-plate-request/1";
const SCOPE: &str = "Offline frozen source/placement binding only; no complete slice, machine-envelope qualification, selection eligibility or physical authorization";

#[derive(Debug, Clone)]
pub struct PlanOptions {
    pub request: PathBuf,
    pub output: PathBuf,
    pub limits: d::Limits,
    pub resources: n::ReaderResources,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRequest {
    schema: String,
    #[serde(deserialize_with = "unique_sources")]
    sources: BTreeMap<String, Artifact>,
    instances: Vec<RequestedInstance>,
    accuracy: p::AccuracyPolicy,
    resources: m::ResourceBudget,
    machine_fixed_protected_surface_ids: Vec<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestedInstance {
    id: String,
    source: String,
    allowed: Vec<place::BuildPose>,
    choice_index: usize,
    assembly: AssemblyBinding,
}
// serde's ordinary map would silently replace a repeated source alias. The
// shared reader has already reserved the entire typed parse before this runs.
fn unique_sources<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Artifact>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = BTreeMap<String, Artifact>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique named frozen-plan artifacts")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut sources = BTreeMap::new();
            while let Some((alias, artifact)) = map.next_entry::<String, Artifact>()? {
                if sources.insert(alias, artifact).is_some() {
                    return Err(serde::de::Error::custom("Duplicate source alias"));
                }
            }
            Ok(sources)
        }
    }
    deserializer.deserialize_map(Visitor)
}
fn fail(code: &str, message: impl Into<String>, exit_code: i32) -> n::NativeFailure {
    n::NativeFailure {
        code: code.into(),
        message: message.into(),
        exit_code,
        hint: "Use help plate-plan for the source-alias contract; retain exact slice-plan Artifact references, correct the named input or explicit caller limit, and choose a fresh output path. No output grants slice or print acceptance.".into(),
        attempt: None,
    }
}
fn io(error: std::io::Error) -> n::NativeFailure {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        fail("publication_conflict", error.to_string(), 5)
    } else {
        fail("io_error", error.to_string(), 3)
    }
}
fn actionable(mut error: n::NativeFailure) -> n::NativeFailure {
    // Plate's PlanarError adapter cannot carry FS01/placement exit codes
    // through its geometry seam. Restore those existing typed categories.
    if matches!(
        error.code.as_str(),
        "stale_source" | "binding_changed" | "spec_changed"
    ) {
        error.exit_code = 5;
    }
    if error.code == "placement_domain" {
        error.exit_code = 2;
    }
    error.hint = if error.attempt.is_some() || error.code == "publication_conflict" {
        "Inspect the existing output and its exact source bindings before any retry; retain it, correct the named cause, and use a new output path for a new operation. No output grants slice or print acceptance.".into()
    } else {
        fail("", "", 1).hint
    };
    error
}
fn output_path(path: &Path) -> n::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| fail("invalid_output", "Output needs a file name", 2))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let output = parent.canonicalize().map_err(io)?.join(name);
    match fs::symlink_metadata(&output) {
        Ok(_) => Err(fail(
            "publication_conflict",
            format!("{} already exists", output.display()),
            5,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(output),
        Err(e) => Err(io(e)),
    }
}

pub fn run(options: &PlanOptions) -> n::Result<Map<String, Value>> {
    run_inner(options).map_err(actionable)
}
fn run_inner(options: &PlanOptions) -> n::Result<Map<String, Value>> {
    let mut admission = n::ReadAdmission::new(&options.resources)?;
    d::limits(&options.limits)?;
    let request_path = options.request.canonicalize().map_err(io)?;
    let output = output_path(&options.output)?;
    let probe =
        admission.request_resources(&request_path, &options.limits, "invalid_plate_request")?;
    let mut budget = admission.budget(&probe.declared)?;
    let (request, raw): (PlanRequest, _) = admission.typed_probed(
        &request_path,
        &probe,
        None,
        &mut budget,
        "invalid_plate_request",
    )?;
    budget.metadata(&(&request_path, probe.stamp.sha256()))?;
    let input_artifact = Artifact {
        path: request_path.clone(),
        sha256: probe.stamp.sha256().into(),
    };
    // Full bytes were admitted and bound to the probe. They are no longer needed;
    // the conservative reservation and cumulative input charges are not refunded.
    drop(raw);
    if request.schema != SCHEMA {
        return Err(fail(
            "unsupported_plate_request",
            format!("Expected {SCHEMA}"),
            2,
        ));
    }
    if request.sources.is_empty()
        || request.instances.is_empty()
        || request.sources.len() > options.limits.max_features
        || request.instances.len() > options.limits.max_features
        || request.machine_fixed_protected_surface_ids.len() > options.limits.max_features
    {
        return Err(fail(
            "resource_budget",
            "Nonempty source/instance sets must fit the caller feature ceiling",
            1,
        ));
    }
    let mut used = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for instance in &request.instances {
        budget.charge(
            instance.id.len() as u64 + instance.source.len() as u64 + 256,
            1,
        )?;
        if instance.id.trim().is_empty()
            || !ids.insert(&instance.id)
            || !request.sources.contains_key(&instance.source)
        {
            return Err(fail(
                "plate_source_alias",
                "Empty/duplicate instance ID or unknown source alias",
                2,
            ));
        }
        used.insert(&instance.source);
    }
    if used.len() != request.sources.len() || request.sources.keys().any(|s| s.trim().is_empty()) {
        return Err(fail(
            "plate_source_alias",
            "Every nonempty source alias must be used explicitly",
            2,
        ));
    }
    drop((used, ids));
    let mut sources = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    for (alias, artifact) in &request.sources {
        admission.checkpoint()?;
        if artifact.sha256.len() != 64
            || !artifact
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(fail(
                "invalid_source_artifact",
                format!("{alias}: use the exact slice-plan Artifact SHA256"),
                2,
            ));
        }
        let path = if artifact.path.is_absolute() {
            artifact.path.clone()
        } else {
            request_path.parent().unwrap().join(&artifact.path)
        }
        .canonicalize()
        .map_err(io)?;
        let original = admission.resources(
            &path,
            &options.limits,
            "invalid_source_plan",
            Some(&artifact.sha256),
        )?;
        if original.is_plate {
            return Err(fail(
                "unsupported_plate_source",
                "A source alias must name an original single FrozenPlan, not a plate",
                2,
            ));
        }
        let (frozen, raw): (m::FrozenPlan, _) = admission.typed_probed(
            &path,
            &original,
            Some(&artifact.sha256),
            &mut budget,
            "invalid_source_plan",
        )?;
        drop(raw);
        let key = m::canonical_hash_bounded(&frozen, &mut budget)?;
        budget.metadata(&(alias, &key, artifact))?;
        aliases.insert(
            alias.clone(),
            (
                key.clone(),
                Artifact {
                    path,
                    sha256: artifact.sha256.clone(),
                },
            ),
        );
        // Repeated aliases of exactly the same frozen source share its canonical
        // catalogue entry only AFTER each actual read/hash has been charged.
        if let Some(existing) = sources.get(&key) {
            let existing: &PlateSource = existing;
            if existing.frozen != frozen {
                return Err(fail("stale_hash", "Canonical source collision", 5));
            }
        } else {
            sources.insert(key, PlateSource { frozen });
        }
    }
    let mut instances = Vec::new();
    let mut instance_aliases = BTreeMap::new();
    budget.charge(request.instances.len() as u64 * 1024, 1)?;
    for instance in request.instances {
        let (key, _) = &aliases[&instance.source];
        let source = &sources[key].frozen;
        budget.metadata(&(
            &instance.id,
            &instance.source,
            key,
            &request.accuracy,
            &request.machine_fixed_protected_surface_ids,
        ))?;
        instance_aliases.insert(instance.id.clone(), instance.source);
        instances.push(PlateInstance {
            id: instance.id,
            source_sha256: key.clone(),
            placement: place::PlacementDomain {
                source_request_sha256: source.request_sha256().into(),
                source_plan_sha256: source.plan_sha256().into(),
                source_candidate_sha256: source.candidate_sha256().into(),
                accuracy: request.accuracy.clone(),
                machine_fixed_protected_surface_ids: request
                    .machine_fixed_protected_surface_ids
                    .clone(),
                allowed: instance.allowed,
            },
            choice_index: instance.choice_index,
            assembly: instance.assembly,
        });
    }
    let request = PlateRequest {
        sources,
        instances,
        accuracy: request.accuracy,
        resources: request.resources,
        machine_fixed_protected_surface_ids: request.machine_fixed_protected_surface_ids,
    };
    admission.checkpoint()?;
    let remaining = admission.remaining_input_bytes()?;
    let mut native_error = None;
    let result = m::validation_reads::with_budget(remaining, &mut budget, |b| {
        // Existing freeze performs full source/placement/section replay. The
        // outer allowance includes all children without replacing their caps.
        super::freeze_plate(request, b).map_err(|error| {
            let planar = p::error(&error.code, error.message.clone());
            native_error = Some(error);
            planar
        })
    });
    let plate = result.map_err(|error| match native_error {
        Some(native) if native.code == error.code && native.message == error.message => native,
        _ => error.into(),
    })?;
    admission.checkpoint()?;
    let bytes = serialize_bounded(
        &plate,
        options
            .limits
            .max_document_bytes
            .min(plate.request().resources.max_input_bytes),
        &mut budget,
    )?;
    budget.charge(0, bytes.len() as u64 / 64 + 1)?;
    admission.checkpoint()?;
    budget.metadata(&output)?;
    budget.charge(64, 1)?;
    let output_artifact = Artifact {
        path: output.clone(),
        sha256: evidence::digest_bytes(&bytes),
    };
    admission.checkpoint()?;
    budget.metadata(&(
        &input_artifact,
        &output_artifact,
        &aliases,
        &instance_aliases,
    ))?;
    let mut source_map = Map::new();
    let mut targets = Map::new();
    for instance in &plate.request().instances {
        let alias = &instance_aliases[&instance.id];
        let (key, artifact) = &aliases[alias];
        let source = &plate.request().sources[key].frozen;
        budget.metadata(&(
            &instance.id,
            alias,
            key,
            artifact,
            source.request_sha256(),
            source.plan_sha256(),
            source.candidate_sha256(),
            plate.placed(&instance.id)?.candidate_sha256(),
            plate.target_sha256(&instance.id)?,
        ))?;
        source_map.insert(
            instance.id.clone(),
            json!({
                "alias":alias, "artifact":artifact, "catalog_sha256":key,
                "request_sha256":source.request_sha256(), "plan_sha256":source.plan_sha256(),
                "candidate_sha256":source.candidate_sha256(),
                "placed_candidate_sha256":plate.placed(&instance.id)?.candidate_sha256()
            }),
        );
        targets.insert(
            instance.id.clone(),
            json!(plate.target_sha256(&instance.id)?),
        );
    }
    budget.metadata(&(
        &output_artifact,
        &input_artifact,
        &source_map,
        &targets,
        plate.request_sha256(),
        plate.candidate_sha256(),
        SCOPE,
    ))?;
    let payload = json!({"plan":output_artifact, "request":input_artifact,
        "request_sha256":plate.request_sha256(), "candidate_sha256":plate.candidate_sha256(),
        "sources":source_map, "targets":targets, "scope":SCOPE, "selection_eligible":false});
    budget.metadata(&payload)?;
    admission.checkpoint()?;
    publish(&output, &bytes, &admission, &mut budget)?;
    // Move the already-admitted payload; no fallible parse/hash follows publish.
    match payload {
        Value::Object(map) => Ok(map),
        _ => unreachable!(),
    }
}

// Existing bounded counting pass; the 16 factor is its retained() contract.
// One exact buffer follows, with a writer that refuses any unreserved growth.
fn serialize_bounded(
    value: &impl Serialize,
    maximum: u64,
    budget: &mut p::WorkBudget,
) -> n::Result<Vec<u8>> {
    let size = place::retained(value, budget)? / 16;
    if size > maximum {
        return Err(fail(
            "resource_budget",
            "Frozen plate exceeds output document allowance",
            1,
        ));
    }
    budget.charge(size, 1)?;
    let capacity = usize::try_from(size)
        .map_err(|_| fail("resource_budget", "Output exceeds address space", 1))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|e| fail("resource_budget", e.to_string(), 1))?;
    struct Writer<'a> {
        bytes: &'a mut Vec<u8>,
        maximum: usize,
        budget: &'a mut p::WorkBudget,
    }
    impl Write for Writer<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.budget
                .charge(0, bytes.len() as u64 / 64 + 1)
                .map_err(std::io::Error::other)?;
            if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("Output grew after bounded count"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let result = serde_json::to_writer(
        Writer {
            bytes: &mut bytes,
            maximum: capacity,
            budget,
        },
        value,
    );
    budget.checkpoint()?;
    result.map_err(|e| fail("resource_budget", e.to_string(), 1))?;
    if bytes.len() != capacity {
        return Err(fail("stale_hash", "Output changed after bounded count", 5));
    }
    Ok(bytes)
}
struct Pending(PathBuf);
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn publish(
    output: &Path,
    bytes: &[u8],
    admission: &n::ReadAdmission,
    budget: &mut p::WorkBudget,
) -> n::Result<()> {
    admission.checkpoint()?;
    budget.checkpoint()?;
    let parent = output.parent().unwrap();
    let pending_path = parent.join(format!(".plate-plan-{}.pending", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending_path)
        .map_err(io)?;
    let pending = Pending(pending_path);
    let written = (|| -> n::Result<()> {
        for chunk in bytes.chunks(8192) {
            admission.checkpoint()?;
            budget.charge(0, chunk.len() as u64 / 64 + 1)?;
            file.write_all(chunk).map_err(io)?;
        }
        file.sync_all().map_err(io)
    })();
    // Close before Pending cleanup on either success or a failed write.
    drop(file);
    written?;
    admission.checkpoint()?;
    budget.checkpoint()?;
    // Reuse the repository's atomic no-replace primitive, including a competing
    // create after the initial existence check. Final path never holds a prefix.
    #[cfg(not(target_os = "windows"))]
    evidence::publish_no_replace(&pending.0, output).map_err(io)?;
    // A hard-link create is atomic and refuses an existing Windows destination;
    // it cannot acquire replace-existing rename semantics. Unsupported filesystems
    // refuse with io_error. Pending owns only the temporary link, never output.
    #[cfg(target_os = "windows")]
    fs::hard_link(&pending.0, output).map_err(io)?;
    let finish = || -> n::Result<()> {
        #[cfg(target_os = "linux")]
        File::open(parent).and_then(|f| f.sync_all()).map_err(io)?;
        admission.checkpoint()?;
        budget.checkpoint()?;
        Ok(())
    };
    finish().map_err(|mut error| {
        error.attempt = Some(output.to_path_buf());
        error.message = format!(
            "Complete file published at {}; final durability/deadline check failed: {}",
            output.display(),
            error.message
        );
        error
    })
}

pub fn contract() -> Value {
    json!({
        "schema":SCHEMA, "output_schema":"3dp/native-plate/1", "command":"plate-plan",
        "required":["schema","sources","instances","accuracy","resources","machine_fixed_protected_surface_ids"],
        "sources":"Nonempty map of unique names to exact existing slice-plan Artifact {path,sha256}. Relative Artifact paths resolve beside this request. Original FrozenPlan contents are never rewritten.",
        "instances":"Each {id,source,allowed,choice_index,assembly} names one source alias. IDs are unique; every alias is used. No caller catalog/request/candidate/target hash is accepted.",
        "allowed":"Explicit BuildPose list: quarter_turns_z is 0..3; translation_xy_mm is two finite exact-grid millimetres applied after rotation. Z never changes. choice_index selects an existing entry within the source's original candidate cap.",
        "assembly":"Existing AssemblyBinding: {kind:independent}, or {kind:declared,assembly_id,source_plate_to_assembly:{axes,origin_mm}}. Proper signed-permutation axes and exact-grid origin are validated by the existing freezer.",
        "accuracy":"Unchanged explicit AccuracyPolicy used for every placement; no automatic coarsening.",
        "resources":"Explicit plate ResourceBudget. Caller --limits/--resources remain independent ceilings from before the first read. The first original plate declaration sets the operation deadline from that start; child reads keep their original file/parser/source caps without replacing the plate total or resetting its clock. Cumulative reads also apply.",
        "machine_fixed_protected_surface_ids":"Exact IDs copied into each PlacementDomain; machine-fixed protections do not rotate with a part.",
        "publication":"Existing parent directory, new file only, atomic no-replace. No overwrite flag or printer action.",
        "scope":SCOPE, "selection_eligible":false,
        "example_is_template":true,
        "example_note":"Replace both Artifact objects with exact plan objects returned by slice-plan. Choose placements and budgets for those complete sources; the example does not assert arbitrary source geometry fits.",
        "example":{
            "schema":SCHEMA,
            "sources":{"small":{"path":"small/frozen-plan.json","sha256":"<small slice-plan plan.sha256>"},"large":{"path":"large/frozen-plan.json","sha256":"<large slice-plan plan.sha256>"}},
            "instances":[
                {"id":"small","source":"small","allowed":[{"quarter_turns_z":0,"translation_xy_mm":[-20.,0.]}],"choice_index":0,"assembly":{"kind":"independent"}},
                {"id":"large","source":"large","allowed":[{"quarter_turns_z":1,"translation_xy_mm":[224.,0.]}],"choice_index":0,"assembly":{"kind":"independent"}}
            ],
            "accuracy":p::AccuracyPolicy::default(),
            "resources":{"memory_bytes":2147483648_u64,"wall_time_seconds":120,"max_input_bytes":16777216,"max_candidates":3},
            "machine_fixed_protected_surface_ids":[]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("plate-io-admission-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
    }
    fn resources() -> m::ResourceBudget {
        m::ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            wall_time_seconds: 120,
            max_input_bytes: 1024 * 1024,
            max_candidates: 3,
        }
    }
    #[test]
    fn alias_document_same_length_replacement_after_probe_is_refused() {
        let temp = Temp::new();
        let path = temp.0.join("request.json");
        let document = json!({"schema":SCHEMA,"resources":resources(),"sources":{},"instances":[],
            "accuracy":p::AccuracyPolicy::default(),"machine_fixed_protected_surface_ids":[]});
        let original = serde_json::to_vec(&document).unwrap();
        fs::write(&path, &original).unwrap();
        let mut admission = n::ReadAdmission::new(&n::ReaderResources::default()).unwrap();
        let probe = admission
            .request_resources(&path, &d::Limits::default(), "invalid_plate_request")
            .unwrap();
        let mut budget = admission.budget(&probe.declared).unwrap();
        let mut changed = original.clone();
        let at = changed
            .windows(SCHEMA.len())
            .position(|s| s == SCHEMA.as_bytes())
            .unwrap();
        changed[at] = b'4';
        assert_eq!(changed.len(), original.len());
        fs::write(&path, changed).unwrap();
        let error = admission
            .typed_probed::<PlanRequest>(&path, &probe, None, &mut budget, "invalid_plate_request")
            .unwrap_err();
        assert_eq!(error.code, "stale_hash");
        assert_eq!(error.exit_code, 5);
        // Admission-only regression; the complete two-child integration below
        // supplies the separate actual geometry positive, never this empty map.
        assert!(!temp.0.join("plate.json").exists());
    }
    #[test]
    fn competing_create_after_output_preflight_cannot_be_overwritten() {
        let temp = Temp::new();
        let target = output_path(&temp.0.join("plate.json")).unwrap();
        fs::write(&target, b"existing competing publication").unwrap();
        let admission = n::ReadAdmission::new(&n::ReaderResources::default()).unwrap();
        let mut budget = p::WorkBudget::new(&resources()).unwrap();
        let error = publish(
            &target,
            b"new bytes must not replace",
            &admission,
            &mut budget,
        )
        .unwrap_err();
        assert_eq!(error.code, "publication_conflict");
        assert_eq!(error.exit_code, 5);
        assert_eq!(
            fs::read(&target).unwrap(),
            b"existing competing publication"
        );
        assert_eq!(
            fs::read_dir(&temp.0).unwrap().count(),
            1,
            "Owned pending file is cleaned after conflict"
        );
    }
}
