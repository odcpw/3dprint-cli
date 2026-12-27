//! FS01: freeze manufacturing intent against existing workspaces. This module
//! never rewrites geometry, generates toolpaths, selects a print, or dispatches.
mod adapters;
mod canonical_stream;
pub(crate) use canonical_stream::canonical_hash_bounded;
mod geometry_input;
mod model;
mod semantics;
mod types;
mod validate;
pub(crate) mod validation_reads;
pub use types::*;

use crate::evidence::{self, Artifact, JobLock};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use validate::{validate_request, validate_transform};

/// JSON documents (requests, plans, records) stay bounded at 16 MiB.
const MAX_DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;
/// Geometry members (a 3MF model part) get the same 512 MiB bound as an STL
/// input, subject to the request's declared `max_input_bytes`.
pub(super) const MAX_GEOMETRY_BYTES: u64 = 512 * 1024 * 1024;

struct DocumentBudget {
    remaining: u64,
    per_document: u64,
    memory_bytes: u64,
    wall_time_seconds: u64,
    started: std::time::Instant,
    seen: BTreeSet<PathBuf>,
}
impl DocumentBudget {
    fn new(resources: &ResourceBudget) -> Self {
        Self {
            remaining: resources.max_input_bytes,
            memory_bytes: resources.memory_bytes,
            wall_time_seconds: resources.wall_time_seconds,
            started: std::time::Instant::now(),
            per_document: resources
                .max_input_bytes
                .min(resources.memory_bytes)
                .min(MAX_DOCUMENT_BYTES),
            seen: BTreeSet::new(),
        }
    }
    fn remaining_ms(&self) -> Result<u64, ManufacturingFailure> {
        let remaining = std::time::Duration::from_secs(self.wall_time_seconds)
            .checked_sub(self.started.elapsed())
            .and_then(|value| u64::try_from(value.as_millis()).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| {
                fail(
                    "resource_budget",
                    "Source verification exhausted its declared wall-time budget.",
                    1,
                    "Retain the same sources and provide an explicit sufficient time allowance.",
                )
            })?;
        Ok(remaining)
    }
    fn read(&mut self, item: &Artifact) -> Result<Vec<u8>, ManufacturingFailure> {
        self.remaining_ms()?;
        let size = crate::native_slice::resolver::metadata(&item.path)
            .map_err(io_failure)?
            .len();
        let is_new = !self.seen.contains(&item.path);
        let limit = self
            .per_document
            .min(if is_new { self.remaining } else { u64::MAX });
        if size > limit {
            return Err(fail(
                "resource_budget",
                format!(
                    "{} needs {size} input bytes; available document budget is {limit}.",
                    item.path.display()
                ),
                1,
                "Increase the explicit input/memory budget or use a smaller accepted document.",
            ));
        }
        let bytes = validation_reads::read(&item.path, limit).map_err(|e| {
            if e.kind() == std::io::ErrorKind::OutOfMemory {
                fail(
                    "resource_budget",
                    e.to_string(),
                    1,
                    "Retain the original source and use the declared available validation budget.",
                )
            } else {
                io_failure(e)
            }
        })?;
        if bytes.len() as u64 > limit {
            return Err(fail(
                "resource_budget",
                "Document grew beyond its read budget.",
                1,
                "Retry with stable input bytes.",
            ));
        }
        if evidence::digest_bytes(&bytes) != item.sha256 {
            return Err(fail(
                "stale_source",
                "Document changed while reading.",
                5,
                "Restore the bound bytes and retry.",
            ));
        }
        if is_new {
            self.remaining -= bytes.len() as u64;
            self.seen.insert(item.path.clone());
        }
        self.remaining_ms()?;
        Ok(bytes)
    }
}

