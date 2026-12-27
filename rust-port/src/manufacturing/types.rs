//! Serializable input vocabulary. All distances are millimetres; declarations
//! here are intent, never a measurement or geometry qualification.
use crate::evidence::Artifact;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type Transform = [[f64; 4]; 4];
pub const IDENTITY: Transform = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

#[derive(Debug, Clone)]
pub struct PlanOptions {
    pub workspace: PathBuf,
    pub request: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceSource {
    Engineered {
        brief: Artifact,
        cad: Artifact,
        export_index: usize,
    },
    Artwork {
        job: Artifact,
        candidate_record: Artifact,
        source_to_nominal: Transform,
    },
    Model {
        export_record: Artifact,
    },
    Scene {
        export_record: Artifact,
        feature_records: Vec<Artifact>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    Engineered,
    Artwork,
    Scene,
    Model,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Geometry {
    pub artifact: Artifact,
    pub units: String,
    /// Transform from the bound artifact's CURRENT coordinates to part space.
    /// Artwork source_to_nominal is history already baked into this artifact,
    /// and must never be multiplied in again.
    pub source_to_part: Transform,
    pub part_to_plate: Transform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceStage {
    Design,
    DepositedPath,
    AsPrinted,
    AfterRemoval,
    AfterFinishing,
    Assembled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishedTarget {
    pub geometry: Geometry,
    pub acceptance_stage: AcceptanceStage,
    pub assembly_datums: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectRole {
    FinishedModel,
    SacrificialPin,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManufacturingObject {
    pub id: String,
    pub instance_id: String,
    pub role: ObjectRole,
    pub geometry: Geometry,
    pub material_id: String,
    pub pin_contacts: Vec<PinContact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinContact {
    pub model_feature: String,
    pub pin_feature: String,
    pub gap_mm: f64,
    pub removal_stage: AcceptanceStage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Selector {
    /// A declared spatial region, not a claim that all of it is a mesh surface.
    Bounds {
        min_mm: [f64; 3],
        max_mm: [f64; 3],
    },
    /// Indices are meaningful only on the bound mesh revision. Import validates
    /// their geometric coverage; freezing does not invent that proof.
    Faces {
        indices: Vec<u64>,
    },
    SavedSelection {
        record: Artifact,
        #[serde(default)]
        triangles: Option<Artifact>,
    },
    SceneObjects {
        names: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum FeatureMapping {
    Direct {
        geometry: Geometry,
        selector: Selector,
    },
    /// The semantic ID survives remesh; its old selector explicitly does not.
    UnresolvedRemesh {
        previous_geometry: Artifact,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Feature {
    pub id: String,
    pub object_id: String,
    pub description: String,
    pub lineage: Vec<String>,
    pub mapping: FeatureMapping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementClass {
    /// Preserve as a hard requirement; this class alone never establishes
    /// geometric/numeric evaluability or a measured outcome. For qualitative
    /// brief carriers, functional/aesthetic/regulatory kind stays authoritative
    /// in the hash-bound source origin and must govern downstream evaluation.
    HardGeometry,
    QualifiedProcess,
    AdvisoryPrediction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Criterion {
    /// Nominal source dimension with explicitly unspecified tolerance.
    NominalDimension {
        nominal_mm: f64,
    },
    Dimension {
        nominal_mm: f64,
        minimum_mm: f64,
        maximum_mm: f64,
    },
    PreserveOpening {
        minimum_clearance_mm: f64,
    },
    Qualitative {
        criterion: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequirementOrigin {
    pub document: Artifact,
    /// JSON pointer in an existing brief, recipe or scene document. A semantic
    /// declaration is preserved verbatim; it is not inferred from prose.
    pub pointer: String,
    pub conversation: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub id: String,
    pub purpose: String,
    pub class: RequirementClass,
    pub feature_ids: Vec<String>,
    pub stage: AcceptanceStage,
    pub criterion: Criterion,
    pub evidence_method: String,
    pub origin: RequirementOrigin,
    /// Required for qualified process constraints; identifies scope evidence,
    /// without elevating the declaration into a physical pass.
    pub qualification: Option<Artifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignFreedom {
    pub feature_ids: Vec<String>,
    pub parameter: String,
    pub minimum: f64,
    pub maximum: f64,
    pub unit: String,
    pub topology_changes_allowed: bool,
    pub prohibited_changes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileIdentity {
    pub id: String,
    pub profile: Artifact,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceBudget {
    pub memory_bytes: u64,
    pub wall_time_seconds: u64,
    pub max_candidates: u32,
    pub max_input_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixedSlabs {
    pub origin_z_mm: f64,
    pub height_mm: f64,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerProfile {
    Machine,
    Process,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerValueRef {
    pub profile: LayerProfile,
    /// JSON pointer into the already bound profile; the value is millimetres.
    pub pointer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinFinalLayer {
    Refuse,
    MergePrevious,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileLayerPolicy {
    pub first_height: LayerValueRef,
    pub regular_height: LayerValueRef,
    pub minimum_height: LayerValueRef,
    pub maximum_height: LayerValueRef,
    pub snap_within_accuracy: bool,
    pub thin_final_layer: ThinFinalLayer,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub schema: String,
    pub family_id: String,
    pub source: WorkspaceSource,
    pub finished_target: FinishedTarget,
    pub objects: Vec<ManufacturingObject>,
    pub features: Vec<Feature>,
    pub requirements: Vec<Requirement>,
    pub design_freedom: Vec<DesignFreedom>,
    pub machine: ProfileIdentity,
    pub material: ProfileIdentity,
    pub process: ProfileIdentity,
    pub resources: ResourceBudget,
    pub slabs: FixedSlabs,
    /// Without this policy, slabs describe geometry sampling only.
    #[serde(default)]
    pub layer_policy: Option<ProfileLayerPolicy>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelExportBinding {
    pub export_record: Artifact,
    /// Bound declared count for selector range checks; geometry is imported independently.
    pub triangles: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBinding {
    pub layout: WorkspaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_export: Option<ModelExportBinding>,
    pub records: Vec<Artifact>,
    pub accepted_nominal: Artifact,
    pub source_to_nominal: Transform,
    pub declared_geometry_checks_passed: Option<bool>,
    pub scene_objects: Vec<String>,
    pub scene_features: std::collections::BTreeMap<String, Vec<String>>,
    pub intent_documents: Vec<Artifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MappingDiagnostic {
    pub feature_id: String,
    pub code: String,
    pub message: String,
    pub hint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureBounds {
    pub feature_id: String,
    /// Eight transformed corners, rather than a misleading rotated AABB.
    pub plate_corners_mm: [[f64; 3]; 8],
}
