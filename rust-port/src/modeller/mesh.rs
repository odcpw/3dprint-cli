//! Native modeller interchange: f64 millimetres, Z up, indexed surfaces and corner attributes.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Matrix4 = [[f64; 4]; 4];
pub const IDENTITY: Matrix4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Mesh {
    pub id: String,
    pub positions: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// Corner order is face 0 corner 0..2, face 1 corner 0..2, etc.
    pub corner_normals: Option<Vec<[f64; 3]>>,
    pub corner_uv0: Option<Vec<[f64; 2]>>,
    pub corner_colours: Option<Vec<[f64; 4]>>,
    /// None means no material assignment. Exactly one entry per face.
    pub face_materials: Vec<Option<u32>>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelObject {
    pub id: String,
    pub name: String,
    pub mesh: usize,
    /// Canonical mesh-local to canonical world, row-major, column vectors.
    pub transform: Matrix4,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Material {
    pub name: String,
    pub definition: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Texture {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Diagnostic {
    pub code: String,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelAsset {
    pub meshes: Vec<Mesh>,
    pub objects: Vec<ModelObject>,
    pub materials: Vec<Material>,
    pub textures: Vec<Texture>,
    /// Original-to-canonical conversion, excluding an optional normalization transform.
    pub source_to_mm_z_up: Matrix4,
    /// Provenance only: this normalization is already applied to object transforms.
    pub normalization: Matrix4,
    pub diagnostics: Vec<Diagnostic>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportLimits {
    pub max_source_bytes: u64,
    pub max_decoded_bytes: u64,
    pub max_vertices: usize,
    pub max_triangles: usize,
    pub max_objects: usize,
    pub max_texture_bytes: u64,
}
impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 256 * 1024 * 1024,
            max_decoded_bytes: 1024 * 1024 * 1024,
            max_vertices: 6_000_000,
            max_triangles: 5_000_000,
            max_objects: 10_000,
            max_texture_bytes: 128 * 1024 * 1024,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Required for STL; GLB defines its own metres/Y-up convention.
    pub stl_unit_mm: Option<f64>,
    pub height_mm: Option<f64>,
    pub limits: ImportLimits,
}
/// One read-only or corrective command an agent can run after a refusal; carried into the
/// envelope's `recovery[]` in place of the generic default when present.
#[derive(Debug, Clone, Serialize)]
pub struct ModelRecovery {
    pub argv: Vec<String>,
    pub effect: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct ModelError {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub field: Option<String>,
    pub hint: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recovery: Vec<ModelRecovery>,
    /// Located refusal data (for example ranked part alternatives) that the CLI returns as the
    /// payload of a refusal; `None` for ordinary errors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}
impl ModelError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            field: None,
            hint: "Inspect the input, declared units and resource budget.".into(),
            recovery: Vec::new(),
            details: None,
        }
    }
}
impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ModelError {}
pub type ModelResult<T> = Result<T, ModelError>;