#[derive(Deserialize)]
struct BudgetProbe {
    resources: ResourceBudget,
}
#[derive(Deserialize)]
struct FrozenBudgetProbe {
    request: FrozenRequestProbe,
}
#[derive(Deserialize)]
struct FrozenRequestProbe {
    declaration: BudgetProbe,
}
fn probe<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ManufacturingFailure> {
    if crate::native_slice::resolver::metadata(path)
        .map_err(io_failure)?
        .len()
        > MAX_DOCUMENT_BYTES
    {
        return Err(fail(
            "resource_budget",
            "Request/plan exceeds the 16 MiB document limit.",
            1,
            "Store large geometry in separately bound artifacts.",
        ));
    }
    // Ignored fields are skipped by serde, without first allocating a JSON tree.
    serde_json::from_reader(BufReader::new(
        crate::native_slice::resolver::open(path)
            .map_err(io_failure)?
            .take(MAX_DOCUMENT_BYTES + 1),
    ))
    .map_err(|e| {
        fail(
            "invalid_request",
            e.to_string(),
            2,
            "Supply explicit positive resource limits in a JSON request/plan.",
        )
    })
}

#[derive(Debug, Clone)]
pub struct ManufacturingFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub hint: String,
}

fn fail(
    code: &str,
    message: impl Into<String>,
    exit_code: i32,
    hint: &str,
) -> ManufacturingFailure {
    ManufacturingFailure {
        code: code.into(),
        message: message.into(),
        exit_code,
        hint: hint.into(),
    }
}

fn io_failure(error: std::io::Error) -> ManufacturingFailure {
    let (code, exit) = match error.kind() {
        std::io::ErrorKind::AlreadyExists => ("output_exists", 5),
        std::io::ErrorKind::WouldBlock => ("lock_held", 5),
        std::io::ErrorKind::NotFound => ("missing_input", 2),
        _ => ("os_error", 4),
    };
    fail(
        code,
        error.to_string(),
        exit,
        "Inspect the named input/output and retry without overwriting existing evidence.",
    )
}

pub fn canonical_hash<T: Serialize>(value: &T) -> Result<String, ManufacturingFailure> {
    let mut value = serde_json::to_value(value).map_err(|e| {
        fail(
            "invalid_request",
            e.to_string(),
            2,
            "Supply a serializable finite typed request.",
        )
    })?;
    // JSON numeric spelling is not identity: normalize exact integral floats
    // and signed zero, while preserving large integer IDs without f64 rounding.
    fn normalize(value: &mut Value) {
        match value {
            Value::Number(n) if n.is_f64() => {
                let f = n.as_f64().unwrap();
                if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0 {
                    *value = json!(f as i64);
                }
            }
            Value::Array(items) => {
                for item in items {
                    normalize(item);
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    normalize(item);
                }
            }
            _ => {}
        }
    }
    normalize(&mut value);
    Ok(crate::jobs::dependency_key(&value))
}

fn resolve(item: &mut Artifact, base: &Path) -> Result<(), ManufacturingFailure> {
    if item.sha256.len() != 64
        || !item
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(fail(
            "invalid_hash",
            "Artifacts require a lowercase SHA-256.",
            2,
            "Hash the actual source bytes and explicitly bind the resulting digest.",
        ));
    }
    let path = if item.path.is_absolute() {
        item.path.clone()
    } else {
        base.join(&item.path)
    };
    let actual = evidence::artifact(&path).map_err(|e| fail("stale_source", format!("{}: {e}", path.display()), 5,
        "Restore the bound artifact or explicitly revise the request with a new source identity."))?;
    if actual.sha256 != item.sha256 {
        return Err(fail(
            "stale_source",
            format!("SHA-256 changed: {}", path.display()),
            5,
            "Restore the bound bytes or author a new request; do not silently refresh hashes.",
        ));
    }
    *item = actual;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImplementationIdentity {
    pub version: String,
    pub source_sha256: String,
    pub dependency_lock_sha256: String,
}

