//! The native document's metadata. Geometry and encoded images live in hashed blobs.
use super::mesh::{Diagnostic, Material, Matrix4, ModelError, ModelObject, ModelResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DOCUMENT_SCHEMA: &str = "3dp/model/1";
pub const REVISION_SCHEMA: &str = "3dp/model-revision/1";
pub const INITIAL_REVISION: &str = "r0001";
/// Bound metadata parsing independently of a mesh's decode budget.
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
/// The material buffer reserves this value for an unassigned face.
pub const NO_MATERIAL: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentType {
    F64,
    U32,
    U64,
    U8,
}

impl ComponentType {
    pub fn byte_width(self) -> u64 {
        match self {
            Self::F64 => 8,
            Self::U32 => 4,
            Self::U64 => 8,
            Self::U8 => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferKind {
    Positions,
    Triangles,
    CornerNormals,
    CornerUv0,
    CornerColours,
    FaceMaterials,
    SelectionFaces,
    SelectionHighlight,
    LineageObjectOffsets,
    LineageOffsets,
    LineageEntries,
    LineageClasses,
    LineageTraceFaces,
    LineageTraceWeights,
    LineageProjectionEntries,
    LineageProjectionValues,
    Source,
    Texture,
}

/// `count` is the number of tuples, not the number of scalar components.
/// Numeric components are packed little-endian with no header or padding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BufferRef {
    pub path: String,
    pub sha256: String,
    pub byte_length: u64,
    pub count: u64,
    pub component_type: ComponentType,
    pub arity: u32,
    pub kind: BufferKind,
}

impl BufferRef {
    pub fn validate(
        &self,
        kind: BufferKind,
        component_type: ComponentType,
        arity: u32,
    ) -> ModelResult<()> {
        if !valid_digest(&self.sha256) || self.path != format!("blobs/{}", self.sha256) {
            return Err(invalid_document(
                "A blob must name exactly blobs/<lowercase SHA-256>.",
            ));
        }
        if self.kind != kind || self.component_type != component_type || self.arity != arity {
            return Err(invalid_document(format!(
                "Incorrect type or arity for {:?} buffer.",
                kind
            )));
        }
        let expected = self
            .count
            .checked_mul(u64::from(arity))
            .and_then(|n| n.checked_mul(component_type.byte_width()))
            .ok_or_else(|| invalid_document("Buffer byte count overflows u64."))?;
        if expected != self.byte_length {
            return Err(invalid_document(
                "Buffer count, arity and byte length disagree.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordRef {
    pub path: String,
    pub sha256: String,
    pub byte_length: u64,
}

impl RecordRef {
    pub fn validate(&self, revision: &str) -> ModelResult<()> {
        if !valid_revision(revision)
            || self.path != format!("revisions/{revision}/record.json")
            || !valid_digest(&self.sha256)
            || self.byte_length == 0
            || self.byte_length > MAX_MANIFEST_BYTES
        {
            return Err(invalid_document(
                "Invalid revision handle, manifest path, hash or size.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentManifest {
    pub schema: String,
    pub document_id: String,
    pub current_revision: String,
    pub revisions: BTreeMap<String, RecordRef>,
    #[serde(default)]
    pub request_outcomes: BTreeMap<String, super::transaction_store::RequestOutcomeRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetCounts {
    pub meshes: u64,
    pub vertices: u64,
    pub triangles: u64,
    pub objects: u64,
    pub materials: u64,
    pub textures: u64,
    pub texture_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRecord {
    /// A provenance label only; reopening never follows this path.
    pub original_path: String,
    pub format: String,
    pub blob: BufferRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeshRecord {
    pub id: String,
    pub positions: BufferRef,
    pub triangles: BufferRef,
    pub corner_normals: Option<BufferRef>,
    pub corner_uv0: Option<BufferRef>,
    pub corner_colours: Option<BufferRef>,
    pub face_materials: BufferRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextureRecord {
    pub name: String,
    pub mime_type: String,
    pub blob: BufferRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionRecord {
    #[serde(default)]
    pub intent_sources: Vec<super::intent::IntentSource>,
    pub schema: String,
    pub document_id: String,
    pub revision: String,
    #[serde(default)]
    pub parent: Option<super::observation::ModelBinding>,
    #[serde(default)]
    pub features: Vec<super::feature::FeatureDeclaration>,
    #[serde(default)]
    pub feature_states: Vec<super::feature::FeatureState>,
    #[serde(default)]
    pub edit: Option<super::transaction_store::EditTrace>,
    /// Exact relation for this geometry, inherited byte-for-byte by semantic
    /// revisions and restored from the target inventory on undo.
    #[serde(default)]
    pub lineage: Option<super::lineage_store::LineageRecord>,
    pub source: SourceRecord,
    pub counts: AssetCounts,
    pub meshes: Vec<MeshRecord>,
    pub objects: Vec<ModelObject>,
    pub materials: Vec<Material>,
    pub textures: Vec<TextureRecord>,
    pub source_to_mm_z_up: Matrix4,
    pub normalization: Matrix4,
    pub diagnostics: Vec<Diagnostic>,
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(crate) fn valid_revision(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('r') else {
        return false;
    };
    // At least four digits; no unbounded filename or noncanonical leading zeroes.
    (4..=20).contains(&digits.len())
        && digits.bytes().all(|c| c.is_ascii_digit())
        && (digits.len() == 4 || !digits.starts_with('0'))
        && digits.parse::<u64>().is_ok_and(|n| n != 0)
}

pub(crate) fn invalid_document(message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("model_document_invalid", message, 1);
    error.hint = "Restore the unchanged document and its referenced files, or reimport the preserved source into a new directory.".into();
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_counts_are_tuples_with_checked_byte_arithmetic() {
        let hash = "a".repeat(64);
        let mut buffer = BufferRef {
            path: format!("blobs/{hash}"),
            sha256: hash,
            byte_length: 72,
            count: 3,
            component_type: ComponentType::F64,
            arity: 3,
            kind: BufferKind::Positions,
        };
        buffer
            .validate(BufferKind::Positions, ComponentType::F64, 3)
            .unwrap();
        buffer.count = u64::MAX;
        assert_eq!(
            buffer
                .validate(BufferKind::Positions, ComponentType::F64, 3)
                .unwrap_err()
                .code,
            "model_document_invalid"
        );
        buffer.count = 2;
        assert!(
            buffer
                .validate(BufferKind::Positions, ComponentType::F64, 3)
                .is_err()
        );
    }

    #[test]
    fn references_reject_traversal_absolute_paths_and_wrong_types() {
        let hash = "a".repeat(64);
        let mut buffer = BufferRef {
            path: format!("blobs/{hash}"),
            sha256: hash.clone(),
            byte_length: 12,
            count: 1,
            component_type: ComponentType::U32,
            arity: 3,
            kind: BufferKind::Triangles,
        };
        for path in [
            "../outside".into(),
            format!("blobs/../{hash}"),
            format!("/blobs/{hash}"),
            format!("blobs\\{hash}"),
        ] {
            buffer.path = path;
            assert!(
                buffer
                    .validate(BufferKind::Triangles, ComponentType::U32, 3)
                    .is_err()
            );
        }
        buffer.path = format!("blobs/{hash}");
        assert!(
            buffer
                .validate(BufferKind::Positions, ComponentType::F64, 3)
                .is_err()
        );
        for revision in ["r0000", "../r0001", "r00001", "r1", "r0001/../../other"] {
            assert!(!valid_revision(revision));
        }
        assert!(valid_revision("r0001"));
        assert!(valid_revision("r10000"));
    }
}
