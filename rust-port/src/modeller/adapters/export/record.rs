//! Hash-bound, model-root-relative checked export record shared with FSlicer.
use crate::{evidence::Artifact, manufacturing::Requirement, modeller::observation::ModelBinding};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EXPORT_SCHEMA: &str = "3dp/model-export/1";

/// Every Artifact path is relative to the native model document, including the
/// request preserved in this export. The record does not bind its own digest.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRecord {
    pub schema: String,
    pub model: ModelBinding,
    pub source_revision: Artifact,
    pub request: Artifact,
    pub mesh: Artifact,
    pub format: String,
    pub triangles: u64,
    pub geometry_sha256: String,
    pub bounds_mm: [[f64; 3]; 2],
    pub source_check: Artifact,
    pub reopened_check: Artifact,
    pub feature_map: Artifact,
    pub codec: Value,
    pub intent_audit: Value,
    pub requirements: Vec<Requirement>,
    pub implementation_sha256: String,
    pub resource: Value,
    /// Checked geometry is distinct from manufacturing or physical acceptance.
    pub manufacturing_checks: String,
}
