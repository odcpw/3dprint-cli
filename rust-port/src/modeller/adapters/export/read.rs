//! Bounded verification of immutable export metadata for the manufacturing adapter.
//! The caller supplies its existing aggregate byte reader. Actual geometry is
//! separately verified and imported by FSlicer; this reader establishes the
//! declared check, request, requirement, intent-source and face-map bindings, and
//! proves every direct feature-map membership against the stored FM02/FM03 source
//! membership bytes. It never loads positions or triangles.
use super::{
    ExportRequest,
    codec::CodecFormat,
    feature_map::{self, ExportIdentity, ExportMapping, FeatureMap, FeatureMapLimits, SourceProof},
    record::{EXPORT_SCHEMA, ExportRecord},
};
use crate::{
    evidence::{self, Artifact},
    manufacturing::Requirement,
    modeller::{
        check::ShellScope,
        document::{RevisionRecord, valid_digest, valid_revision},
        intent::{self, FeatureIntent},
        intersection::IntersectionScope,
        mesh::{ModelError, ModelResult},
    },
    native_slice::resolver,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    mem::size_of,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub struct ReadLimits {
    pub max_document_bytes: u64,
    pub max_admitted_bytes: u64,
    pub max_elapsed_ms: u64,
    pub cancellation: Option<Arc<AtomicBool>>,
}

pub struct BoundExport {
    /// Original root-relative identities, not rewritten into a different record.
    pub record: ExportRecord,
    pub revision: RevisionRecord,
    pub revision_bytes: Vec<u8>,
    /// Strictly parsed and source-proven feature map.
    pub feature_map: FeatureMap,
    /// The same bytes as a JSON tree for existing Value consumers (charged separately).
    pub feature_map_value: Value,
    pub feature_map_proof: SourceProof,
    pub intent_bytes: Vec<Vec<u8>>,
    /// Canonical absolute identities for the existing manufacturing SourceBinding,
    /// including the selection records, source revisions and membership blobs proven.
    pub records: Vec<Artifact>,
    pub peak_admitted_bytes: u64,
}

fn fail(code: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut error = ModelError::new(code, message, exit);
    error.hint = "Use the intact immutable model export and its original revision, intent and check records.".into();
    error
}
fn invalid(message: impl Into<String>) -> ModelError {
    fail("model_export_invalid", message, 2)
}
fn changed(message: impl Into<String>) -> ModelError {
    fail("model_artifact_changed", message, 5)
}
fn budget() -> ModelError {
    fail(
        "model_export_budget_exceeded",
        "Export metadata exceeds its aggregate admitted byte or elapsed-time budget",
        2,
    )
}

/// Parsed JSON trees are charged at this multiple of their raw bytes (root's allowance).
const TREE_FACTOR: u64 = 128;
/// A typed `FeatureMap` holds at most this multiple of its raw JSON bytes: every u64 needs
/// at least two raw bytes (digit and separator) and every String/Vec header at least two
/// (`""`/`[]`), so 24-byte headers and 8-byte integers stay below 16x.
const TYPED_MAP_FACTOR: u64 = 16;
/// Materialized requirements: a typed tree of the revision constraints plus per-requirement
/// origin strings (revision path, digest, pointer) absent from the raw constraint.
const MATERIALIZE_FACTOR: u64 = 16;
const MATERIALIZE_PER_CONSTRAINT: u64 = 1024;

struct Reader<'a, F> {
    root: PathBuf,
    limits: &'a ReadLimits,
    read: F,
    started: Instant,
    admitted: u64,
    records: Vec<Artifact>,
    seen: BTreeSet<PathBuf>,
}
impl<F: FnMut(&Artifact, u64) -> ModelResult<Vec<u8>>> Reader<'_, F> {
    fn checkpoint(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(fail(
                "model_export_cancelled",
                "Export metadata read cancelled",
                130,
            ));
        }
        if self.started.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget());
        }
        Ok(())
    }
    fn remaining_ms(&self) -> ModelResult<u64> {
        self.checkpoint()?;
        let used = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match self.limits.max_elapsed_ms.saturating_sub(used) {
            0 => Err(budget()),
            left => Ok(left),
        }
    }
    fn available(&self) -> u64 {
        self.limits.max_admitted_bytes.saturating_sub(self.admitted)
    }
    /// Admissions are held until this read completes (root's conservative policy).
    fn admit(&mut self, bytes: u64) -> ModelResult<()> {
        let total = self.admitted.checked_add(bytes).ok_or_else(budget)?;
        if total > self.limits.max_admitted_bytes {
            return Err(budget());
        }
        self.admitted = total;
        Ok(())
    }
    /// Read one hash-bound member with at most `max` bytes, charging `scale` times its
    /// length (TREE_FACTOR for JSON to be parsed, 1 for raw membership blobs).
    fn read_scaled(&mut self, item: &Artifact, max: u64, scale: u64) -> ModelResult<Vec<u8>> {
        self.checkpoint()?;
        let absolute = resolve_member(&self.root, item)?;
        let cap = self
            .limits
            .max_document_bytes
            .min(self.available() / scale)
            .min(max);
        if cap == 0 {
            return Err(budget());
        }
        let raw = (self.read)(&absolute, cap)?;
        if raw.len() as u64 > cap {
            return Err(budget());
        }
        self.admit((raw.len() as u64).checked_mul(scale).ok_or_else(budget)?)?;
        if evidence::digest_bytes(&raw) != item.sha256 {
            return Err(changed(format!(
                "{} changed while reading",
                item.path.display()
            )));
        }
        if self.seen.insert(absolute.path.clone()) {
            self.records.push(absolute);
        }
        self.checkpoint()?;
        Ok(raw)
    }
    fn bytes(&mut self, item: &Artifact) -> ModelResult<Vec<u8>> {
        self.read_scaled(item, u64::MAX, TREE_FACTOR)
    }
    fn json<T: serde::de::DeserializeOwned>(&mut self, item: &Artifact) -> ModelResult<T> {
        let raw = self.bytes(item)?;
        let parsed = serde_json::from_slice(&raw)
            .map_err(|e| invalid(format!("{}: {e}", item.path.display())))?;
        self.checkpoint()?;
        Ok(parsed)
    }
}

