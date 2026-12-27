//! Exact, acyclic carriers of source and revision-local manufacturing intent.
//! This verifies declarations, never geometric coverage or physical satisfaction.
use crate::evidence::{Artifact, digest_bytes};
use crate::manufacturing::{
    AcceptanceStage, Criterion, MappingDiagnostic, Requirement, RequirementClass, RequirementOrigin,
};
use crate::modeller::mesh::{ModelError, ModelResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentKind {
    Brief,
    Recipe,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentSource {
    pub artifact: Artifact,
    pub kind: IntentKind,
}

/// All semantic fields are the existing manufacturing vocabulary. A declaration
/// has no revision artifact until its containing revision has been published.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConstraintOrigin {
    External { source: RequirementOrigin },
    Declaration { conversation: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureConstraint {
    pub id: String,
    pub purpose: String,
    pub class: RequirementClass,
    pub stage: AcceptanceStage,
    pub criterion: Criterion,
    pub evidence_method: String,
    pub qualification: Option<Artifact>,
    pub origin: ConstraintOrigin,
}

pub struct IntentDocument<'a> {
    pub source: &'a IntentSource,
    /// Exact bounded bytes from the artifact reader, before source parsing.
    pub bytes: &'a [u8],
}

pub struct FeatureIntent<'a> {
    pub id: &'a str,
    pub protect: bool,
    pub constraints: &'a [FeatureConstraint],
    pub source_bindings: &'a [FeatureSourceBinding],
}

/// Association between an immutable source item and a generated native feature
/// ID. The source's own `id` or `name` is verified at the pointer on export;
/// it is never substituted for the native feature ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureSourceBinding {
    pub source: RequirementOrigin,
    pub source_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IntentLimits {
    pub max_documents: usize,
    pub max_features: usize,
    pub max_requirements: usize,
    pub max_total_bytes: u64,
    /// Planning admission for decoded trees, temporary conversions and copies.
    pub max_admitted_bytes: u64,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for IntentLimits {
    fn default() -> Self {
        Self {
            max_documents: 32,
            max_features: 4096,
            max_requirements: 8192,
            max_total_bytes: 32 * 1024 * 1024,
            max_admitted_bytes: 512 * 1024 * 1024,
            max_elapsed_ms: 30_000,
            cancellation: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentAudit {
    pub encoded_input_bytes: u64,
    /// Conservative planning estimate charged before JSON/TOML trees or requirement clones.
    pub admitted_peak_bytes: u64,
    pub bound_sources: usize,
    pub source_carriers: usize,
    pub source_feature_bindings: usize,
    pub local_constraints: usize,
    pub exported_requirements: usize,
    /// Source dimension warnings, using the existing manufacturing vocabulary.
    pub diagnostics: Vec<MappingDiagnostic>,
}

struct Guard<'a> {
    started: Instant,
    limits: &'a IntentLimits,
}

impl Guard<'_> {
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(fail(
                "intent_cancelled",
                "cancellation",
                "Intent verification cancelled",
                130,
            ));
        }
        if self.started.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms) {
            return Err(budget("max_elapsed_ms"));
        }
        Ok(())
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn bounded_text(value: &str, max: usize, field: &str) -> ModelResult<()> {
    if value.len() > max || value.chars().any(char::is_control) {
        return Err(invalid(
            field,
            format!("Expected at most {max} printable bytes"),
        ));
    }
    Ok(())
}

fn bounded_artifact(artifact: &Artifact, field: &str) -> ModelResult<()> {
    if !valid_digest(&artifact.sha256)
        || !artifact
            .path
            .to_str()
            .is_some_and(|p| !p.is_empty() && p.len() <= 4096 && !p.chars().any(char::is_control))
    {
        return Err(invalid(
            field,
            "Artifact needs a bounded path and lowercase SHA-256",
        ));
    }
    Ok(())
}

fn model_relative_artifact(artifact: &Artifact, directory: &str, field: &str) -> ModelResult<()> {
    bounded_artifact(artifact, field)?;
    let mut components = artifact.path.components();
    if components
        .next()
        .is_none_or(|part| part.as_os_str() != std::ffi::OsStr::new(directory))
        || !artifact
            .path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(invalid(
            field,
            format!("Expected a model-root-relative {directory}/ artifact"),
        ));
    }
    Ok(())
}

fn valid_limits(limits: &IntentLimits) -> ModelResult<()> {
    for (field, value) in [
        ("max_documents", limits.max_documents as u64),
        ("max_features", limits.max_features as u64),
        ("max_requirements", limits.max_requirements as u64),
        ("max_total_bytes", limits.max_total_bytes),
        ("max_admitted_bytes", limits.max_admitted_bytes),
        ("max_elapsed_ms", limits.max_elapsed_ms),
    ] {
        if value == 0 {
            return Err(invalid(
                &format!("limits.{field}"),
                "Limit must be positive",
            ));
        }
    }
    Ok(())
}

struct Admission {
    encoded: u64,
    peak: u64,
    constraints: usize,
}

/// Deliberately conservative metadata estimate, not an allocator/RSS proof.
/// The 64x encoded charge covers concurrent parsed JSON/TOML Values and one
/// serde conversion; explicit cloned requirements and candidate arrays follow.
fn admit(
    revision: &Artifact,
    revision_bytes: &[u8],
    sources: &[IntentDocument<'_>],
    features: &[FeatureIntent<'_>],
    exported: &[Requirement],
    guard: &Guard<'_>,
) -> ModelResult<Admission> {
    let limits = guard.limits;
    if sources.len() > limits.max_documents {
        return Err(budget("max_documents"));
    }
    if features.len() > limits.max_features {
        return Err(budget("max_features"));
    }
    if exported.len() > limits.max_requirements {
        return Err(budget("max_requirements"));
    }
    guard.check()?;
    model_relative_artifact(revision, "revisions", "revision")?;
    let mut encoded = u64::try_from(revision_bytes.len()).map_err(|_| budget("max_total_bytes"))?;
    for source in sources {
        guard.check()?;
        model_relative_artifact(&source.source.artifact, "intent", "intent_source")?;
        encoded = encoded
            .checked_add(u64::try_from(source.bytes.len()).map_err(|_| budget("max_total_bytes"))?)
            .ok_or_else(|| budget("max_total_bytes"))?;
        if encoded > limits.max_total_bytes {
            return Err(budget("max_total_bytes"));
        }
    }
    if encoded > limits.max_total_bytes {
        return Err(budget("max_total_bytes"));
    }
    let mut constraints = 0_usize;
    let mut bindings = 0_usize;
    let mut copied_string_bytes = 0_u64;
    for feature in features {
        guard.check()?;
        bounded_text(feature.id, 160, "features.id")?;
        bindings = bindings
            .checked_add(feature.source_bindings.len())
            .ok_or_else(|| budget("max_requirements"))?;
        if bindings > limits.max_requirements {
            return Err(budget("max_requirements"));
        }
        validate_feature_source_bindings(feature.source_bindings, limits.max_requirements)?;
        for item in feature.source_bindings {
            copied_string_bytes = copied_string_bytes
                .checked_add(
                    (item.source.pointer.len()
                        + item.source.conversation.len()
                        + item.source_id.len()) as u64,
                )
                .ok_or_else(|| budget("max_admitted_bytes"))?;
        }
        constraints = constraints
            .checked_add(feature.constraints.len())
            .ok_or_else(|| budget("max_requirements"))?;
        if constraints > limits.max_requirements {
            return Err(budget("max_requirements"));
        }
        for item in feature.constraints {
            guard.check()?;
            for (value, max, field) in [
                (item.id.as_str(), 160, "constraints.id"),
                (item.purpose.as_str(), 1024, "constraints.purpose"),
                (
                    item.evidence_method.as_str(),
                    1024,
                    "constraints.evidence_method",
                ),
            ] {
                bounded_text(value, max, field)?;
                copied_string_bytes = copied_string_bytes
                    .checked_add(value.len() as u64)
                    .ok_or_else(|| budget("max_admitted_bytes"))?;
            }
            if let Criterion::Qualitative { criterion } = &item.criterion {
                bounded_text(criterion, 4096, "constraints.criterion")?;
                copied_string_bytes = copied_string_bytes
                    .checked_add(criterion.len() as u64)
                    .ok_or_else(|| budget("max_admitted_bytes"))?;
            }
            match &item.origin {
                ConstraintOrigin::External { source } => {
                    model_relative_artifact(
                        &source.document,
                        "intent",
                        "constraints.origin.document",
                    )?;
                    bounded_text(&source.pointer, 2048, "constraints.origin.pointer")?;
                    bounded_text(
                        &source.conversation,
                        1024,
                        "constraints.origin.conversation",
                    )?;
                    copied_string_bytes = copied_string_bytes
                        .checked_add((source.pointer.len() + source.conversation.len()) as u64)
                        .ok_or_else(|| budget("max_admitted_bytes"))?;
                }
                ConstraintOrigin::Declaration { conversation } => {
                    bounded_text(conversation, 1024, "constraints.origin.conversation")?;
                    copied_string_bytes = copied_string_bytes
                        .checked_add(conversation.len() as u64)
                        .ok_or_else(|| budget("max_admitted_bytes"))?;
                }
            }
            if let Some(item) = &item.qualification {
                bounded_artifact(item, "constraints.qualification")?;
            }
        }
    }
    for requirement in exported {
        guard.check()?;
        for (value, max, field) in [
            (requirement.id.as_str(), 160, "requirements.id"),
            (requirement.purpose.as_str(), 1024, "requirements.purpose"),
            (
                requirement.evidence_method.as_str(),
                1024,
                "requirements.evidence_method",
            ),
            (
                requirement.origin.pointer.as_str(),
                2048,
                "requirements.origin.pointer",
            ),
            (
                requirement.origin.conversation.as_str(),
                1024,
                "requirements.origin.conversation",
            ),
        ] {
            bounded_text(value, max, field)?;
        }
        if requirement.origin.document == *revision {
            model_relative_artifact(
                &requirement.origin.document,
                "revisions",
                "requirements.origin.document",
            )?;
        } else {
            model_relative_artifact(
                &requirement.origin.document,
                "intent",
                "requirements.origin.document",
            )?;
        }
        if let Some(item) = &requirement.qualification {
            bounded_artifact(item, "requirements.qualification")?;
        }
        if requirement.feature_ids.len() > limits.max_features {
            return Err(budget("max_features"));
        }
        for id in &requirement.feature_ids {
            bounded_text(id, 160, "requirements.feature_ids")?;
        }
        if let Criterion::Qualitative { criterion } = &requirement.criterion {
            bounded_text(criterion, 4096, "requirements.criterion")?;
        }
    }
    let extra = (constraints as u64)
        .checked_mul((size_of::<Requirement>() * 2) as u64)
        .and_then(|n| n.checked_add(copied_string_bytes.checked_mul(2)?))
        .and_then(|n| n.checked_add((features.len() as u64).checked_mul(256)?))
        .and_then(|n| {
            n.checked_add(
                (exported.len() as u64).checked_mul(256 + size_of::<&Requirement>() as u64)?,
            )
        })
        .and_then(|n| n.checked_add((sources.len() as u64).checked_mul(256)?))
        // Three ordered indexes and bounded diagnostic storage. Keys borrow
        // the already-admitted input strings; nodes and index vectors do not.
        .and_then(|n| {
            n.checked_add(
                (constraints as u64)
                    .checked_add(exported.len() as u64)?
                    .checked_add(bindings as u64)?
                    .checked_mul(256)?,
            )
        })
        .and_then(|n| {
            n.checked_add((encoded.min(limits.max_requirements as u64)).checked_mul(256)?)
        })
        .ok_or_else(|| budget("max_admitted_bytes"))?;
    let peak = encoded
        .checked_mul(64)
        .and_then(|n| n.checked_add(extra))
        .ok_or_else(|| budget("max_admitted_bytes"))?;
    if peak > limits.max_admitted_bytes {
        return Err(budget("max_admitted_bytes"));
    }
    guard.check()?;
    Ok(Admission {
        encoded,
        peak,
        constraints,
    })
}

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut error = ModelError::new(code, message, exit);
    error.field = Some(field.into());
    error.hint = "Preserve and bind the exact intent source, declaration and requirement; do not infer or omit a constraint.".into();
    error
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    fail("intent_invalid", field, message, 2)
}
fn lost(field: &str, message: impl Into<String>) -> ModelError {
    fail("intent_lost", field, message, 1)
}
fn changed(field: &str, message: impl Into<String>) -> ModelError {
    fail("intent_artifact_changed", field, message, 5)
}
fn budget(field: &str) -> ModelError {
    fail(
        "intent_budget_exceeded",
        field,
        format!("Intent exceeds {field}"),
        2,
    )
}

fn bounded_json(bytes: &[u8], field: &str) -> ModelResult<Value> {
    serde_json::from_slice(bytes).map_err(|error| invalid(field, error.to_string()))
}

fn source_value(document: &IntentDocument<'_>, guard: &Guard<'_>) -> ModelResult<Value> {
    guard.check()?;
    let utf8 = std::str::from_utf8(document.bytes)
        .map_err(|error| invalid("intent_source", error.to_string()))?;
    let extension = document
        .source
        .artifact
        .path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let value = match extension {
        "md" | "markdown" => {
            static FENCE: OnceLock<regex::Regex> = OnceLock::new();
            let fence = FENCE.get_or_init(|| {
                regex::Regex::new(r"(?ms)^```json\s*$\n?(.*?)^```\s*$")
                    .expect("fixed JSON fence expression")
            });
            let mut found = fence.captures_iter(utf8);
            let first = found
                .next()
                .ok_or_else(|| invalid("intent_source", "Missing JSON fence"))?;
            if found.next().is_some() {
                return Err(invalid("intent_source", "Expected exactly one JSON fence"));
            }
            bounded_json(first[1].as_bytes(), "intent_source")?
        }
        "toml" => {
            let parsed: toml::Value = toml::from_str(utf8)
                .map_err(|error| invalid("intent_source", error.to_string()))?;
            serde_json::to_value(parsed)
                .map_err(|error| invalid("intent_source", error.to_string()))?
        }
        _ => bounded_json(document.bytes, "intent_source")?,
    };
    let schema = match document.source.kind {
        IntentKind::Brief => "3dp/brief/1",
        IntentKind::Recipe => "3dp/recipe/1",
    };
    if value["schema"] != schema {
        return Err(invalid(
            "intent_source.schema",
            format!("Expected {schema}"),
        ));
    }
    match document.source.kind {
        IntentKind::Brief
            if !value["interfaces"].is_array() || !value["requirements"].is_array() =>
        {
            return Err(invalid(
                "intent_source",
                "Brief requires interfaces[] and requirements[]",
            ));
        }
        IntentKind::Recipe if !value["protected_features"].is_array() => {
            return Err(invalid(
                "intent_source",
                "Recipe requires protected_features[]",
            ));
        }
        _ => {}
    }
    guard.check()?;
    Ok(value)
}

/// Check a prospective preserved brief/recipe before import publication. The
/// caller keeps the original bytes; this function performs no filesystem I/O.
pub fn validate_source(
    kind: IntentKind,
    path: &Path,
    bytes: &[u8],
    limits: &IntentLimits,
) -> ModelResult<()> {
    valid_limits(limits)?;
    let guard = Guard {
        started: Instant::now(),
        limits,
    };
    guard.check()?;
    let encoded = u64::try_from(bytes.len()).map_err(|_| budget("max_total_bytes"))?;
    let admitted = encoded
        .checked_mul(64)
        .ok_or_else(|| budget("max_admitted_bytes"))?;
    if encoded > limits.max_total_bytes {
        return Err(budget("max_total_bytes"));
    }
    if admitted > limits.max_admitted_bytes {
        return Err(budget("max_admitted_bytes"));
    }
    let source = IntentSource {
        artifact: Artifact {
            path: path.to_path_buf(),
            sha256: digest_bytes(bytes),
        },
        kind,
    };
    model_relative_artifact(&source.artifact, "intent", "intent_source")?;
    guard.check()?;
    let _ = source_value(
        &IntentDocument {
            source: &source,
            bytes,
        },
        &guard,
    )?;
    Ok(())
}

fn same_number(a: f64, b: f64) -> bool {
    a == b
        || (a.is_finite()
            && b.is_finite()
            && a.is_sign_negative() == b.is_sign_negative()
            && a.to_bits().abs_diff(b.to_bits()) <= 4)
}

fn pointer_escape(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

type CarrierIndex<'a> = BTreeMap<(usize, &'a str), Vec<usize>>;
type BindingIndex<'a> = BTreeMap<(usize, &'a str), (usize, usize)>;

fn carries<'a>(index: &'a CarrierIndex<'_>, source_index: usize, pointer: &'a str) -> &'a [usize] {
    index
        .get(&(source_index, pointer))
        .map_or(&[], Vec::as_slice)
}

