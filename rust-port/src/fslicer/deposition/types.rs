use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// All coordinates are millimetres in the fixed, right-handed plate frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PointMm(pub [f64; 3]);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundsMm {
    pub min: PointMm,
    pub max: PointMm,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectRole {
    FinishedModel,
    SacrificialPin,
    GeneratedSupport,
    Auxiliary,
}

/// Declared source identity, never inferred from a donor's wall/support label.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectIdentity {
    pub id: String,
    pub instance_id: String,
    pub role: ObjectRole,
    pub geometry_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    Qidi,
    Prusa,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_input_bytes: u64,
    pub max_document_bytes: u64,
    pub max_lines: usize,
    pub max_line_bytes: usize,
    pub max_events: usize,
    pub max_spans: usize,
    pub max_features: usize,
    pub max_memberships: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024 * 1024,
            max_document_bytes: 256 * 1024 * 1024,
            max_lines: 1_000_000,
            max_line_bytes: 16_384,
            max_events: 1_000_000,
            max_spans: 2_000_000,
            max_features: 4096,
            max_memberships: 2_000_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportOptions {
    pub dialect: Dialect,
    /// Exact upstream implementation/profile identities, if known. Missing stays missing.
    pub donor_implementation: Option<String>,
    pub profile_sha256: BTreeMap<String, String>,
    /// Diameter is a declared command-conversion input, not a material measurement.
    #[serde(deserialize_with = "tool_diameters")]
    pub filament_diameter_mm: BTreeMap<u32, f64>,
    /// Exact emitted object names -> declared identities. No name heuristics.
    pub object_bindings: BTreeMap<String, ObjectIdentity>,
    pub arc_step_mm: f64,
    pub arc_chord_error_mm: f64,
    pub limits: Limits,
}