/// No parent traversal, alternate roots or symlink components enter an export.
/// Returns the LOGICAL identity (`root` + relative path), which is what hashes, records
/// and the caller's archived-mapping callback use. Only the stored member is inspected, at
/// its resolver-physical location: unscoped (physical == logical) every component under the
/// root must be a real directory/file; in an archived replay the mapped physical member must
/// be a regular non-symlink file, and the original document directory is never consulted.
/// Hashing still belongs to the caller's bounded reader/geometry verifier.
pub fn resolve_member(root: &Path, item: &Artifact) -> ModelResult<Artifact> {
    if !valid_digest(&item.sha256)
        || item.path.as_os_str().is_empty()
        || item.path.as_os_str().len() > 4096
    {
        return Err(invalid("Invalid relative export artifact"));
    }
    let mut logical = root.to_path_buf();
    for component in item.path.components() {
        let Component::Normal(name) = component else {
            return Err(invalid(
                "Export artifacts must be document-root-relative normal paths",
            ));
        };
        logical.push(name);
    }
    let physical =
        resolver::physical(&logical).map_err(|e| invalid(format!("{}: {e}", logical.display())))?;
    if physical == logical {
        let mut path = root.to_path_buf();
        let mut components = item.path.components().peekable();
        while let Some(component) = components.next() {
            path.push(component.as_os_str());
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
            if meta.file_type().is_symlink()
                || if components.peek().is_some() {
                    !meta.is_dir()
                } else {
                    !meta.is_file()
                }
            {
                return Err(invalid(
                    "Export artifact contains a symlink or non-regular member",
                ));
            }
        }
    } else {
        let meta = fs::symlink_metadata(&physical)
            .map_err(|e| invalid(format!("{}: {e}", physical.display())))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(invalid(
                "Archived export member is a symlink or non-regular file",
            ));
        }
    }
    Ok(Artifact {
        path: logical,
        sha256: item.sha256.clone(),
    })
}

fn expected_path(item: &Artifact, expected: &Path) -> ModelResult<()> {
    if item.path != expected {
        return Err(changed(format!(
            "Expected exact member {}",
            expected.display()
        )));
    }
    Ok(())
}

fn clear_report(value: &Value, triangles: u64) -> ModelResult<()> {
    let checks = &value["checks"];
    if checks["schema"] != "3dp/model-check/1"
        || checks["scope"] != "world"
        || checks["verdict"] != "clear"
        || checks["all_clear"] != true
        || checks["inventory"]["triangles"].as_u64() != Some(triangles)
    {
        return Err(fail(
            "model_export_unclean",
            "Export does not contain a complete clear world-geometry check",
            1,
        ));
    }
    const NAMES: [&str; 8] = [
        "degenerate_faces",
        "duplicate_faces",
        "boundary_edges",
        "nonmanifold_edges",
        "nonmanifold_vertices",
        "winding_coherence",
        "shell_orientation",
        "intersections",
    ];
    let sections = checks["checks"]
        .as_array()
        .ok_or_else(|| invalid("Check sections missing"))?;
    if sections.len() != NAMES.len() {
        return Err(invalid("Check section inventory changed"));
    }
    for name in NAMES {
        let matches: Vec<_> = sections.iter().filter(|s| s["check"] == name).collect();
        if matches.len() != 1 {
            return Err(invalid("Duplicate or missing geometric check"));
        }
        let section = matches[0];
        if section["status"] != "completed"
            || section["findings"].as_u64() != Some(0)
            || section["inconclusive"].as_u64() != Some(0)
            || section["covered"].as_u64() != Some(triangles)
            || section["total"].as_u64() != Some(triangles)
        {
            return Err(fail(
                "model_export_unclean",
                format!("Export check {name} is failed, incomplete or inconclusive"),
                1,
            ));
        }
    }
    Ok(())
}