fn bound_feature<'a, 'b>(
    source_index: usize,
    pointer: &str,
    source_id: &str,
    features: &'a [FeatureIntent<'b>],
    index: &BindingIndex<'_>,
) -> ModelResult<&'a FeatureIntent<'b>> {
    let &(feature_index, binding_index) = index
        .get(&(source_index, pointer))
        .ok_or_else(|| lost(pointer, "Source item has no exact native feature binding"))?;
    let feature = &features[feature_index];
    if feature.source_bindings[binding_index].source_id != source_id {
        return Err(lost(
            pointer,
            "Bound source ID differs from preserved source",
        ));
    }
    Ok(feature)
}

fn check_source_carriers(
    source_index: usize,
    source: &IntentSource,
    value: &Value,
    exported: &[Requirement],
    features: &[FeatureIntent<'_>],
    carriers: &CarrierIndex<'_>,
    bindings: &BindingIndex<'_>,
    max_carriers: usize,
    guard: &Guard<'_>,
) -> ModelResult<(usize, Vec<MappingDiagnostic>)> {
    let mut count = 0;
    let mut diagnostics = Vec::new();
    let mut allowed = BTreeSet::new();
    match source.kind {
        IntentKind::Brief => {
            let interfaces = value["interfaces"]
                .as_array()
                .ok_or_else(|| invalid("brief.interfaces", "Expected interfaces array"))?;
            if interfaces.len() > max_carriers {
                return Err(budget("max_requirements"));
            }
            for (i, interface) in interfaces.iter().enumerate() {
                guard.check()?;
                let id = interface["id"]
                    .as_str()
                    .ok_or_else(|| invalid("brief.interfaces.id", "Missing interface ID"))?;
                bounded_text(id, 160, "brief.interfaces.id")?;
                let item_pointer = format!("/interfaces/{i}");
                let feature = bound_feature(source_index, &item_pointer, id, features, bindings)?;
                let dims = interface["dims"].as_object().ok_or_else(|| {
                    invalid("brief.interfaces.dims", "Expected dimensions object")
                })?;
                if dims.len() > max_carriers.saturating_sub(count) {
                    return Err(budget("max_requirements"));
                }
                for (name, dim) in dims {
                    guard.check()?;
                    let pointer = format!("/interfaces/{i}/dims/{}", pointer_escape(name));
                    allowed.insert(pointer.clone());
                    let candidates = carries(carriers, source_index, &pointer);
                    let mut primary = false;
                    if candidates.is_empty() {
                        return Err(lost(&pointer, "Brief dimension carrier is absent"));
                    }
                    if dim["unit"] != "mm" {
                        return Err(fail(
                            "unit_mismatch",
                            &pointer,
                            "Source dimension is not mm",
                            2,
                        ));
                    }
                    for &index in candidates {
                        guard.check()?;
                        let item = &exported[index];
                        if item.feature_ids != [feature.id]
                            || item.class != RequirementClass::HardGeometry
                        {
                            return Err(lost(&pointer, "Brief dimension carrier is changed"));
                        }
                        let valid = match (
                            dim["value"].as_f64(),
                            dim.get("tolerance_mm"),
                            &item.criterion,
                        ) {
                            (
                                Some(n),
                                Some(t),
                                Criterion::PreserveOpening {
                                    minimum_clearance_mm,
                                },
                            ) => {
                                matches!(
                                    interface["contact"].as_str(),
                                    Some("passes-through" | "slides")
                                ) && t
                                    .as_f64()
                                    .is_some_and(|t| same_number(*minimum_clearance_mm, n - t))
                            }
                            (Some(n), None, Criterion::NominalDimension { nominal_mm }) => {
                                primary = true;
                                same_number(*nominal_mm, n)
                            }
                            (
                                Some(n),
                                Some(t),
                                Criterion::Dimension {
                                    nominal_mm,
                                    minimum_mm,
                                    maximum_mm,
                                },
                            ) => {
                                primary = true;
                                t.as_f64().is_some_and(|t| {
                                    same_number(*nominal_mm, n)
                                        && same_number(*minimum_mm, n - t)
                                        && same_number(*maximum_mm, n + t)
                                })
                            }
                            (None, _, Criterion::Qualitative { .. }) => {
                                primary = true;
                                true
                            }
                            _ => false,
                        };
                        if !valid {
                            return Err(lost(&pointer, "Brief dimension carrier is changed"));
                        }
                    }
                    if !primary {
                        return Err(lost(
                            &pointer,
                            "Brief dimension needs its full primary carrier",
                        ));
                    }
                    if dim["value"].as_f64().is_none() {
                        diagnostics.push(MappingDiagnostic {
                            feature_id: feature.id.into(),
                            code: "dimension_unspecified".into(),
                            message: format!("Source dimension {pointer} has no declared nominal."),
                            hint: "Declare the intended nominal before evaluating dimensional acceptance.".into(),
                        });
                    } else if dim.get("tolerance_mm").is_none() {
                        diagnostics.push(MappingDiagnostic {
                            feature_id: feature.id.into(),
                            code: "tolerance_unspecified".into(),
                            message: format!("Source dimension {pointer} declares nominal {} mm but no tolerance.", dim["value"]),
                            hint: "Retain the nominal-only intent; explicitly declare tolerance before dimensional acceptance.".into(),
                        });
                    }
                    count += 1;
                }
            }
            let requirements = value["requirements"]
                .as_array()
                .ok_or_else(|| invalid("brief.requirements", "Expected requirements array"))?;
            if requirements.len() > max_carriers.saturating_sub(count) {
                return Err(budget("max_requirements"));
            }
            for (i, declared) in requirements.iter().enumerate() {
                guard.check()?;
                let pointer = format!("/requirements/{i}");
                allowed.insert(pointer.clone());
                let candidates = carries(carriers, source_index, &pointer);
                if candidates.is_empty() {
                    return Err(lost(
                        &pointer,
                        "Brief requirement carrier is absent or changed",
                    ));
                }
                for &index in candidates {
                    guard.check()?;
                    let item = &exported[index];
                    if item.id != declared["id"].as_str().unwrap_or("")
                        || item.class != RequirementClass::HardGeometry
                        || !matches!(&item.criterion, Criterion::Qualitative { criterion }
                            if Some(criterion.as_str()) == declared["text"].as_str())
                    {
                        return Err(lost(
                            &pointer,
                            "Brief requirement carrier is absent or changed",
                        ));
                    }
                }
                count += 1;
            }
        }
        IntentKind::Recipe => {
            let protected = value["protected_features"].as_array().ok_or_else(|| {
                invalid(
                    "recipe.protected_features",
                    "Expected protected features array",
                )
            })?;
            if protected.len() > max_carriers {
                return Err(budget("max_requirements"));
            }
            for (i, declared) in protected.iter().enumerate() {
                guard.check()?;
                let pointer = format!("/protected_features/{i}");
                let name = declared["name"]
                    .as_str()
                    .ok_or_else(|| invalid(&pointer, "Protected feature name is missing"))?;
                bounded_text(name, 160, "recipe.protected_features.name")?;
                let feature = bound_feature(source_index, &pointer, name, features, bindings)?;
                allowed.insert(pointer.clone());
                allowed.insert(format!("{pointer}/intent"));
                let primary = carries(carriers, source_index, &pointer);
                let intent_pointer = format!("{pointer}/intent");
                let alternate = carries(carriers, source_index, &intent_pointer);
                if primary.is_empty() && alternate.is_empty() {
                    return Err(lost(
                        &pointer,
                        "Recipe protected feature is absent or changed",
                    ));
                }
                for &index in primary.iter().chain(alternate.iter()) {
                    guard.check()?;
                    let item = &exported[index];
                    let valid = item.feature_ids == [feature.id]
                        && item.class == RequirementClass::HardGeometry
                        && if declared["kind"] == "opening" {
                            matches!(item.criterion, Criterion::PreserveOpening { .. })
                        } else {
                            matches!(&item.criterion, Criterion::Qualitative { criterion }
                                if Some(criterion.as_str()) == declared["intent"].as_str())
                        };
                    if !valid {
                        return Err(lost(
                            &pointer,
                            "Recipe protected feature is absent or changed",
                        ));
                    }
                }
                // An NPZ selection is not a native FM face set. This helper has
                // no independent mapping proof and must refuse its handoff.
                if !declared["selection"].is_null() {
                    return Err(lost(
                        &format!("{pointer}/selection"),
                        "Recipe NPZ selection needs independent exact face mapping",
                    ));
                }
                if !feature.protect {
                    return Err(lost(
                        &pointer,
                        "Recipe protected feature is not protected in the model revision",
                    ));
                }
                count += 1;
            }
        }
    }
    for item in exported {
        guard.check()?;
        if item.origin.document == source.artifact {
            let pointer = item.origin.pointer.as_str();
            if !allowed.contains(pointer)
                && (pointer.starts_with("/interfaces/")
                    || pointer.starts_with("/requirements/")
                    || pointer.starts_with("/protected_features/"))
            {
                return Err(lost(
                    pointer,
                    "Source-governed requirement cites a non-carrier pointer",
                ));
            }
            if !allowed.contains(pointer)
                && !matches!(item.criterion, Criterion::Qualitative { .. })
            {
                return Err(lost(
                    pointer,
                    "Numeric source requirement cites a non-carrier pointer",
                ));
            }
        }
    }
    Ok((count, diagnostics))
}

fn requirement_for(
    revision: &Artifact,
    feature: &FeatureIntent<'_>,
    feature_index: usize,
    constraint: &FeatureConstraint,
    constraint_index: usize,
) -> ModelResult<Requirement> {
    let origin = match &constraint.origin {
        ConstraintOrigin::External { source } => source.clone(),
        ConstraintOrigin::Declaration { conversation } => RequirementOrigin {
            document: revision.clone(),
            pointer: format!("/features/{feature_index}/constraints/{constraint_index}"),
            conversation: conversation.clone(),
        },
    };
    if origin.conversation.trim().is_empty() {
        return Err(invalid(
            "constraint.origin.conversation",
            "Conversation origin is required",
        ));
    }
    if constraint.id.trim().is_empty()
        || constraint.purpose.trim().is_empty()
        || constraint.evidence_method.trim().is_empty()
    {
        return Err(invalid(
            "constraint",
            "Requirement ID, purpose and evidence method are required",
        ));
    }
    if constraint.class == RequirementClass::QualifiedProcess && constraint.qualification.is_none()
    {
        return Err(invalid(
            "constraint.qualification",
            "Qualified process constraint needs evidence",
        ));
    }
    Ok(Requirement {
        id: constraint.id.clone(),
        purpose: constraint.purpose.clone(),
        class: constraint.class,
        feature_ids: vec![feature.id.into()],
        stage: constraint.stage,
        criterion: constraint.criterion.clone(),
        evidence_method: constraint.evidence_method.clone(),
        origin,
        qualification: constraint.qualification.clone(),
    })
}

/// Cheap declaration admission before a feature metadata revision is published.
/// Exact source bytes and pointers are checked again by `verify_intent` on export.
pub fn validate_feature_constraints(
    constraints: &[FeatureConstraint],
    max_constraints: usize,
) -> ModelResult<()> {
    validate_constraints_inner(constraints, max_constraints, None)
}

/// Syntax-only admission at feature publication. Exact source bytes, item
/// identity and one-to-one association are rechecked by `verify_intent`.
pub fn validate_feature_source_bindings(
    bindings: &[FeatureSourceBinding],
    max_bindings: usize,
) -> ModelResult<()> {
    if max_bindings == 0 {
        return Err(invalid("max_bindings", "Binding limit must be positive"));
    }
    if bindings.len() > max_bindings {
        return Err(budget("max_bindings"));
    }
    let mut seen = BTreeSet::new();
    for binding in bindings {
        let origin = &binding.source;
        model_relative_artifact(&origin.document, "intent", "source_bindings.document")?;
        bounded_text(&origin.pointer, 2048, "source_bindings.pointer")?;
        bounded_text(&origin.conversation, 1024, "source_bindings.conversation")?;
        bounded_text(&binding.source_id, 160, "source_bindings.source_id")?;
        if origin.conversation.trim().is_empty() || binding.source_id.trim().is_empty() {
            return Err(invalid(
                "source_bindings",
                "Binding needs source ID and conversation",
            ));
        }
        let number = origin
            .pointer
            .strip_prefix("/interfaces/")
            .or_else(|| origin.pointer.strip_prefix("/protected_features/"))
            .ok_or_else(|| invalid("source_bindings.pointer", "Expected source item pointer"))?;
        if number.is_empty()
            || (number.len() > 1 && number.starts_with('0'))
            || !number.bytes().all(|b| b.is_ascii_digit())
            || number.parse::<usize>().is_err()
        {
            return Err(invalid(
                "source_bindings.pointer",
                "Source item index must be canonical",
            ));
        }
        if !seen.insert((
            origin.document.path.as_os_str().to_owned(),
            origin.document.sha256.as_str(),
            origin.pointer.as_str(),
        )) {
            return Err(invalid("source_bindings", "Duplicate source item binding"));
        }
    }
    Ok(())
}

/// Check each proposed association before an immutable feature declaration is
/// published. This checks exact preserved bytes and source item identity, but
/// does not demand all carriers yet; export performs the complete intent gate.
pub fn validate_bindings_for_declaration(
    sources: &[IntentDocument<'_>],
    bindings: &[FeatureSourceBinding],
    limits: &IntentLimits,
) -> ModelResult<()> {
    valid_limits(limits)?;
    let guard = Guard {
        started: Instant::now(),
        limits,
    };
    guard.check()?;
    if sources.len() > limits.max_documents {
        return Err(budget("max_documents"));
    }
    validate_feature_source_bindings(bindings, limits.max_requirements)?;
    let mut encoded = 0_u64;
    for source in sources {
        guard.check()?;
        model_relative_artifact(&source.source.artifact, "intent", "intent_source")?;
        encoded = encoded
            .checked_add(source.bytes.len() as u64)
            .ok_or_else(|| budget("max_total_bytes"))?;
    }
    let admitted = encoded
        .checked_mul(64)
        .and_then(|n| n.checked_add((bindings.len() as u64).checked_mul(256)?))
        .ok_or_else(|| budget("max_admitted_bytes"))?;
    if encoded > limits.max_total_bytes {
        return Err(budget("max_total_bytes"));
    }
    if admitted > limits.max_admitted_bytes {
        return Err(budget("max_admitted_bytes"));
    }
    let mut parsed = Vec::with_capacity(sources.len());
    for source in sources {
        guard.check()?;
        if digest_bytes(source.bytes) != source.source.artifact.sha256 {
            return Err(changed("intent_source", "Preserved intent bytes changed"));
        }
        parsed.push((source.source, source_value(source, &guard)?));
    }
    for binding in bindings {
        guard.check()?;
        let (source, value) = parsed
            .iter()
            .find(|(source, _)| source.artifact == binding.source.document)
            .ok_or_else(|| {
                lost(
                    "source_bindings.document",
                    "Binding source is not preserved",
                )
            })?;
        let (prefix, field) = match source.kind {
            IntentKind::Brief => ("/interfaces/", "id"),
            IntentKind::Recipe => ("/protected_features/", "name"),
        };
        let index = binding
            .source
            .pointer
            .strip_prefix(prefix)
            .and_then(|suffix| suffix.parse::<usize>().ok())
            .filter(|index| binding.source.pointer == format!("{prefix}{index}"))
            .ok_or_else(|| {
                lost(
                    "source_bindings.pointer",
                    "Binding pointer is not a source item",
                )
            })?;
        let array = match source.kind {
            IntentKind::Brief => &value["interfaces"],
            IntentKind::Recipe => &value["protected_features"],
        };
        let actual = array
            .get(index)
            .and_then(|item| item[field].as_str())
            .ok_or_else(|| lost("source_bindings.pointer", "Binding source item is absent"))?;
        if actual != binding.source_id {
            return Err(lost(
                "source_bindings.source_id",
                "Binding source ID differs from preserved item",
            ));
        }
    }
    guard.check()?;
    Ok(())
}

fn validate_constraints_inner(
    constraints: &[FeatureConstraint],
    max_constraints: usize,
    guard: Option<&Guard<'_>>,
) -> ModelResult<()> {
    if max_constraints == 0 {
        return Err(invalid(
            "max_constraints",
            "Constraint limit must be positive",
        ));
    }
    if constraints.len() > max_constraints {
        return Err(budget("max_constraints"));
    }
    let mut ids = BTreeSet::new();
    for item in constraints {
        if let Some(guard) = guard {
            guard.check()?;
        }
        bounded_text(&item.id, 160, "constraints.id")?;
        bounded_text(&item.purpose, 1024, "constraints.purpose")?;
        bounded_text(&item.evidence_method, 1024, "constraints.evidence_method")?;
        if item.id.trim().is_empty() || !ids.insert(item.id.as_str()) {
            return Err(invalid(
                "constraints.id",
                "Constraint IDs must be nonempty and unique",
            ));
        }
        if item.purpose.trim().is_empty() || item.evidence_method.trim().is_empty() {
            return Err(invalid(
                "constraints",
                "Purpose and evidence method are required",
            ));
        }
        match &item.origin {
            ConstraintOrigin::External { source } => {
                model_relative_artifact(&source.document, "intent", "constraints.origin.document")?;
                bounded_text(&source.pointer, 2048, "constraints.origin.pointer")?;
                bounded_text(
                    &source.conversation,
                    1024,
                    "constraints.origin.conversation",
                )?;
                if source.conversation.trim().is_empty() || !source.pointer.starts_with('/') {
                    return Err(invalid(
                        "constraints.origin",
                        "External origin needs conversation and JSON pointer",
                    ));
                }
            }
            ConstraintOrigin::Declaration { conversation } if conversation.trim().is_empty() => {
                return Err(invalid(
                    "constraints.origin",
                    "Declaration needs conversation origin",
                ));
            }
            ConstraintOrigin::Declaration { conversation } => {
                bounded_text(conversation, 1024, "constraints.origin.conversation")?;
            }
        }
        if item.class == RequirementClass::QualifiedProcess && item.qualification.is_none() {
            return Err(invalid(
                "constraints.qualification",
                "Qualified process constraint needs evidence",
            ));
        }
        if let Some(qualification) = &item.qualification {
            bounded_artifact(qualification, "constraints.qualification")?;
        }
        match &item.criterion {
            Criterion::NominalDimension { nominal_mm }
                if !nominal_mm.is_finite() || *nominal_mm < 0.0 =>
            {
                return Err(invalid(
                    "constraints.criterion",
                    "Nominal dimension must be finite and nonnegative",
                ));
            }
            Criterion::Dimension {
                nominal_mm,
                minimum_mm,
                maximum_mm,
            } if !nominal_mm.is_finite()
                || !minimum_mm.is_finite()
                || !maximum_mm.is_finite()
                || *minimum_mm < 0.0
                || minimum_mm > nominal_mm
                || nominal_mm > maximum_mm =>
            {
                return Err(invalid(
                    "constraints.criterion",
                    "Dimension bounds must enclose finite nonnegative nominal",
                ));
            }
            Criterion::PreserveOpening {
                minimum_clearance_mm,
            } if !minimum_clearance_mm.is_finite() || *minimum_clearance_mm <= 0.0 => {
                return Err(invalid(
                    "constraints.criterion",
                    "Opening clearance must be finite and positive",
                ));
            }
            Criterion::Qualitative { criterion } => {
                bounded_text(criterion, 4096, "constraints.criterion")?;
                if criterion.trim().is_empty() {
                    return Err(invalid(
                        "constraints.criterion",
                        "Qualitative criterion is empty",
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Materialize only the revision-local declaration list. The completed revision
/// artifact must already be exact; `verify_intent` checks its bytes and inventory.
pub fn materialize_constraints(
    revision: &Artifact,
    features: &[FeatureIntent<'_>],
    limits: &IntentLimits,
) -> ModelResult<Vec<Requirement>> {
    valid_limits(limits)?;
    let guard = Guard {
        started: Instant::now(),
        limits,
    };
    let admission = admit(revision, &[], &[], features, &[], &guard)?;
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    out.try_reserve_exact(admission.constraints)
        .map_err(|_| budget("max_admitted_bytes"))?;
    for (i, feature) in features.iter().enumerate() {
        guard.check()?;
        if feature.id.trim().is_empty() || !ids.insert(feature.id) {
            return Err(invalid(
                "features.id",
                "Feature IDs must be nonempty and unique",
            ));
        }
        if feature.protect && feature.constraints.is_empty() {
            return Err(lost(
                "features.constraints",
                "Protected legacy feature has no complete intent constraint",
            ));
        }
        validate_constraints_inner(feature.constraints, limits.max_requirements, Some(&guard))?;
        for (j, constraint) in feature.constraints.iter().enumerate() {
            guard.check()?;
            out.push(requirement_for(revision, feature, i, constraint, j)?);
        }
    }
    Ok(out)
}

/// Verify source/revision bytes and materialize every revision-local constraint
/// as the existing manufacturing Requirement. The root adapter still validates
/// geometry, exported feature maps and the complete PlanRequest.
pub fn verify_intent(
    revision: &Artifact,
    revision_bytes: &[u8],
    sources: &[IntentDocument<'_>],
    features: &[FeatureIntent<'_>],
    exported: &[Requirement],
    limits: &IntentLimits,
) -> ModelResult<IntentAudit> {
    valid_limits(limits)?;
    let guard = Guard {
        started: Instant::now(),
        limits,
    };
    let admission = admit(
        revision,
        revision_bytes,
        sources,
        features,
        exported,
        &guard,
    )?;
    guard.check()?;
    if digest_bytes(revision_bytes) != revision.sha256 {
        return Err(changed(
            "revision",
            "Revision bytes differ from their artifact hash",
        ));
    }
    let revision_value = bounded_json(revision_bytes, "revision")?;
    if revision_value["schema"] != "3dp/model-revision/1" {
        return Err(invalid("revision.schema", "Expected model revision record"));
    }
    let stored_sources = revision_value["intent_sources"].as_array();
    if stored_sources.map_or(0, Vec::len) != sources.len() {
        return Err(lost(
            "revision.intent_sources",
            "Bound intent source inventory changed",
        ));
    }
    for (index, document) in sources.iter().enumerate() {
        guard.check()?;
        if stored_sources.unwrap()[index]
            != serde_json::to_value(document.source)
                .map_err(|error| invalid("intent_source", error.to_string()))?
        {
            return Err(changed(
                "revision.intent_sources",
                "Intent source differs from immutable revision",
            ));
        }
    }
    let stored_features = revision_value["features"]
        .as_array()
        .ok_or_else(|| invalid("revision.features", "Missing feature array"))?;
    if stored_features.len() != features.len() {
        return Err(lost(
            "revision.features",
            "Feature inventory differs from immutable revision",
        ));
    }
    let mut parsed: Vec<(IntentSource, Value)> = Vec::with_capacity(sources.len());
    for document in sources {
        guard.check()?;
        if document.source.artifact == *revision {
            return Err(invalid(
                "intent_source",
                "Revision cannot be its own external intent source",
            ));
        }
        if parsed
            .iter()
            .any(|(item, _)| item.artifact == document.source.artifact)
        {
            return Err(invalid("intent_source", "Duplicate intent source"));
        }
        if digest_bytes(document.bytes) != document.source.artifact.sha256 {
            return Err(changed("intent_source", "Intent source bytes changed"));
        }
        parsed.push((document.source.clone(), source_value(document, &guard)?));
    }
    let mut feature_ids = BTreeSet::new();
    let mut expected = Vec::new();
    expected
        .try_reserve_exact(admission.constraints)
        .map_err(|_| budget("max_admitted_bytes"))?;
    let mut local = 0;
    for (i, feature) in features.iter().enumerate() {
        guard.check()?;
        if feature.id.trim().is_empty() || !feature_ids.insert(feature.id) {
            return Err(invalid(
                "features.id",
                "Feature IDs must be nonempty and unique",
            ));
        }
        if stored_features[i]["id"] != feature.id
            || stored_features[i]["protect"] != feature.protect
        {
            return Err(lost(
                "revision.features",
                "Feature order, ID or protection changed",
            ));
        }
        let stored_bindings = stored_features[i]["source_bindings"].as_array();
        if stored_bindings.map_or(0, Vec::len) != feature.source_bindings.len() {
            return Err(lost(
                "revision.features.source_bindings",
                "Source-feature binding inventory changed",
            ));
        }
        for (j, binding) in feature.source_bindings.iter().enumerate() {
            guard.check()?;
            if stored_bindings.unwrap()[j]
                != serde_json::to_value(binding)
                    .map_err(|error| invalid("source_bindings", error.to_string()))?
            {
                return Err(changed(
                    "revision.features.source_bindings",
                    "Source-feature binding differs from immutable revision",
                ));
            }
        }
        let stored_constraints = stored_features[i]["constraints"].as_array();
        if stored_constraints.map_or(0, Vec::len) != feature.constraints.len() {
            return Err(lost(
                "revision.features.constraints",
                "Constraint inventory changed",
            ));
        }
        if feature.protect && feature.constraints.is_empty() {
            return Err(lost(
                "features.constraints",
                "Protected legacy feature has no complete intent constraint",
            ));
        }
        validate_constraints_inner(feature.constraints, limits.max_requirements, Some(&guard))?;
        for (j, constraint) in feature.constraints.iter().enumerate() {
            guard.check()?;
            if stored_constraints.unwrap()[j]
                != serde_json::to_value(constraint)
                    .map_err(|error| invalid("constraint", error.to_string()))?
            {
                return Err(changed(
                    "revision.features.constraints",
                    "Constraint differs from immutable revision",
                ));
            }
            let requirement = requirement_for(revision, feature, i, constraint, j)?;
            if let ConstraintOrigin::External { source } = &constraint.origin {
                let value = parsed
                    .iter()
                    .find(|(item, _)| item.artifact == source.document)
                    .map(|(_, value)| value)
                    .ok_or_else(|| lost("constraint.origin", "External source is not preserved"))?;
                if !source.pointer.starts_with('/')
                    || value.pointer(&source.pointer).is_none_or(Value::is_null)
                {
                    return Err(lost(
                        "constraint.origin.pointer",
                        "External source pointer is absent or null",
                    ));
                }
            } else {
                local += 1;
            }
            expected.push(requirement);
        }
    }
    if expected.len() > limits.max_requirements {
        return Err(budget("max_requirements"));
    }
    let mut expected_by_id = BTreeMap::new();
    for item in &expected {
        guard.check()?;
        if expected_by_id.insert(item.id.as_str(), item).is_some() {
            return Err(invalid(
                "features.constraints",
                "Duplicate declared requirement ID",
            ));
        }
    }
    let mut exported_by_id = BTreeMap::new();
    for requirement in exported {
        guard.check()?;
        if exported_by_id
            .insert(requirement.id.as_str(), requirement)
            .is_some()
        {
            return Err(invalid(
                "requirements.id",
                "Duplicate exported requirement ID",
            ));
        }
        if requirement.feature_ids.is_empty()
            || requirement
                .feature_ids
                .iter()
                .any(|id| !feature_ids.contains(id.as_str()))
        {
            return Err(lost(
                "requirements.feature_ids",
                "Requirement refers to an unbound feature",
            ));
        }
        let document = if requirement.origin.document == *revision {
            &revision_value
        } else {
            parsed
                .iter()
                .find(|(item, _)| item.artifact == requirement.origin.document)
                .map(|(_, value)| value)
                .ok_or_else(|| lost("requirements.origin", "Requirement source is not preserved"))?
        };
        if !requirement.origin.pointer.starts_with('/')
            || document
                .pointer(&requirement.origin.pointer)
                .is_none_or(Value::is_null)
            || requirement.origin.conversation.trim().is_empty()
        {
            return Err(lost(
                "requirements.origin",
                "Requirement origin pointer or conversation is missing",
            ));
        }
        if requirement.origin.document == *revision
            && expected_by_id
                .get(requirement.id.as_str())
                .is_none_or(|item| *item != requirement)
        {
            return Err(lost(
                "requirements.origin",
                "Revision-local requirement was not declared",
            ));
        }
    }
    for required in &expected {
        guard.check()?;
        if exported_by_id
            .get(required.id.as_str())
            .is_none_or(|item| *item != required)
        {
            return Err(lost(
                "features.constraints",
                format!("Constraint {} was not exported exactly", required.id),
            ));
        }
    }
    let mut carriers: CarrierIndex<'_> = BTreeMap::new();
    for (index, requirement) in exported.iter().enumerate() {
        guard.check()?;
        if let Some(source_index) = parsed
            .iter()
            .position(|(source, _)| source.artifact == requirement.origin.document)
        {
            carriers
                .entry((source_index, requirement.origin.pointer.as_str()))
                .or_default()
                .push(index);
        }
    }
    let mut bindings: BindingIndex<'_> = BTreeMap::new();
    for (feature_index, feature) in features.iter().enumerate() {
        guard.check()?;
        for (binding_index, binding) in feature.source_bindings.iter().enumerate() {
            guard.check()?;
            if let Some(source_index) = parsed
                .iter()
                .position(|(source, _)| source.artifact == binding.source.document)
            {
                if bindings
                    .insert(
                        (source_index, binding.source.pointer.as_str()),
                        (feature_index, binding_index),
                    )
                    .is_some()
                {
                    return Err(lost(
                        "features.source_bindings",
                        "Source item is bound to multiple native features",
                    ));
                }
            }
        }
    }
    let mut source_carriers = 0;
    let mut source_items = 0_usize;
    let mut diagnostics = Vec::new();
    for (source_index, (source, value)) in parsed.iter().enumerate() {
        guard.check()?;
        source_items = source_items
            .checked_add(match source.kind {
                IntentKind::Brief => value["interfaces"].as_array().map_or(0, Vec::len),
                IntentKind::Recipe => value["protected_features"].as_array().map_or(0, Vec::len),
            })
            .ok_or_else(|| budget("max_requirements"))?;
        if source_items > limits.max_requirements {
            return Err(budget("max_requirements"));
        }
        let (count, mut found) = check_source_carriers(
            source_index,
            source,
            value,
            exported,
            features,
            &carriers,
            &bindings,
            limits.max_requirements.saturating_sub(source_carriers),
            &guard,
        )?;
        source_carriers += count;
        diagnostics.append(&mut found);
    }
    let bound_items = features.iter().try_fold(0_usize, |count, feature| {
        count
            .checked_add(feature.source_bindings.len())
            .ok_or_else(|| budget("max_requirements"))
    })?;
    if bound_items != source_items {
        return Err(lost(
            "features.source_bindings",
            "Source-feature bindings include an unreferenced or missing source item",
        ));
    }
    guard.check()?;
    Ok(IntentAudit {
        encoded_input_bytes: admission.encoded,
        admitted_peak_bytes: admission.peak,
        bound_sources: parsed.len(),
        source_carriers,
        source_feature_bindings: bound_items,
        local_constraints: local,
        exported_requirements: exported.len(),
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn artifact(path: &str, bytes: &[u8]) -> Artifact {
        Artifact {
            path: PathBuf::from(path),
            sha256: digest_bytes(bytes),
        }
    }

    fn binding(source: &IntentSource, pointer: &str, source_id: &str) -> FeatureSourceBinding {
        FeatureSourceBinding {
            source: RequirementOrigin {
                document: source.artifact.clone(),
                pointer: pointer.into(),
                conversation: "source-thread".into(),
            },
            source_id: source_id.into(),
        }
    }

    fn declaration_fixture() -> (Vec<u8>, Artifact, FeatureConstraint, Requirement) {
        let constraint = FeatureConstraint {
            id: "keep-opening".into(),
            purpose: "Keep passage open".into(),
            class: RequirementClass::HardGeometry,
            stage: AcceptanceStage::AfterRemoval,
            criterion: Criterion::PreserveOpening {
                minimum_clearance_mm: 2.4,
            },
            evidence_method: "measured clearance".into(),
            qualification: None,
            origin: ConstraintOrigin::Declaration {
                conversation: "print-thread-7".into(),
            },
        };
        let bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1",
            "features":[{"id":"f0001","protect":true,"constraints":[constraint.clone()]}]
        }))
        .unwrap();
        let record = artifact("revisions/r0002/record.json", &bytes);
        let requirement = Requirement {
            id: "keep-opening".into(),
            purpose: "Keep passage open".into(),
            class: RequirementClass::HardGeometry,
            feature_ids: vec!["f0001".into()],
            stage: AcceptanceStage::AfterRemoval,
            criterion: Criterion::PreserveOpening {
                minimum_clearance_mm: 2.4,
            },
            evidence_method: "measured clearance".into(),
            origin: RequirementOrigin {
                document: record.clone(),
                pointer: "/features/0/constraints/0".into(),
                conversation: "print-thread-7".into(),
            },
            qualification: None,
        };
        (bytes, record, constraint, requirement)
    }

    #[test]
    fn revision_local_declaration_materializes_exact_origin_after_publication() {
        let (bytes, record, constraint, requirement) = declaration_fixture();
        let features = [FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &[constraint],
            source_bindings: &[],
        }];
        let audit = verify_intent(
            &record,
            &bytes,
            &[],
            &features,
            &[requirement],
            &IntentLimits::default(),
        )
        .unwrap();
        assert_eq!(audit.local_constraints, 1);
        assert_eq!(audit.exported_requirements, 1);
        assert_eq!(audit.bound_sources, 0);
    }

    #[test]
    fn omitted_or_changed_declaration_and_legacy_protection_refuse() {
        let (bytes, record, constraint, requirement) = declaration_fixture();
        let features = [FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &[constraint],
            source_bindings: &[],
        }];
        let missing = verify_intent(
            &record,
            &bytes,
            &[],
            &features,
            &[],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(missing.code, "intent_lost");
        let mut changed_bytes = bytes.clone();
        changed_bytes.push(b' ');
        let changed = verify_intent(
            &record,
            &changed_bytes,
            &[],
            &features,
            &[requirement],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(changed.code, "intent_artifact_changed");
        let legacy = [FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &[],
            source_bindings: &[],
        }];
        let legacy_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1", "features":[{"id":"f0001","protect":true}]
        }))
        .unwrap();
        let legacy_record = artifact("revisions/r0001/record.json", &legacy_bytes);
        let missing = verify_intent(
            &legacy_record,
            &legacy_bytes,
            &[],
            &legacy,
            &[],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(missing.code, "intent_lost");
    }

    #[test]
    fn declaration_admission_rejects_bad_numeric_bounds_and_missing_conversation() {
        let (_, _, mut constraint, _) = declaration_fixture();
        constraint.criterion = Criterion::Dimension {
            nominal_mm: 2.0,
            minimum_mm: 3.0,
            maximum_mm: 4.0,
        };
        assert_eq!(
            validate_feature_constraints(&[constraint.clone()], 1)
                .unwrap_err()
                .field
                .as_deref(),
            Some("constraints.criterion")
        );
        constraint.criterion = Criterion::PreserveOpening {
            minimum_clearance_mm: 2.4,
        };
        constraint.origin = ConstraintOrigin::Declaration {
            conversation: String::new(),
        };
        assert_eq!(
            validate_feature_constraints(&[constraint], 1)
                .unwrap_err()
                .field
                .as_deref(),
            Some("constraints.origin")
        );
    }

    #[test]
    fn preserved_brief_dimension_requires_full_numeric_carrier() {
        let brief_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/brief/1",
            "interfaces":[{"id":"shaft","contact":"passes-through","dims":{"diameter":{"unit":"mm","value":6.0,"tolerance_mm":0.2}}}],
            "requirements":[]
        })).unwrap();
        let brief = IntentSource {
            artifact: artifact("intent/brief.json", &brief_bytes),
            kind: IntentKind::Brief,
        };
        let source_binding = binding(&brief, "/interfaces/0", "shaft");
        let revision_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1",
            "intent_sources":[brief.clone()],
            "features":[{"id":"f0001","protect":false,"constraints":[],"source_bindings":[source_binding.clone()]}]
        }))
        .unwrap();
        let revision = artifact("revisions/r0001/record.json", &revision_bytes);
        let document = IntentDocument {
            source: &brief,
            bytes: &brief_bytes,
        };
        let features = [FeatureIntent {
            id: "f0001",
            protect: false,
            constraints: &[],
            source_bindings: std::slice::from_ref(&source_binding),
        }];
        let mut requirement = Requirement {
            id: "shaft-diameter".into(),
            purpose: "Fit shaft".into(),
            class: RequirementClass::HardGeometry,
            feature_ids: vec!["f0001".into()],
            stage: AcceptanceStage::AfterFinishing,
            criterion: Criterion::Dimension {
                nominal_mm: 6.0,
                minimum_mm: 5.8,
                maximum_mm: 6.2,
            },
            evidence_method: "caliper".into(),
            origin: RequirementOrigin {
                document: brief.artifact.clone(),
                pointer: "/interfaces/0/dims/diameter".into(),
                conversation: "source-thread".into(),
            },
            qualification: None,
        };
        let audit = verify_intent(
            &revision,
            &revision_bytes,
            &[document],
            &features,
            &[requirement.clone()],
            &IntentLimits::default(),
        )
        .unwrap();
        assert_eq!(audit.source_carriers, 1);
        assert!(audit.admitted_peak_bytes >= audit.encoded_input_bytes);
        let mut opening = requirement.clone();
        opening.id = "shaft-opening".into();
        opening.criterion = Criterion::PreserveOpening {
            minimum_clearance_mm: 5.8,
        };
        verify_intent(
            &revision,
            &revision_bytes,
            &[IntentDocument {
                source: &brief,
                bytes: &brief_bytes,
            }],
            &features,
            &[requirement.clone(), opening.clone()],
            &IntentLimits::default(),
        )
        .unwrap();
        opening.criterion = Criterion::PreserveOpening {
            minimum_clearance_mm: 0.01,
        };
        let weakened = verify_intent(
            &revision,
            &revision_bytes,
            &[IntentDocument {
                source: &brief,
                bytes: &brief_bytes,
            }],
            &features,
            &[requirement.clone(), opening],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(weakened.code, "intent_lost");
        let mut changed_bytes = brief_bytes.clone();
        changed_bytes.push(b' ');
        let changed = verify_intent(
            &revision,
            &revision_bytes,
            &[IntentDocument {
                source: &brief,
                bytes: &changed_bytes,
            }],
            &features,
            &[requirement.clone()],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(changed.code, "intent_artifact_changed");
        requirement.criterion = Criterion::NominalDimension { nominal_mm: 6.0 };
        let error = verify_intent(
            &revision,
            &revision_bytes,
            &[IntentDocument {
                source: &brief,
                bytes: &brief_bytes,
            }],
            &features,
            &[requirement],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "intent_lost");
    }

    #[test]
    fn dimensionless_brief_interface_still_requires_its_feature() {
        let brief_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/brief/1", "interfaces":[{"id":"clip","dims":{}}], "requirements":[]
        }))
        .unwrap();
        let brief = IntentSource {
            artifact: artifact("intent/brief.json", &brief_bytes),
            kind: IntentKind::Brief,
        };
        let source_binding = binding(&brief, "/interfaces/0", "clip");
        let revision_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1", "intent_sources":[brief.clone()],
            "features":[{"id":"f0001","protect":false,"constraints":[],"source_bindings":[source_binding.clone()]}]
        }))
        .unwrap();
        let revision = artifact("revisions/r0001/record.json", &revision_bytes);
        let document = IntentDocument {
            source: &brief,
            bytes: &brief_bytes,
        };
        let feature = FeatureIntent {
            id: "f0001",
            protect: false,
            constraints: &[],
            source_bindings: std::slice::from_ref(&source_binding),
        };
        assert_eq!(
            verify_intent(
                &revision,
                &revision_bytes,
                &[document],
                std::slice::from_ref(&feature),
                &[],
                &IntentLimits::default()
            )
            .unwrap()
            .source_carriers,
            0
        );
        assert_eq!(
            verify_intent(
                &revision,
                &revision_bytes,
                &[IntentDocument {
                    source: &brief,
                    bytes: &brief_bytes
                }],
                std::slice::from_ref(&feature),
                &[],
                &IntentLimits::default(),
            )
            .unwrap()
            .source_feature_bindings,
            1
        );

        let omitted_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1", "intent_sources":[brief.clone()], "features":[]
        }))
        .unwrap();
        let omitted = artifact("revisions/r0002/record.json", &omitted_bytes);
        let failure = verify_intent(
            &omitted,
            &omitted_bytes,
            &[IntentDocument {
                source: &brief,
                bytes: &brief_bytes,
            }],
            &[],
            &[],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(failure.code, "intent_lost");
    }

    #[test]
    fn source_binding_refuses_wrong_original_id_and_duplicate_pointer() {
        let bytes =
            br#"{"schema":"3dp/brief/1","interfaces":[{"id":"clip","dims":{}}],"requirements":[]}"#;
        let source = IntentSource {
            artifact: artifact("intent/brief.json", bytes),
            kind: IntentKind::Brief,
        };
        let binding = binding(&source, "/interfaces/0", "wrong-id");
        let revision_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1",
            "intent_sources":[source.clone()],
            "features":[{"id":"f0001","protect":false,"constraints":[],"source_bindings":[binding.clone()]}],
        }))
        .unwrap();
        let revision = artifact("revisions/r0002/record.json", &revision_bytes);
        let feature = FeatureIntent {
            id: "f0001",
            protect: false,
            constraints: &[],
            source_bindings: std::slice::from_ref(&binding),
        };
        let error = verify_intent(
            &revision,
            &revision_bytes,
            &[IntentDocument {
                source: &source,
                bytes,
            }],
            &[feature],
            &[],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "intent_lost");
        assert_eq!(error.field.as_deref(), Some("/interfaces/0"));
        let duplicate =
            validate_feature_source_bindings(&[binding.clone(), binding], 2).unwrap_err();
        assert_eq!(duplicate.field.as_deref(), Some("source_bindings"));
    }

    #[test]
    fn recipe_protection_must_survive_the_model_revision() {
        let recipe_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/recipe/1",
            "protected_features":[{"name":"vent","kind":"opening","intent":"keep vent","selection":null}]
        })).unwrap();
        let recipe = IntentSource {
            artifact: artifact("intent/recipe.json", &recipe_bytes),
            kind: IntentKind::Recipe,
        };
        let source_binding = binding(&recipe, "/protected_features/0", "vent");
        let constraint = FeatureConstraint {
            id: "vent-clearance".into(),
            purpose: "Keep vent open".into(),
            class: RequirementClass::HardGeometry,
            stage: AcceptanceStage::AfterRemoval,
            criterion: Criterion::PreserveOpening {
                minimum_clearance_mm: 1.0,
            },
            evidence_method: "measure clearance".into(),
            qualification: None,
            origin: ConstraintOrigin::External {
                source: RequirementOrigin {
                    document: recipe.artifact.clone(),
                    pointer: "/protected_features/0".into(),
                    conversation: "source-thread".into(),
                },
            },
        };
        let requirement = Requirement {
            id: constraint.id.clone(),
            purpose: constraint.purpose.clone(),
            class: constraint.class,
            feature_ids: vec!["f0001".into()],
            stage: constraint.stage,
            criterion: constraint.criterion.clone(),
            evidence_method: constraint.evidence_method.clone(),
            origin: RequirementOrigin {
                document: recipe.artifact.clone(),
                pointer: "/protected_features/0".into(),
                conversation: "source-thread".into(),
            },
            qualification: None,
        };
        let make_revision = |protect| {
            let bytes = serde_json::to_vec(&json!({
                "schema":"3dp/model-revision/1", "intent_sources":[recipe.clone()],
                "features":[{"id":"f0001","protect":protect,"constraints":[constraint.clone()],"source_bindings":[source_binding.clone()]}]
            }))
            .unwrap();
            let artifact = artifact("revisions/r0002/record.json", &bytes);
            (bytes, artifact)
        };
        let (bytes, record) = make_revision(true);
        let protected_constraints = [constraint.clone()];
        let feature = FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &protected_constraints,
            source_bindings: std::slice::from_ref(&source_binding),
        };
        verify_intent(
            &record,
            &bytes,
            &[IntentDocument {
                source: &recipe,
                bytes: &recipe_bytes,
            }],
            &[feature],
            &[requirement.clone()],
            &IntentLimits::default(),
        )
        .unwrap();
        let (bytes, record) = make_revision(false);
        let unprotected_constraints = [constraint];
        let feature = FeatureIntent {
            id: "f0001",
            protect: false,
            constraints: &unprotected_constraints,
            source_bindings: std::slice::from_ref(&source_binding),
        };
        let failure = verify_intent(
            &record,
            &bytes,
            &[IntentDocument {
                source: &recipe,
                bytes: &recipe_bytes,
            }],
            &[feature],
            &[requirement],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(failure.code, "intent_lost");
    }

    #[test]
    fn admission_precedes_parsing_and_materialization_counts_all_features() {
        let (bytes, record, constraint, requirement) = declaration_fixture();
        let constraints = [constraint.clone()];
        let features = [FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &constraints,
            source_bindings: &[],
        }];
        let audit = verify_intent(
            &record,
            &bytes,
            &[],
            &features,
            &[requirement.clone()],
            &IntentLimits::default(),
        )
        .unwrap();
        let mut tight = IntentLimits::default();
        tight.max_admitted_bytes = audit.admitted_peak_bytes - 1;
        let refused =
            verify_intent(&record, &bytes, &[], &features, &[requirement], &tight).unwrap_err();
        assert_eq!(refused.code, "intent_budget_exceeded");
        assert_eq!(refused.field.as_deref(), Some("max_admitted_bytes"));

        let mut second = constraint;
        second.id = "other-rule".into();
        let two = [constraints[0].clone(), second];
        let many = [FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &two,
            source_bindings: &[],
        }];
        let bad_bytes = b"not json";
        let bad_record = artifact("revisions/r0003/record.json", bad_bytes);
        let mut count_limit = IntentLimits::default();
        count_limit.max_requirements = 1;
        let refused =
            verify_intent(&bad_record, bad_bytes, &[], &many, &[], &count_limit).unwrap_err();
        assert_eq!(refused.code, "intent_budget_exceeded");
        assert_eq!(refused.field.as_deref(), Some("max_requirements"));
    }

    #[test]
    fn source_import_wrapper_and_materializer_keep_exact_relative_origin() {
        let (_bytes, record, constraint, requirement) = declaration_fixture();
        let constraints = [constraint];
        let features = [FeatureIntent {
            id: "f0001",
            protect: true,
            constraints: &constraints,
            source_bindings: &[],
        }];
        assert_eq!(
            materialize_constraints(&record, &features, &IntentLimits::default()).unwrap(),
            vec![requirement]
        );
        let source = br#"{"schema":"3dp/brief/1","interfaces":[],"requirements":[]}"#;
        validate_source(
            IntentKind::Brief,
            Path::new("intent/brief.json"),
            source,
            &IntentLimits::default(),
        )
        .unwrap();
        let malformed = br#"{"schema":"3dp/brief/1","interfaces":{},"requirements":[]}"#;
        let error = validate_source(
            IntentKind::Brief,
            Path::new("intent/brief.json"),
            malformed,
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "intent_invalid");
        let mut cancelled = IntentLimits::default();
        cancelled.cancellation = Some(Arc::new(AtomicBool::new(true)));
        let error = validate_source(
            IntentKind::Brief,
            Path::new("intent/brief.json"),
            source,
            &cancelled,
        )
        .unwrap_err();
        assert_eq!(error.exit_code, 130);
        let mut zero_deadline = IntentLimits::default();
        zero_deadline.max_elapsed_ms = 0;
        let error = validate_source(
            IntentKind::Brief,
            Path::new("intent/brief.json"),
            source,
            &zero_deadline,
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("limits.max_elapsed_ms"));
    }

    #[test]
    fn recipe_npz_selection_is_not_a_native_face_mapping() {
        let recipe_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/recipe/1",
            "protected_features":[{"name":"opening","kind":"opening","intent":"retain passage","selection":{"path":"selection.npz","sha256":"a".repeat(64)}}]
        })).unwrap();
        let recipe = IntentSource {
            artifact: artifact("intent/recipe.json", &recipe_bytes),
            kind: IntentKind::Recipe,
        };
        let source_binding = binding(&recipe, "/protected_features/0", "opening");
        let revision_bytes = serde_json::to_vec(&json!({
            "schema":"3dp/model-revision/1",
            "intent_sources":[recipe.clone()],
            "features":[{"id":"f0001","protect":false,"constraints":[],"source_bindings":[source_binding.clone()]}]
        }))
        .unwrap();
        let revision = artifact("revisions/r0001/record.json", &revision_bytes);
        let requirement = Requirement {
            id: "opening".into(),
            purpose: "Passage".into(),
            class: RequirementClass::HardGeometry,
            feature_ids: vec!["f0001".into()],
            stage: AcceptanceStage::AfterRemoval,
            criterion: Criterion::PreserveOpening {
                minimum_clearance_mm: 1.0,
            },
            evidence_method: "clearance".into(),
            origin: RequirementOrigin {
                document: recipe.artifact.clone(),
                pointer: "/protected_features/0".into(),
                conversation: "source-thread".into(),
            },
            qualification: None,
        };
        let error = verify_intent(
            &revision,
            &revision_bytes,
            &[IntentDocument {
                source: &recipe,
                bytes: &recipe_bytes,
            }],
            &[FeatureIntent {
                id: "f0001",
                protect: false,
                constraints: &[],
                source_bindings: std::slice::from_ref(&source_binding),
            }],
            &[requirement],
            &IntentLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "intent_lost");
        assert_eq!(
            error.field.as_deref(),
            Some("/protected_features/0/selection")
        );
    }

    #[test]
    fn noncarrier_source_pointer_cannot_launder_a_numeric_constraint() {
        let bytes =
            br#"{"schema":"3dp/brief/1","interfaces":[],"requirements":[],"envelope":{"x_mm":5}}"#;
        let source = IntentSource {
            artifact: artifact("intent/brief.json", bytes),
            kind: IntentKind::Brief,
        };
        for (criterion, accepted) in [
            (
                Criterion::Dimension {
                    nominal_mm: 99.0,
                    minimum_mm: 98.0,
                    maximum_mm: 100.0,
                },
                false,
            ),
            (
                Criterion::Qualitative {
                    criterion: "Keep envelope".into(),
                },
                true,
            ),
        ] {
            let constraint = FeatureConstraint {
                id: "envelope".into(),
                purpose: "Envelope".into(),
                class: RequirementClass::HardGeometry,
                stage: AcceptanceStage::AfterFinishing,
                criterion,
                evidence_method: "inspection".into(),
                qualification: None,
                origin: ConstraintOrigin::External {
                    source: RequirementOrigin {
                        document: source.artifact.clone(),
                        pointer: "/envelope/x_mm".into(),
                        conversation: "later-thread".into(),
                    },
                },
            };
            let revision_bytes = serde_json::to_vec(&json!({
                "schema":"3dp/model-revision/1", "intent_sources":[source.clone()],
                "features":[{"id":"f0001","protect":false,"constraints":[constraint.clone()],"source_bindings":[]}]
            })).unwrap();
            let revision = artifact("revisions/r0002/record.json", &revision_bytes);
            let feature = FeatureIntent {
                id: "f0001",
                protect: false,
                constraints: std::slice::from_ref(&constraint),
                source_bindings: &[],
            };
            let requirement = requirement_for(&revision, &feature, 0, &constraint, 0).unwrap();
            let result = verify_intent(
                &revision,
                &revision_bytes,
                &[IntentDocument {
                    source: &source,
                    bytes,
                }],
                &[feature],
                &[requirement],
                &IntentLimits::default(),
            );
            if accepted {
                assert!(result.is_ok());
            } else {
                assert_eq!(result.unwrap_err().code, "intent_lost");
            }
        }
    }

    #[test]
    fn nominal_and_unknown_dimensions_report_existing_mapping_diagnostics() {
        for (dimension, criterion, code) in [
            (
                json!({"unit":"mm","value":6.0}),
                Criterion::NominalDimension { nominal_mm: 6.0 },
                "tolerance_unspecified",
            ),
            (
                json!({"unit":"mm"}),
                Criterion::Qualitative {
                    criterion: "Measure later".into(),
                },
                "dimension_unspecified",
            ),
            (
                json!({"unit":"cm","value":6.0}),
                Criterion::NominalDimension { nominal_mm: 6.0 },
                "unit_mismatch",
            ),
        ] {
            let brief_bytes = serde_json::to_vec(&json!({
                "schema":"3dp/brief/1", "interfaces":[{"id":"shaft","dims":{"diameter":dimension}}], "requirements":[]
            })).unwrap();
            let brief = IntentSource {
                artifact: artifact("intent/brief.json", &brief_bytes),
                kind: IntentKind::Brief,
            };
            let bound = binding(&brief, "/interfaces/0", "shaft");
            let revision_bytes = serde_json::to_vec(&json!({
                "schema":"3dp/model-revision/1", "intent_sources":[brief.clone()],
                "features":[{"id":"f0001","protect":false,"constraints":[],"source_bindings":[bound.clone()]}]
            })).unwrap();
            let revision = artifact("revisions/r0001/record.json", &revision_bytes);
            let requirement = Requirement {
                id: "shaft-diameter".into(),
                purpose: "Fit".into(),
                class: RequirementClass::HardGeometry,
                feature_ids: vec!["f0001".into()],
                stage: AcceptanceStage::AfterFinishing,
                criterion,
                evidence_method: "measure".into(),
                qualification: None,
                origin: RequirementOrigin {
                    document: brief.artifact.clone(),
                    pointer: "/interfaces/0/dims/diameter".into(),
                    conversation: "later-thread".into(),
                },
            };
            let feature = FeatureIntent {
                id: "f0001",
                protect: false,
                constraints: &[],
                source_bindings: std::slice::from_ref(&bound),
            };
            let result = verify_intent(
                &revision,
                &revision_bytes,
                &[IntentDocument {
                    source: &brief,
                    bytes: &brief_bytes,
                }],
                &[feature],
                &[requirement],
                &IntentLimits::default(),
            );
            if code == "unit_mismatch" {
                let error = result.unwrap_err();
                assert_eq!(error.code, "unit_mismatch");
                assert_eq!(error.exit_code, 2);
                continue;
            }
            let audit = result.unwrap();
            assert_eq!(audit.diagnostics.len(), 1);
            assert_eq!(audit.diagnostics[0].feature_id, "f0001");
            assert_eq!(audit.diagnostics[0].code, code);
            assert!(
                audit.diagnostics[0]
                    .message
                    .contains("/interfaces/0/dims/diameter")
            );
        }
    }

    #[test]
    fn declaration_binding_checks_preserved_item_before_publication() {
        let bytes = br#"{"schema":"3dp/brief/1","interfaces":[{"id":"shaft","dims":{}}],"requirements":[]}"#;
        let source = IntentSource {
            artifact: artifact("intent/brief.json", bytes),
            kind: IntentKind::Brief,
        };
        let document = IntentDocument {
            source: &source,
            bytes,
        };
        let good = binding(&source, "/interfaces/0", "shaft");
        validate_bindings_for_declaration(
            &[document],
            std::slice::from_ref(&good),
            &IntentLimits::default(),
        )
        .unwrap();
        for bad in [
            binding(&source, "/protected_features/0", "shaft"),
            binding(&source, "/interfaces/1", "shaft"),
            binding(&source, "/interfaces/0", "other"),
        ] {
            assert_eq!(
                validate_bindings_for_declaration(
                    &[IntentDocument {
                        source: &source,
                        bytes
                    }],
                    &[bad],
                    &IntentLimits::default()
                )
                .unwrap_err()
                .code,
                "intent_lost"
            );
        }
        assert_eq!(
            validate_bindings_for_declaration(&[], &[good], &IntentLimits::default())
                .unwrap_err()
                .code,
            "intent_lost"
        );
        let mut tight = IntentLimits::default();
        tight.max_total_bytes = 1;
        let err = validate_bindings_for_declaration(
            &[IntentDocument {
                source: &source,
                bytes,
            }],
            &[],
            &tight,
        )
        .unwrap_err();
        assert_eq!(err.code, "intent_budget_exceeded");
        assert_eq!(err.exit_code, 2);
    }

    #[test]
    fn pinned_toml_parser_refuses_deep_inline_arrays_and_budget_is_input_error() {
        let mut recipe =
            String::from("schema = \"3dp/recipe/1\"\nprotected_features = []\nextra = ");
        recipe.push_str(&"[".repeat(1000));
        recipe.push('1');
        recipe.push_str(&"]".repeat(1000));
        let source = IntentSource {
            artifact: artifact("intent/recipe.toml", recipe.as_bytes()),
            kind: IntentKind::Recipe,
        };
        let limits = IntentLimits::default();
        let error = validate_source(
            IntentKind::Recipe,
            &source.artifact.path,
            recipe.as_bytes(),
            &limits,
        )
        .unwrap_err();
        assert_eq!(error.code, "intent_invalid");
        assert_eq!(error.exit_code, 2);
        assert!(error.message.contains("recurs"), "{}", error.message);
        assert_eq!(budget("max_requirements").exit_code, 2);
    }
}