// JSON object keys are strings. Decode that wire type explicitly rather than
// relying on serde_json's numeric MapKeyDeserializer: internally tagged enums
// first buffer their contents and no longer provide that JSON-specific adapter.
// Serialization remains the ordinary u32-keyed map ("0", "1", ...).
fn tool_diameters<'de, D>(deserializer: D) -> Result<BTreeMap<u32, f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct ToolMap;
    impl<'de> serde::de::Visitor<'de> for ToolMap {
        type Value = BTreeMap<u32, f64>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("filament diameters keyed by canonical decimal u32 tool IDs")
        }
        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            use serde::de::Error;
            let mut result = BTreeMap::new();
            while let Some((key, diameter)) = map.next_entry::<String, f64>()? {
                let tool = key
                    .parse::<u32>()
                    .map_err(|_| A::Error::custom("invalid tool ID"))?;
                if key != tool.to_string() || result.insert(tool, diameter).is_some() {
                    return Err(A::Error::custom("duplicate or noncanonical tool ID"));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(ToolMap)
}
impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            dialect: Dialect::Generic,
            donor_implementation: None,
            profile_sha256: BTreeMap::new(),
            filament_diameter_mm: BTreeMap::new(),
            object_bindings: BTreeMap::new(),
            arc_step_mm: 0.5,
            arc_chord_error_mm: 0.01,
            limits: Limits::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionKind {
    DonorWidth,
    ExtrusionHeight,
    StratumHeight,
    DesiredWidth,
    DesiredExtrusionHeight,
    PlannedStratumHeight,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DimensionAnnotation {
    pub value_mm: f64,
    pub kind: DimensionKind,
    pub source_line: usize,
    pub source_key: String,
}

/// Imported modal annotations. None is unknown; stratum height is NOT bead height.
/// These describe donor commands, never desired geometry or a measured underside.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalProfile {
    pub width: Option<DimensionAnnotation>,
    pub extrusion_height: Option<DimensionAnnotation>,
    pub stratum_height: Option<DimensionAnnotation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtrusionRole {
    Model,
    Bridge,
    Support,
    SupportInterface,
    Auxiliary,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volumes {
    pub desired_mm3: Option<f64>,
    /// Signed commanded actuator volume (negative for retraction), after M221.
    pub commanded_mm3: Option<f64>,
    /// Command accounting after retract recovery; NOT simulated delivered matter.
    pub deposited_command_mm3: Option<f64>,
    pub simulated_delivered_mm3: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Timing {
    OrderedState,
    Motion {
        duration_s: Option<f64>,
    },
    Dwell {
        seconds: f64,
    },
    Barrier {
        reason: String,
        duration_s: Option<f64>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventKind {
    Motion,
    Extruder {
        filament_delta_mm: Option<f64>,
        recovered_mm: Option<f64>,
    },
    ToolChange {
        from: Option<u32>,
        to: u32,
    },
    State {
        command: String,
        parameters: BTreeMap<String, f64>,
        raw_arguments: String,
    },
    Temperature {
        heater: String,
        tool: Option<u32>,
        target_c: f64,
        wait: bool,
        cooling: bool,
    },
    Fan {
        channel: u32,
        fraction: f64,
    },
    Wait {
        condition: String,
    },
    Annotation {
        key: String,
        value: String,
    },
    Opaque {
        command: String,
        raw_arguments: String,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureMembership {
    pub feature_id: String,
    /// Fraction of THIS straight span; not a command's aggregate bounds.
    pub start_fraction: f64,
    pub end_fraction: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionSpan {
    pub start: PointMm,
    pub end: PointMm,
    pub volumes: Volumes,
    pub memberships: Vec<FeatureMembership>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeometryStatus {
    Known,
    Unresolved,
    NotApplicable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub source_line: Option<usize>,
    /// Exact code before its trailing semicolon comment, including opaque args.
    pub raw_command: Option<String>,
    pub kind: EventKind,
    pub timing: Timing,
    pub tool: Option<u32>,
    pub object_id: Option<String>,
    pub donor_object: Option<String>,
    pub donor_role: Option<String>,
    pub extrusion_role: ExtrusionRole,
    pub layer: usize,
    pub stratum: Option<Stratum>,
    pub material_id: Option<String>,
    pub profile: LocalProfile,
    pub feed_mm_s: Option<f64>,
    pub volumes: Volumes,
    pub spans: Vec<MotionSpan>,
    pub geometry_status: GeometryStatus,
    /// Ordered opaque actions can invalidate execution assumptions without erasing
    /// the subsequent explicit nominal command geometry.
    pub execution_uncertain: bool,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoverageRule {
    Region,
    Model {
        minimum_path_mm: f64,
    },
    SacrificialContact {
        model_object_id: String,
        model_feature_id: String,
        minimum_path_mm: f64,
    },
    /// One actual pin selector may be associated with several explicit model
    /// features. Nominal pin-path presence is still checked once for this
    /// selector; each model/pin footprint is rederived by FS04/FS06.
    SacrificialContacts {
        associations: Vec<ContactAssociation>,
        minimum_path_mm: f64,
    },
    Empty {
        forbidden_roles: Vec<ObjectRole>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactAssociation {
    pub model_object_id: String,
    pub model_feature_id: String,
}

/// Revision-bound plate-frame selectors supplied independently of command labels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureSelector {
    pub id: String,
    pub object_id: String,
    pub geometry_sha256: String,
    pub bounds: BoundsMm,
    pub rule: CoverageRule,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureSet {
    pub features: Vec<FeatureSelector>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoverageReport {
    pub checked_features: usize,
    pub covered_path_mm: BTreeMap<String, f64>,
    pub unresolved: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stratum {
    pub id: String,
    pub top_z_mm: f64,
    pub height_mm: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CrossSection {
    RoundedRectangle,
    DeclaredArea { area_mm2: f64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesiredBead {
    pub width_mm: f64,
    pub height_mm: f64,
    pub cross_section: CrossSection,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePath {
    pub id: String,
    pub object_id: String,
    pub material_id: String,
    pub tool: u32,
    pub role: ExtrusionRole,
    pub stratum: Stratum,
    pub points: Vec<PointMm>,
    pub bead: DesiredBead,
    pub desired_volume_mm3: f64,
    pub memberships: Vec<Vec<FeatureMembership>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    pub before: String,
    pub after: String,
    pub reason: String,
}