/// Crate version plus the dependency lock digest. This identity used to
/// digest manufacturing/* and modeller/* source text, so an FModeller edit
/// changed every FS01 plan hash. FrozenPlan::verify never compared it with
/// the running build; it is recorded in the plan for provenance and is now
/// stable across builds of one version and one dependency lock.
fn implementation() -> Result<ImplementationIdentity, ManufacturingFailure> {
    Ok(ImplementationIdentity {
        version: env!("CARGO_PKG_VERSION").into(),
        source_sha256: evidence::implementation_identity("manufacturing"),
        dependency_lock_sha256: evidence::digest_bytes(include_bytes!("../../Cargo.lock")),
    })
}

/// Private fields expose only shared references after freezing. Serialization is
/// reopened through `FrozenPlan::read`, which verifies every generating identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManufacturingRequest {
    workspace: PathBuf,
    declaration: PlanRequest,
    source_binding: SourceBinding,
    mapped_bounds: Vec<FeatureBounds>,
    unresolved: Vec<MappingDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generated_support: Option<crate::native_support::BedPinOrigin>,
}

impl ManufacturingRequest {
    pub fn generated_support(&self) -> Option<&crate::native_support::BedPinOrigin> {
        self.generated_support.as_ref()
    }
    pub fn declaration(&self) -> &PlanRequest {
        &self.declaration
    }
    pub fn source_binding(&self) -> &SourceBinding {
        &self.source_binding
    }
    pub fn mapped_bounds(&self) -> &[FeatureBounds] {
        &self.mapped_bounds
    }
    pub fn unresolved(&self) -> &[MappingDiagnostic] {
        &self.unresolved
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanSpec {
    schema: String,
    request_sha256: String,
    target_sha256: String,
    implementation: ImplementationIdentity,
}

impl PlanSpec {
    pub fn request_sha256(&self) -> &str {
        &self.request_sha256
    }
    pub fn target_sha256(&self) -> &str {
        &self.target_sha256
    }
    pub fn implementation(&self) -> &ImplementationIdentity {
        &self.implementation
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateSpec {
    schema: String,
    plan_sha256: String,
    target_sha256: String,
    /// Initial accepted manufacturing geometry remains independent of target.
    objects: Vec<ManufacturingObject>,
    process: ProfileIdentity,
    slabs: FixedSlabs,
    layer_policy: Option<ProfileLayerPolicy>,
}

impl CandidateSpec {
    pub fn objects(&self) -> &[ManufacturingObject] {
        &self.objects
    }
    pub fn plan_sha256(&self) -> &str {
        &self.plan_sha256
    }
    pub fn target_sha256(&self) -> &str {
        &self.target_sha256
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenPlan {
    schema: String,
    request: ManufacturingRequest,
    request_sha256: String,
    plan: PlanSpec,
    plan_sha256: String,
    candidate: CandidateSpec,
    candidate_sha256: String,
}

impl FrozenPlan {
    pub(crate) fn workspace(&self) -> &Path {
        &self.request.workspace
    }
    pub fn request(&self) -> &ManufacturingRequest {
        &self.request
    }
    pub fn plan(&self) -> &PlanSpec {
        &self.plan
    }
    pub fn candidate(&self) -> &CandidateSpec {
        &self.candidate
    }
    pub fn request_sha256(&self) -> &str {
        &self.request_sha256
    }
    pub fn plan_sha256(&self) -> &str {
        &self.plan_sha256
    }
    pub fn candidate_sha256(&self) -> &str {
        &self.candidate_sha256
    }

    pub fn verify(&self) -> Result<(), ManufacturingFailure> {
        if let Some(origin) = &self.request.generated_support {
            crate::native_support::precheck_origin(origin)?;
        }
        if self.schema != "3dp/manufacturing-plan/1"
            || self.plan.schema != "3dp/plan-spec/1"
            || self.candidate.schema != "3dp/candidate-spec/1"
            || self.request_sha256 != canonical_hash(&self.request)?
            || self.plan.request_sha256 != self.request_sha256
            || self.plan.target_sha256 != canonical_hash(&self.request.declaration.finished_target)?
            || self.plan_sha256 != canonical_hash(&self.plan)?
            || self.candidate.plan_sha256 != self.plan_sha256
            || self.candidate.target_sha256 != self.plan.target_sha256
            || self.candidate.objects != self.request.declaration.objects
            || self.candidate.process != self.request.declaration.process
            || self.candidate.slabs != self.request.declaration.slabs
            || self.candidate.layer_policy != self.request.declaration.layer_policy
            || self.candidate_sha256 != canonical_hash(&self.candidate)?
        {
            return Err(fail(
                "spec_changed",
                "Frozen generating specifications or their identities changed.",
                5,
                "Reopen the original immutable plan or create a new plan; never hash outputs back into their inputs.",
            ));
        }
        if let Some(origin) = &self.request.generated_support {
            crate::native_support::verify_declaration(&self.request.declaration, origin)?;
        }
        verify_artifacts(&serde_json::to_value(&self.request).unwrap())?;
        let mut declaration = self.request.declaration.clone();
        let mut budget = DocumentBudget::new(&declaration.resources);
        let binding = adapters::adapt(
            &self.request.workspace,
            &mut declaration.source,
            &mut budget,
        )?;
        let (bounds, unresolved) = validate_request(
            &self.request.workspace,
            &mut declaration,
            &binding,
            &mut budget,
        )?;
        if declaration != self.request.declaration
            || binding != self.request.source_binding
            || bounds != self.request.mapped_bounds
            || unresolved != self.request.unresolved
        {
            return Err(fail(
                "binding_changed",
                "Frozen source semantics do not match their independently reopened source records.",
                5,
                "Restore the frozen source bindings or create a new plan from explicit current intent.",
            ));
        }
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Self, ManufacturingFailure> {
        let item = evidence::artifact(path).map_err(io_failure)?;
        let limits: FrozenBudgetProbe = probe(path)?;
        let mut budget = DocumentBudget::new(&limits.request.declaration.resources);
        let plan: Self =
            serde_json::from_value(adapters::document(&item, &mut budget)?).map_err(|e| {
                fail(
                    "invalid_plan",
                    e.to_string(),
                    2,
                    "Read a frozen manufacturing-plan/1 document.",
                )
            })?;
        plan.verify()?;
        Ok(plan)
    }

    pub fn publish(&self, path: &Path) -> Result<(), ManufacturingFailure> {
        self.verify()?;
        evidence::write_json(path, &serde_json::to_value(self).unwrap()).map_err(io_failure)
    }
}

/// Terminal products depend on both immutable specs; neither spec has any slot
/// for this result. Failures are retained alongside outputs, never a success bit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateResult {
    schema: String,
    plan_sha256: String,
    candidate_sha256: String,
    outputs: Vec<Artifact>,
    failures: Vec<String>,
}

impl CandidateResult {
    pub fn new(
        plan: &FrozenPlan,
        outputs: Vec<Artifact>,
        failures: Vec<String>,
    ) -> Result<Self, ManufacturingFailure> {
        plan.verify()?;
        if outputs.is_empty() && failures.is_empty() {
            return Err(fail(
                "empty_result",
                "A terminal result needs a real output or a recorded failure.",
                2,
                "Append actual generated outputs and all encountered failures.",
            ));
        }
        for item in &outputs {
            evidence::verify(item).map_err(io_failure)?;
        }
        Ok(Self {
            schema: "3dp/candidate-result/1".into(),
            plan_sha256: plan.plan_sha256.clone(),
            candidate_sha256: plan.candidate_sha256.clone(),
            outputs,
            failures,
        })
    }
}

fn verify_artifacts(value: &Value) -> Result<(), ManufacturingFailure> {
    if value.get("path").is_some() && value.get("sha256").is_some() {
        let mut item: Artifact = serde_json::from_value(value.clone()).map_err(|e| {
            fail(
                "invalid_artifact",
                e.to_string(),
                2,
                "Restore the original artifact binding.",
            )
        })?;
        resolve(&mut item, Path::new("."))?;
    } else if let Some(map) = value.as_object() {
        for child in map.values() {
            verify_artifacts(child)?;
        }
    } else if let Some(items) = value.as_array() {
        for child in items {
            verify_artifacts(child)?;
        }
    }
    Ok(())
}

/// Pure request adaptation plus source reads. Only `run`/`publish` write files.
pub fn freeze(
    workspace: &Path,
    declaration: PlanRequest,
) -> Result<FrozenPlan, ManufacturingFailure> {
    let mut budget = DocumentBudget::new(&declaration.resources);
    freeze_with_budget(workspace, declaration, &mut budget)
}

fn freeze_with_budget(
    workspace: &Path,
    declaration: PlanRequest,
    budget: &mut DocumentBudget,
) -> Result<FrozenPlan, ManufacturingFailure> {
    freeze_with_origin(workspace, declaration, budget, None)
}

pub(crate) fn freeze_generated_support(
    workspace: &Path,
    declaration: PlanRequest,
    origin: crate::native_support::BedPinOrigin,
) -> Result<FrozenPlan, ManufacturingFailure> {
    crate::native_support::verify_declaration(&declaration, &origin)?;
    let mut budget = DocumentBudget::new(&declaration.resources);
    freeze_with_origin(workspace, declaration, &mut budget, Some(origin))
}

fn freeze_with_origin(
    workspace: &Path,
    mut declaration: PlanRequest,
    budget: &mut DocumentBudget,
    generated_support: Option<crate::native_support::BedPinOrigin>,
) -> Result<FrozenPlan, ManufacturingFailure> {
    let root = crate::native_slice::resolver::workspace_identity(workspace).map_err(io_failure)?;
    let binding = adapters::adapt(&root, &mut declaration.source, budget)?;
    let (mapped_bounds, unresolved) = validate_request(&root, &mut declaration, &binding, budget)?;
    let target_sha256 = canonical_hash(&declaration.finished_target)?;
    let request = ManufacturingRequest {
        workspace: root,
        declaration,
        generated_support,
        source_binding: binding,
        mapped_bounds,
        unresolved,
    };
    let request_sha256 = canonical_hash(&request)?;
    let plan = PlanSpec {
        schema: "3dp/plan-spec/1".into(),
        request_sha256: request_sha256.clone(),
        target_sha256: target_sha256.clone(),
        implementation: implementation()?,
    };
    let plan_sha256 = canonical_hash(&plan)?;
    let candidate = CandidateSpec {
        schema: "3dp/candidate-spec/1".into(),
        plan_sha256: plan_sha256.clone(),
        target_sha256,
        objects: request.declaration.objects.clone(),
        process: request.declaration.process.clone(),
        slabs: request.declaration.slabs.clone(),
        layer_policy: request.declaration.layer_policy.clone(),
    };
    let candidate_sha256 = canonical_hash(&candidate)?;
    let frozen = FrozenPlan {
        schema: "3dp/manufacturing-plan/1".into(),
        request,
        request_sha256,
        plan,
        plan_sha256,
        candidate,
        candidate_sha256,
    };
    frozen.verify()?;
    Ok(frozen)
}

pub fn run(options: &PlanOptions) -> Result<Map<String, Value>, ManufacturingFailure> {
    let root = options.workspace.canonicalize().map_err(io_failure)?;
    let _lock = JobLock::acquire(&root).map_err(io_failure)?;
    let input = evidence::artifact(&options.request).map_err(io_failure)?;
    let limits: BudgetProbe = probe(&options.request)?;
    let mut budget = DocumentBudget::new(&limits.resources);
    let declaration: PlanRequest = serde_json::from_value(adapters::document(&input, &mut budget)?)
        .map_err(|e| fail("invalid_request", e.to_string(), 2,
            "Use schema 3dp/manufacturing-request/1 with explicit source, target, objects, requirements, feature mappings, profiles and budgets."))?;
    let plan = freeze_with_budget(&root, declaration, &mut budget)?;
    evidence::verify(&input).map_err(|e| {
        fail(
            "stale_source",
            e.to_string(),
            5,
            "Retry with the unchanged request file.",
        )
    })?;
    let destination = if plan.request.source_binding.layout == WorkspaceKind::Artwork {
        let attempt = evidence::Attempt::begin(
            &root,
            "slice-plan",
            json!({"request":input,"request_sha256":plan.request_sha256}),
        )
        .map_err(io_failure)?;
        let destination = attempt.path.join("plan.json");
        let mut failure = None;
        let result = attempt.run(|_, record| {
            if let Err(error) = plan.publish(&destination) {
                let failure_record = evidence::AttemptFailure::new(&error.code, &error.message);
                failure = Some(error);
                return Err(failure_record);
            }
            record["ok"] = json!(plan.request.unresolved.is_empty());
            record["plan"] = json!(
                evidence::artifact(&destination)
                    .map_err(|e| evidence::AttemptFailure::new("os_error", e.to_string()))?
            );
            record["plan_sha256"] = json!(plan.plan_sha256);
            Ok(())
        });
        if let Some(error) = failure {
            return Err(error);
        }
        result.map_err(|error| {
            fail(
                &error.code,
                error.message,
                4,
                "Inspect the append-only attempt result and retry in a fresh attempt.",
            )
        })?;
        destination
    } else {
        let parent = match plan.request.source_binding.layout {
            WorkspaceKind::Engineered => root.join("print/plans"),
            WorkspaceKind::Artwork => root.join("attempts"),
            WorkspaceKind::Scene | WorkspaceKind::Model => root.join("plans"),
        };
        fs::create_dir_all(&parent).map_err(io_failure)?;
        let mut highest = 0_u32;
        for item in fs::read_dir(&parent).map_err(io_failure)? {
            let item = item.map_err(io_failure)?;
            if let Some(number) = item
                .file_name()
                .to_str()
                .and_then(|name| name.split('-').next())
                .and_then(|s| s.parse::<u32>().ok())
            {
                highest = highest.max(number);
            }
        }
        let number = highest.checked_add(1).ok_or_else(|| {
            fail(
                "attempt_limit",
                "Attempt index overflow.",
                5,
                "Use a new workspace without changing existing evidence.",
            )
        })?;
        let directory = parent.join(format!("{number:04}-slice-plan"));
        fs::create_dir(&directory).map_err(io_failure)?;
        let destination = directory.join("plan.json");
        plan.publish(&destination)?;
        destination
    };
    let mut payload = Map::new();
    payload.insert("workspace".into(), json!(root));
    payload.insert("layout".into(), json!(plan.request.source_binding.layout));
    payload.insert(
        "plan_file".into(),
        json!(evidence::artifact(&destination).map_err(io_failure)?),
    );
    payload.insert("plan_sha256".into(), json!(plan.plan_sha256));
    payload.insert("candidate_sha256".into(), json!(plan.candidate_sha256));
    payload.insert("request_sha256".into(), json!(plan.request_sha256));
    payload.insert(
        "unresolved_features".into(),
        json!(&plan.request.unresolved),
    );
    payload.insert(
        "state".into(),
        json!(if plan.request.unresolved.is_empty() {
            "frozen"
        } else {
            "needs_attention"
        }),
    );
    payload.insert("scope".into(), json!("Frozen intent and exact input bindings only. Selectors are declared, not geometrically or physically qualified; no slice or print authorization."));
    Ok(payload)
}