fn format_name(format: CodecFormat) -> &'static str {
    match format {
        CodecFormat::BinaryStl => "stl",
        CodecFormat::Plain3mf => "3mf",
    }
}

/// The retained request, typed with the exporter's own serde defaults. The check reports do
/// not record the intersection scope, so the request must prove both scopes.
fn check_request(request: &ExportRequest, record: &ExportRecord) -> ModelResult<()> {
    if request.schema != "3dp/model-export-request/1"
        || request.model != record.model
        || format_name(request.format) != record.format
    {
        return Err(changed(
            "Export request differs from the recorded source or format",
        ));
    }
    let check = &request.limits.check;
    if check.scope != ShellScope::World
        || check
            .intersections
            .as_ref()
            .is_none_or(|i| i.scope != IntersectionScope::AllObjects)
    {
        return Err(fail(
            "model_export_unclean",
            "Retained request did not require world shells and all-object intersections",
            1,
        ));
    }
    Ok(())
}

/// `record.requirements` must be exactly the revision-local constraints materialized by
/// `intent::materialize_constraints` plus the retained request's `additional_requirements`:
/// unique IDs, equal count, element-for-element equality. The producer cannot add, drop or
/// alter a requirement. Full intent (source bytes, pointers, carry) is reverified by root's
/// manufacturing adapter.
fn check_requirements<F: FnMut(&Artifact, u64) -> ModelResult<Vec<u8>>>(
    reader: &mut Reader<'_, F>,
    record: &ExportRecord,
    request: &ExportRequest,
    revision: &RevisionRecord,
    revision_bytes: u64,
) -> ModelResult<()> {
    let constraints = revision.features.iter().try_fold(0_u64, |n, f| {
        n.checked_add(f.constraints.len() as u64).ok_or_else(budget)
    })?;
    let features_bytes = (revision.features.len() as u64)
        .checked_mul(size_of::<FeatureIntent<'_>>() as u64)
        .ok_or_else(budget)?;
    let estimate = revision_bytes
        .checked_mul(MATERIALIZE_FACTOR)
        .and_then(|n| n.checked_add(constraints.checked_mul(MATERIALIZE_PER_CONSTRAINT)?))
        .and_then(|n| n.checked_add(features_bytes))
        .ok_or_else(budget)?;
    reader.admit(estimate)?;
    let mut features = Vec::new();
    features
        .try_reserve_exact(revision.features.len())
        .map_err(|_| budget())?;
    features.extend(revision.features.iter().map(|f| FeatureIntent {
        id: &f.id,
        protect: f.protect,
        constraints: &f.constraints,
        source_bindings: &f.source_bindings,
    }));
    let mut limits = request.limits.intent.clone();
    limits.max_elapsed_ms = limits.max_elapsed_ms.min(reader.remaining_ms()?);
    limits.max_admitted_bytes = limits.max_admitted_bytes.min(estimate);
    limits.cancellation = reader.limits.cancellation.clone();
    // Document-root-relative identity, as the materializer records it in each origin.
    let revision_artifact = Artifact {
        path: PathBuf::from(format!("revisions/{}/record.json", record.model.revision)),
        sha256: record.model.revision_sha256.clone(),
    };
    let materialized = intent::materialize_constraints(&revision_artifact, &features, &limits)?;
    drop(features);
    let mut expected: BTreeMap<&str, &Requirement> = BTreeMap::new();
    for (i, requirement) in materialized
        .iter()
        .chain(&request.additional_requirements)
        .enumerate()
    {
        if i % 1024 == 0 {
            reader.checkpoint()?;
        }
        if expected
            .insert(requirement.id.as_str(), requirement)
            .is_some()
        {
            return Err(invalid(format!(
                "Requirement ID {} is both materialized and requested, or repeated",
                requirement.id
            )));
        }
    }
    let mut seen = BTreeSet::new();
    for (i, requirement) in record.requirements.iter().enumerate() {
        if i % 1024 == 0 {
            reader.checkpoint()?;
        }
        if !seen.insert(requirement.id.as_str())
            || expected.get(requirement.id.as_str()) != Some(&requirement)
        {
            return Err(fail(
                "intent_lost",
                format!(
                    "Recorded requirement {} is repeated, invented or altered",
                    requirement.id
                ),
                1,
            ));
        }
    }
    if seen.len() != expected.len() {
        return Err(fail(
            "intent_lost",
            format!(
                "Record carries {} of {} materialized and requested requirements",
                seen.len(),
                expected.len()
            ),
            1,
        ));
    }
    Ok(())
}

/// `record_artifact` is relative to the canonical model root. `read` must enforce
/// the supplied cap before allocating and account reads in the outer operation.
pub fn read_export<F: FnMut(&Artifact, u64) -> ModelResult<Vec<u8>>>(
    document: &Path,
    record_artifact: &Artifact,
    limits: &ReadLimits,
    read: F,
) -> ModelResult<BoundExport> {
    if limits.max_document_bytes == 0
        || limits.max_admitted_bytes == 0
        || limits.max_elapsed_ms == 0
    {
        return Err(invalid("Export metadata limits must be positive"));
    }
    // This internal reader receives the canonical absolute document identity.
    // In archive scope, workspace_identity keeps that exact frozen spelling and
    // every member must resolve through the source inventory, even if originals exist.
    let root = resolver::workspace_identity(document).map_err(|e| invalid(e.to_string()))?;
    if root != document {
        return Err(invalid(
            "Model root must be its canonical absolute directory identity",
        ));
    }
    let parts: Vec<_> = record_artifact.path.iter().collect();
    if parts.len() != 3 || parts[0] != "exports" || parts[2] != "record.json" {
        return Err(invalid("Expected exports/eNNNN/record.json"));
    }
    let name = parts[1]
        .to_str()
        .ok_or_else(|| invalid("Export number must be ASCII"))?;
    let digits = name
        .strip_prefix('e')
        .filter(|s| s.len() >= 4 && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| invalid("Invalid export number"))?;
    if digits.parse::<u64>().ok().is_none_or(|n| n == 0) {
        return Err(invalid("Invalid export number"));
    }
    let base = record_artifact
        .path
        .parent()
        .ok_or_else(|| invalid("Export parent missing"))?;
    let mut reader = Reader {
        root,
        limits,
        read,
        started: Instant::now(),
        admitted: 0,
        records: Vec::new(),
        seen: BTreeSet::new(),
    };
    let record: ExportRecord = reader.json(record_artifact)?;
    if record.schema != EXPORT_SCHEMA
        || !valid_revision(&record.model.revision)
        || !valid_digest(&record.model.revision_sha256)
        || !valid_digest(&record.geometry_sha256)
        || !valid_digest(&record.implementation_sha256)
        || record.triangles == 0
        || record.manufacturing_checks != "unchecked"
        || record.bounds_mm.iter().flatten().any(|v| !v.is_finite())
        || (0..3).any(|axis| record.bounds_mm[0][axis] > record.bounds_mm[1][axis])
    {
        return Err(invalid("Invalid checked export record"));
    }
    let mesh_name = match record.format.as_str() {
        "stl" => "model.stl",
        "3mf" => "model.3mf",
        _ => return Err(invalid("Unsupported model export format")),
    };
    for (item, name) in [
        (&record.mesh, mesh_name),
        (&record.request, "request.json"),
        (&record.source_check, "source-check.json"),
        (&record.reopened_check, "reopened-check.json"),
        (&record.feature_map, "feature-map.json"),
    ] {
        expected_path(item, &base.join(name))?;
    }
    expected_path(
        &record.source_revision,
        &PathBuf::from(format!("revisions/{}/record.json", record.model.revision)),
    )?;
    if record.source_revision.sha256 != record.model.revision_sha256 {
        return Err(changed("Revision digest differs from model binding"));
    }
    let revision_bytes = reader.bytes(&record.source_revision)?;
    let revision: RevisionRecord =
        serde_json::from_slice(&revision_bytes).map_err(|e| invalid(e.to_string()))?;
    if revision.document_id != record.model.document_id
        || revision.revision != record.model.revision
    {
        return Err(changed("Export belongs to another model revision"));
    }
    let request: ExportRequest = reader.json(&record.request)?;
    check_request(&request, &record)?;
    check_requirements(
        &mut reader,
        &record,
        &request,
        &revision,
        revision_bytes.len() as u64,
    )?;
    let source_check: Value = reader.json(&record.source_check)?;
    if serde_json::from_value::<crate::modeller::observation::ModelBinding>(
        source_check["model"].clone(),
    )
    .ok()
    .as_ref()
        != Some(&record.model)
        || source_check["implementation_sha256"] != record.implementation_sha256
    {
        return Err(changed(
            "Source check belongs to another revision or implementation",
        ));
    }
    clear_report(&source_check, record.triangles)?;
    drop(source_check);
    let reopened_check: Value = reader.json(&record.reopened_check)?;
    if serde_json::from_value::<Artifact>(reopened_check["mesh"].clone())
        .ok()
        .as_ref()
        != Some(&record.mesh)
        || reopened_check["implementation_sha256"] != record.implementation_sha256
    {
        return Err(changed(
            "Reopened check belongs to another export or implementation",
        ));
    }
    clear_report(&reopened_check, record.triangles)?;
    drop(reopened_check);
    let absolute_mesh = resolve_member(&reader.root, &record.mesh)?;
    let mesh_bytes = resolver::metadata(&absolute_mesh.path)
        .map_err(|e| invalid(e.to_string()))?
        .len();
    if record.codec["format"] != record.format
        || record.codec["frame"] != "world_mm_z_up"
        || record.codec["triangle_count"].as_u64() != Some(record.triangles)
        || record.codec["bytes_written"].as_u64() != Some(mesh_bytes)
        || record.codec["geometry_sha256"] != record.geometry_sha256
    {
        return Err(changed("Codec identity differs from checked export"));
    }

    // Feature map: one raw read (TREE_FACTOR covers the returned Value tree), plus an explicit
    // TYPED_MAP_FACTOR admission for the simultaneous typed copy.
    let map_raw = reader.bytes(&record.feature_map)?;
    reader.admit(
        (map_raw.len() as u64)
            .checked_mul(TYPED_MAP_FACTOR)
            .ok_or_else(budget)?,
    )?;
    let feature_map: FeatureMap = serde_json::from_slice(&map_raw)
        .map_err(|e| changed(format!("feature-map.json is not the typed map: {e}")))?;
    let feature_map_value: Value =
        serde_json::from_slice(&map_raw).map_err(|e| invalid(e.to_string()))?;
    drop(map_raw);
    let identity = ExportIdentity {
        format: record.format.clone(),
        sha256: record.mesh.sha256.clone(),
        byte_length: mesh_bytes,
        triangles: record.triangles,
    };
    // Proof working memory is reserved in the reader first; its elapsed time and
    // cancellation are the reader's; its own reads go through the same capped reader.
    let mut proof_limits: FeatureMapLimits = request.limits.feature_map.clone();
    proof_limits.max_bytes = proof_limits.max_bytes.min(reader.available());
    proof_limits.max_manifest_bytes = proof_limits
        .max_manifest_bytes
        .min(limits.max_document_bytes);
    proof_limits.max_elapsed_ms = proof_limits.max_elapsed_ms.min(reader.remaining_ms()?);
    proof_limits.cancellation = limits.cancellation.clone();
    reader.admit(proof_limits.max_bytes)?;
    let feature_map_proof = {
        let mut proof_read = |path: &str, sha256: &str, max: u64| -> ModelResult<Vec<u8>> {
            let item = Artifact {
                path: PathBuf::from(path),
                sha256: sha256.to_owned(),
            };
            // Membership blobs are raw tuples, not parsed trees.
            let scale = if path.starts_with("blobs/") {
                1
            } else {
                TREE_FACTOR
            };
            reader.read_scaled(&item, max, scale)
        };
        feature_map::prove_feature_map_sources(
            &feature_map,
            &revision,
            &record.model,
            &identity,
            &mut proof_read,
            &proof_limits,
        )?
    };
    // Retained semantics: a protected feature, or any feature named by a recorded
    // requirement, cannot be handed off with unresolved export membership.
    for (i, mapped) in feature_map.features.iter().enumerate() {
        if i % 1024 == 0 {
            reader.checkpoint()?;
        }
        if matches!(mapped.mapping, ExportMapping::Unresolved { .. })
            && (mapped.protect
                || record
                    .requirements
                    .iter()
                    .any(|r| r.feature_ids.contains(&mapped.feature_id)))
        {
            return Err(fail(
                "intent_lost",
                format!(
                    "Protected or required feature {} has unresolved export membership",
                    mapped.feature_id
                ),
                1,
            ));
        }
    }
    crate::modeller::intent_store::validate_inventory_shape(
        &revision.intent_sources,
        &crate::modeller::intent::IntentLimits::default(),
    )?;
    let mut intent_bytes = Vec::new();
    for source in &revision.intent_sources {
        reader.checkpoint()?;
        if !source.artifact.path.starts_with("intent") {
            return Err(invalid("Intent source outside immutable intent directory"));
        }
        intent_bytes.push(reader.bytes(&source.artifact)?);
    }
    if reader.seen.insert(absolute_mesh.path.clone()) {
        reader.records.push(absolute_mesh);
    }
    reader.checkpoint()?;
    Ok(BoundExport {
        record,
        revision,
        revision_bytes,
        feature_map,
        feature_map_value,
        feature_map_proof,
        intent_bytes,
        records: reader.records,
        peak_admitted_bytes: reader.admitted,
    })
}

#[cfg(test)]
mod tests {
    use super::super::feature_map::tests::{asset, document_fixture, export_hash, set};
    use super::*;
    use crate::manufacturing::{AcceptanceStage, Criterion, RequirementClass, RequirementOrigin};
    use serde_json::json;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("3dp-export-read-tests"));
            let root = base.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    fn write(root: &Path, rel: &str, bytes: &[u8]) -> Artifact {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        Artifact {
            path: PathBuf::from(rel),
            sha256: evidence::digest_bytes(bytes),
        }
    }
    fn clear(triangles: u64) -> Value {
        let names = [
            "degenerate_faces",
            "duplicate_faces",
            "boundary_edges",
            "nonmanifold_edges",
            "nonmanifold_vertices",
            "winding_coherence",
            "shell_orientation",
            "intersections",
        ];
        json!({"schema":"3dp/model-check/1","scope":"world","verdict":"clear","all_clear":true,
            "inventory":{"triangles":triangles},
            "checks": names.iter().map(|n| json!({"check":n,"status":"completed","findings":0,
                "inconclusive":0,"covered":triangles,"total":triangles})).collect::<Vec<_>>()})
    }
    fn external(id: &str) -> Requirement {
        Requirement {
            id: id.into(),
            purpose: "Fit the lid".into(),
            class: RequirementClass::HardGeometry,
            feature_ids: vec!["f0001".into()],
            stage: AcceptanceStage::Design,
            criterion: Criterion::NominalDimension { nominal_mm: 10.0 },
            evidence_method: "caliper".into(),
            origin: RequirementOrigin {
                document: Artifact {
                    path: PathBuf::from(format!("intent/{}.json", "b".repeat(64))),
                    sha256: "b".repeat(64),
                },
                pointer: "/interfaces/0".into(),
                conversation: "print-thread-7".into(),
            },
            qualification: None,
        }
    }

    /// A CONTROLLED reader-binding fixture, not a checked export: the revision, selection,
    /// blob and requirement bytes are real and hash-bound, but the mesh is zero bytes and the
    /// clear check reports are fabricated. It exercises the reader's bindings and source
    /// proof only; the real exporter and codec are exercised by Sol1/Sol2 tests.
    struct Publish<'a> {
        third_constraint: bool,
        selections: &'a [&'a [(usize, usize, usize)]],
        request_limits: Option<Value>,
        additional: Vec<Requirement>,
        edit_requirements: &'a dyn Fn(&mut Vec<Requirement>),
        edit_map: &'a dyn Fn(&mut FeatureMap),
        edit_codec: &'a dyn Fn(&mut Value),
    }
    impl Default for Publish<'_> {
        fn default() -> Self {
            Self {
                third_constraint: false,
                selections: &[&[(0, 0, 1), (0, 0, 2), (1, 0, 0), (1, 0, 3), (2, 1, 1)]],
                request_limits: None,
                additional: vec![],
                edit_requirements: &|_| {},
                edit_map: &|_| {},
                edit_codec: &|_| {},
            }
        }
    }
    fn publish(root: &Path, p: &Publish) -> Artifact {
        let mesh_bytes = vec![0u8; 84 + 10 * 50];
        let mesh = write(root, "exports/e0001/model.stl", &mesh_bytes);
        let identity = ExportIdentity {
            format: "stl".into(),
            sha256: mesh.sha256.clone(),
            byte_length: mesh_bytes.len() as u64,
            triangles: 10,
        };
        let fx = document_fixture(false, p.third_constraint, p.selections, &identity);
        for (path, bytes) in &fx.store {
            write(root, path, bytes);
        }
        let mut map = fx.map.clone();
        (p.edit_map)(&mut map);
        let feature_map = write(
            root,
            "exports/e0001/feature-map.json",
            &serde_json::to_vec(&map).unwrap(),
        );
        let mut request = json!({"schema":"3dp/model-export-request/1","model":fx.model,
            "format":"stl","attribute_loss":"allow_reported","max_stl_position_error_mm":0.001,
            "additional_requirements":p.additional});
        if let Some(limits) = &p.request_limits {
            request["limits"] = limits.clone();
        }
        let request = write(
            root,
            "exports/e0001/request.json",
            &serde_json::to_vec(&request).unwrap(),
        );
        let implementation = "1".repeat(64);
        let source_check = write(
            root,
            "exports/e0001/source-check.json",
            &serde_json::to_vec(&json!({"model":fx.model,
                "implementation_sha256":implementation,"checks":clear(10)}))
            .unwrap(),
        );
        let reopened_check = write(
            root,
            "exports/e0001/reopened-check.json",
            &serde_json::to_vec(&json!({"mesh":mesh,
                "implementation_sha256":implementation,"checks":clear(10)}))
            .unwrap(),
        );
        let revision_artifact = Artifact {
            path: PathBuf::from("revisions/r0002/record.json"),
            sha256: fx.model.revision_sha256.clone(),
        };
        let features: Vec<FeatureIntent> = fx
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
        let mut requirements = intent::materialize_constraints(
            &revision_artifact,
            &features,
            &intent::IntentLimits::default(),
        )
        .unwrap();
        requirements.extend(p.additional.iter().cloned());
        (p.edit_requirements)(&mut requirements);
        let mut codec = json!({"format":"stl","frame":"world_mm_z_up","triangle_count":10,
            "bytes_written":mesh_bytes.len(),"geometry_sha256":"2".repeat(64)});
        (p.edit_codec)(&mut codec);
        let record = ExportRecord {
            schema: EXPORT_SCHEMA.into(),
            model: fx.model.clone(),
            source_revision: revision_artifact,
            request,
            mesh,
            format: "stl".into(),
            triangles: 10,
            geometry_sha256: "2".repeat(64),
            bounds_mm: [[-11.0, 0.0, 0.0], [11.0, 1.0, 0.0]],
            source_check,
            reopened_check,
            feature_map,
            codec,
            intent_audit: json!({}),
            requirements,
            implementation_sha256: implementation,
            resource: json!({}),
            manufacturing_checks: "unchecked".into(),
        };
        write(
            root,
            "exports/e0001/record.json",
            &serde_json::to_vec(&record).unwrap(),
        )
    }
    fn limits() -> ReadLimits {
        ReadLimits {
            max_document_bytes: 16 * 1024 * 1024,
            max_admitted_bytes: 8 * 1024 * 1024 * 1024,
            max_elapsed_ms: 60_000,
            cancellation: None,
        }
    }
    fn read(root: &Path, record: &Artifact, limits: &ReadLimits) -> ModelResult<BoundExport> {
        read_export(root, record, limits, |item: &Artifact, cap: u64| {
            let bytes = fs::read(&item.path).map_err(|e| invalid(e.to_string()))?;
            if bytes.len() as u64 > cap {
                return Err(budget());
            }
            Ok(bytes)
        })
    }
    fn code(result: ModelResult<BoundExport>) -> (String, i32) {
        let e = result.err().expect("expected a refusal");
        (e.code, e.exit_code)
    }
    const UNION: &[&[(usize, usize, usize)]] = &[
        &[(0, 0, 1), (0, 0, 2), (1, 0, 0)],
        &[(1, 0, 0), (1, 0, 3), (2, 1, 1)],
    ];

    #[test]
    fn controlled_record_reads_with_source_proven_typed_map_and_exact_requirements() {
        let dir = Dir::new();
        let record = publish(
            &dir.0,
            &Publish {
                selections: UNION,
                additional: vec![external("external-fit")],
                ..Default::default()
            },
        );
        let bound = read(&dir.0, &record, &limits()).unwrap();
        let proof = &bound.feature_map_proof;
        assert_eq!(
            (
                proof.carried_proven,
                proof.selections_proven,
                proof.selection_records_read
            ),
            (1, 1, 2)
        );
        assert_eq!(
            (proof.source_revisions_proven, proof.faces_compared),
            (1, 9)
        );
        assert_eq!(bound.feature_map_value["schema"], bound.feature_map.schema);
        assert_eq!(bound.record.requirements.len(), 2); // keep-opening + external-fit
        for member in [
            "selections/s0001.json",
            "selections/s0002.json",
            "revisions/r0001/record.json",
        ] {
            assert!(
                bound.records.iter().any(|a| a.path.ends_with(member)),
                "{member} not bound"
            );
        }
        assert!(bound.peak_admitted_bytes > 0);
    }

    /// Sol2's finding: runs and digests internally consistent, naming the wrong faces.
    #[test]
    fn self_consistent_map_naming_other_faces_is_refused() {
        let dir = Dir::new();
        let wrong = [(0, 0, 0), (0, 0, 2), (1, 0, 0), (1, 0, 3), (2, 1, 1)];
        let edit = move |map: &mut FeatureMap| {
            if let ExportMapping::Direct {
                runs,
                export_face_set_sha256,
                model_face_set_sha256,
                ..
            } = &mut map.features[0].mapping
            {
                *runs = vec![[0, 1], [2, 3], [4, 5], [7, 8], [9, 10]];
                *export_face_set_sha256 = export_hash(&[0, 2, 4, 7, 9]);
                *model_face_set_sha256 = set(&asset(), &wrong).membership_sha256();
            }
        };
        let record = publish(
            &dir.0,
            &Publish {
                selections: UNION,
                edit_map: &edit,
                ..Default::default()
            },
        );
        assert_eq!(
            code(read(&dir.0, &record, &limits())),
            ("feature_map_mismatch".into(), 5)
        );
    }

    #[test]
    fn retained_request_must_require_world_and_all_object_intersections() {
        for limits_value in [
            json!({"check": {"scope": "per_object"}}),
            json!({"check": {"scope": "world", "intersections": {"scope": "within_objects"}}}),
            json!({"check": {"scope": "world", "intersections": null}}),
        ] {
            let dir = Dir::new();
            let record = publish(
                &dir.0,
                &Publish {
                    request_limits: Some(limits_value.clone()),
                    ..Default::default()
                },
            );
            assert_eq!(
                code(read(&dir.0, &record, &limits())),
                ("model_export_unclean".into(), 1),
                "{limits_value}"
            );
        }
    }

    #[test]
    fn record_requirements_equal_materialized_plus_requested_exactly() {
        let invent = |r: &mut Vec<Requirement>| r.push(external("invented"));
        let alter = |r: &mut Vec<Requirement>| r[0].purpose = "weaker".into();
        let drop_first = |r: &mut Vec<Requirement>| {
            r.remove(0);
        };
        let repeat = |r: &mut Vec<Requirement>| r.push(r[0].clone());
        let cases: [(&str, &dyn Fn(&mut Vec<Requirement>)); 4] = [
            ("invented", &invent),
            ("altered", &alter),
            ("dropped", &drop_first),
            ("repeated", &repeat),
        ];
        for (why, edit) in cases {
            let dir = Dir::new();
            let record = publish(
                &dir.0,
                &Publish {
                    edit_requirements: edit,
                    ..Default::default()
                },
            );
            assert_eq!(
                code(read(&dir.0, &record, &limits())),
                ("intent_lost".into(), 1),
                "{why}"
            );
        }
        // A requested addition that duplicates a materialized ID is refused as input.
        let dir = Dir::new();
        let record = publish(
            &dir.0,
            &Publish {
                additional: vec![external("keep-opening")],
                ..Default::default()
            },
        );
        assert_eq!(
            code(read(&dir.0, &record, &limits())),
            ("model_export_invalid".into(), 2)
        );
    }

    #[test]
    fn required_feature_with_unresolved_membership_is_intent_lost() {
        let dir = Dir::new();
        let record = publish(
            &dir.0,
            &Publish {
                third_constraint: true,
                ..Default::default()
            },
        );
        let e = read(&dir.0, &record, &limits()).err().unwrap();
        assert_eq!((e.code.as_str(), e.exit_code), ("intent_lost", 1));
        assert!(e.message.contains("f0003"), "{}", e.message);
    }

    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    /// The archived-replay callback: it reads only through the scoped resolver mapping.
    fn replay_read(item: &Artifact, cap: u64) -> ModelResult<Vec<u8>> {
        let bytes = resolver::read(&item.path).map_err(|e| invalid(e.to_string()))?;
        if bytes.len() as u64 > cap {
            return Err(budget());
        }
        Ok(bytes)
    }

    /// Controlled binding fixture under FSlicer's replay resolver: every stored member is
    /// archived under an unrelated physical name and the original document is moved away.
    /// This proves reader identity/inventory binding only; no geometry replay is claimed.
    #[test]
    fn archived_replay_binds_the_complete_read_inventory_without_the_original_document() {
        let dir = Dir::new();
        let original = dir.0.join("model");
        fs::create_dir(&original).unwrap();
        let record = publish(&original, &Publish::default());
        let logical_root = fs::canonicalize(&original).unwrap();
        let archive = dir.0.join("archive");
        fs::create_dir(&archive).unwrap();
        let mut members = Vec::new();
        files(&logical_root, &mut members);
        let mut mapping = std::collections::BTreeMap::new();
        for (i, path) in members.iter().enumerate() {
            let physical = archive.join(format!("member-{i}"));
            fs::copy(path, &physical).unwrap();
            mapping.insert(
                path.clone(),
                resolver::ReadBinding {
                    identity: path.clone(),
                    physical,
                },
            );
        }
        let moved = dir.0.join("moved-away");
        fs::rename(&logical_root, &moved).unwrap();

        let bound = resolver::with_sources(mapping.clone(), || {
            read_export(&logical_root, &record, &limits(), replay_read)
        })
        .unwrap()
        .unwrap();
        let read: BTreeSet<PathBuf> = bound.records.iter().map(|a| a.path.clone()).collect();
        let archived: BTreeSet<PathBuf> = mapping.keys().cloned().collect();
        assert_eq!(
            read, archived,
            "every archived member bound, and nothing else"
        );
        assert_eq!(bound.records.len(), archived.len());
        assert!(
            bound
                .records
                .iter()
                .all(|a| a.path.starts_with(&logical_root))
        );
        assert_eq!(bound.feature_map_proof.faces_compared, 9);

        // Unscoped, the moved-away original cannot be read at all.
        assert!(read_export(&logical_root, &record, &limits(), replay_read).is_err());

        // Fail closed: with the original restored on disk, a member missing from the archive
        // mapping is still refused rather than read from the original.
        fs::rename(&moved, &logical_root).unwrap();
        let mut partial = mapping.clone();
        partial.remove(&logical_root.join("selections/s0001.json"));
        let refused = resolver::with_sources(partial, || {
            read_export(&logical_root, &record, &limits(), replay_read)
        })
        .unwrap();
        assert!(refused.is_err());
    }

    #[test]
    fn codec_identity_must_declare_the_world_mm_z_up_frame() {
        for edit in [
            &(|c: &mut Value| c["frame"] = json!("source_local")) as &dyn Fn(&mut Value),
            &|c: &mut Value| {
                c.as_object_mut().unwrap().remove("frame");
            },
        ] {
            let dir = Dir::new();
            let record = publish(
                &dir.0,
                &Publish {
                    edit_codec: edit,
                    ..Default::default()
                },
            );
            assert_eq!(
                code(read(&dir.0, &record, &limits())),
                ("model_artifact_changed".into(), 5)
            );
        }
    }

    #[test]
    fn tampered_source_membership_and_small_budgets_refuse() {
        let dir = Dir::new();
        let record = publish(&dir.0, &Publish::default());
        let blob = fs::read_dir(dir.0.join("blobs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut bytes = fs::read(&blob).unwrap();
        bytes[0] ^= 1;
        fs::write(&blob, bytes).unwrap();
        assert_eq!(code(read(&dir.0, &record, &limits())).1, 5);

        let dir = Dir::new();
        let record = publish(&dir.0, &Publish::default());
        let tight = ReadLimits {
            max_admitted_bytes: 64 * 1024,
            ..limits()
        };
        assert_eq!(
            code(read(&dir.0, &record, &tight)).0,
            "model_export_budget_exceeded"
        );
        let cancelled = ReadLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..limits()
        };
        assert_eq!(code(read(&dir.0, &record, &cancelled)).1, 130);
    }
}
