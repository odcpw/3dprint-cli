//! Bounded native import. Canonical conversions are baked into mesh/object data;
//! the source and normalization matrices record provenance, not extra transforms.
pub mod glb;
pub mod stl;

use super::mesh::{
    IDENTITY, ImportLimits, ImportOptions, Matrix4, ModelAsset, ModelError, ModelResult,
};
use std::fs::File;
use std::io::Read;
use std::mem::size_of;
use std::path::Path;

/// Load exact source bytes, canonicalize once, then optionally normalize world height.
/// No source file is modified, including on failure. The caller owns durable storage.
pub fn load_source(
    path: &Path,
    options: &ImportOptions,
) -> ModelResult<(ModelAsset, Vec<u8>, String)> {
    if let Some(height) = options.height_mm {
        if !height.is_finite() || height <= 0.0 {
            return Err(input_error(
                "invalid_height",
                "height_mm must be finite and positive",
                "height_mm",
            ));
        }
    }
    let format = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(format.as_str(), "stl" | "glb") {
        return Err(input_error(
            "unsupported_format",
            "Source must have a .stl or .glb extension",
            "source",
        ));
    }
    let bytes = read_bounded(path, options.limits.max_source_bytes)?;
    let mut asset = match format.as_str() {
        "stl" => stl::parse_stl(&bytes, options)?,
        "glb" => glb::parse_glb(&bytes, options)?,
        _ => unreachable!(),
    };
    validate_asset(&asset, &options.limits)?;
    if asset.normalization != IDENTITY {
        return Err(input_error(
            "already_normalized",
            "Parser returned nonidentity normalization; refusing to apply import normalization twice",
            "normalization",
        ));
    }
    if let Some(height) = options.height_mm {
        normalize_height(&mut asset, height, &options.limits)?;
        validate_asset(&asset, &options.limits)?;
    }
    Ok((asset, bytes, format))
}

fn read_bounded(path: &Path, max_bytes: u64) -> ModelResult<Vec<u8>> {
    let io_error = |e: std::io::Error| {
        let (code, exit_code) = if e.kind() == std::io::ErrorKind::NotFound {
            ("missing_file", 2)
        } else {
            ("source_io", 3)
        };
        let mut error = ModelError::new(
            code,
            format!("Cannot read {}: {e}", path.display()),
            exit_code,
        );
        error.field = Some("source".into());
        if exit_code == 2 {
            error.hint = "Choose an existing source file and retry the import.".into();
        }
        error
    };
    // Check before open so an ordinary FIFO/device cannot block this file importer.
    let metadata = std::fs::metadata(path).map_err(&io_error)?;
    if !metadata.is_file() {
        return Err(input_error(
            "invalid_source",
            "Source must be a regular file",
            "source",
        ));
    }
    check_source_size(metadata.len(), max_bytes)?;
    let mut file = File::open(path).map_err(&io_error)?;
    let metadata = file.metadata().map_err(&io_error)?;
    if !metadata.is_file() {
        return Err(input_error(
            "invalid_source",
            "Opened source is not a regular file",
            "source",
        ));
    }
    check_source_size(metadata.len(), max_bytes)?;
    let length = usize::try_from(metadata.len())
        .map_err(|_| budget_error("Source length cannot fit in address space"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| allocation_error("source bytes"))?;
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        let n = match file.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error(e)),
        };
        if n == 0 {
            break;
        }
        let next = bytes
            .len()
            .checked_add(n)
            .ok_or_else(|| budget_error("Source size overflow"))?;
        check_source_size(next as u64, max_bytes)?;
        bytes
            .try_reserve_exact(n)
            .map_err(|_| allocation_error("source bytes"))?;
        bytes.extend_from_slice(&chunk[..n]);
    }
    Ok(bytes)
}

pub(super) fn check_source_size(actual: u64, limit: u64) -> ModelResult<()> {
    if actual > limit || actual > isize::MAX as u64 {
        Err(budget_error(format!(
            "Source needs {actual} bytes; max_source_bytes is {limit} (also bounded by address space)"
        )))
    } else {
        Ok(())
    }
}

pub(super) fn input_error(code: &str, message: impl Into<String>, field: &str) -> ModelError {
    let mut error = ModelError::new(code, message, 2);
    error.field = Some(field.into());
    error
}

pub(super) fn budget_error(message: impl Into<String>) -> ModelError {
    input_error("import_budget_exceeded", message, "limits")
}

pub(super) fn allocation_error(context: &str) -> ModelError {
    ModelError::new(
        "import_allocation_failed",
        format!("Unable to reserve memory for {context}; lower the import budget or free memory"),
        3,
    )
}

/// Logical decoded storage, including owned metadata, but excluding allocator overhead.
/// Parsers must also preflight their own temporary storage before allocation.
pub(super) struct DecodedBudget {
    used: u64,
    limit: u64,
}

impl DecodedBudget {
    pub(super) fn new(limits: &ImportLimits) -> Self {
        Self {
            used: 0,
            limit: limits.max_decoded_bytes,
        }
    }

    pub(super) fn add(&mut self, count: usize, stride: usize, field: &str) -> ModelResult<()> {
        let bytes = count
            .checked_mul(stride)
            .filter(|n| *n <= isize::MAX as usize)
            .ok_or_else(|| budget_error(format!("Decoded size overflow for {field}")))?;
        self.used = self
            .used
            .checked_add(bytes as u64)
            .ok_or_else(|| budget_error(format!("Decoded total size overflow at {field}")))?;
        if self.used > self.limit {
            return Err(budget_error(format!(
                "Decoded data at {field} needs at least {} bytes; max_decoded_bytes is {}",
                self.used, self.limit
            )));
        }
        Ok(())
    }
}

fn check_matrix(matrix: &Matrix4, field: &str) -> ModelResult<()> {
    if matrix.iter().flatten().any(|x| !x.is_finite()) {
        return Err(input_error(
            "nonfinite_value",
            format!("{field} contains a nonfinite component"),
            field,
        ));
    }
    if matrix[3] != [0.0, 0.0, 0.0, 1.0] {
        return Err(input_error(
            "invalid_transform",
            format!("{field} must be affine, with last row [0, 0, 0, 1]"),
            field,
        ));
    }
    Ok(())
}

fn world_point(transform: &Matrix4, point: [f64; 3]) -> ModelResult<[f64; 3]> {
    let mut result = [0.0; 3];
    for (axis, value) in result.iter_mut().enumerate() {
        *value = transform[axis][0] * point[0]
            + transform[axis][1] * point[1]
            + transform[axis][2] * point[2]
            + transform[axis][3];
        if !value.is_finite() {
            return Err(input_error(
                "nonfinite_value",
                "Object transform overflows a world position",
                "objects.transform",
            ));
        }
    }
    Ok(result)
}

fn check_world_work(asset: &ModelAsset, limits: &ImportLimits) -> ModelResult<()> {
    let mut vertices = 0_usize;
    for (oi, object) in asset.objects.iter().enumerate() {
        let mesh = asset.meshes.get(object.mesh).ok_or_else(|| {
            input_error(
                "invalid_mesh_index",
                format!(
                    "objects[{oi}].mesh={} is outside {} meshes",
                    object.mesh,
                    asset.meshes.len()
                ),
                "objects.mesh",
            )
        })?;
        vertices = vertices.checked_add(mesh.positions.len()).ok_or_else(|| {
            budget_error(format!(
                "Expanded world-vertex work overflows at objects[{oi}] (mesh {})",
                object.mesh
            ))
        })?;
        // The existing vertex ceiling also caps work after expanding instances;
        // sharing a stored mesh must not bypass the import's CPU-work budget.
        if vertices > limits.max_vertices {
            let mut error = budget_error(format!(
                "objects[{oi}] (mesh {}) raises expanded world-vertex work to {vertices}; max_vertices is {}. Reduce instances or explicitly raise this limit",
                object.mesh, limits.max_vertices
            ));
            error.field = Some("limits.max_vertices".into());
            return Err(error);
        }
    }
    Ok(())
}

fn normalize_height(asset: &mut ModelAsset, height: f64, limits: &ImportLimits) -> ModelResult<()> {
    check_world_work(asset, limits)?;
    let mut corners = 0_usize;
    for (oi, object) in asset.objects.iter().enumerate() {
        let count = asset.meshes[object.mesh]
            .triangles
            .len()
            .checked_mul(3)
            .and_then(|count| corners.checked_add(count))
            .ok_or_else(|| {
                budget_error(format!(
                    "Expanded surface-corner work overflows at objects[{oi}]"
                ))
            })?;
        if count > limits.max_vertices {
            let mut error = budget_error(format!(
                "objects[{oi}] raises height-normalization surface-corner work to {count}; max_vertices is {}. Reduce instances or explicitly raise this limit",
                limits.max_vertices
            ));
            error.field = Some("limits.max_vertices".into());
            return Err(error);
        }
        corners = count;
    }
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for object in &asset.objects {
        let mesh = &asset.meshes[object.mesh];
        // Match observation bounds: unused accessor positions are preserved, but
        // do not define the visible surface's requested height.
        for triangle in &mesh.triangles {
            for &index in triangle {
                let z = world_point(&object.transform, mesh.positions[index as usize])?[2];
                low = low.min(z);
                high = high.max(z);
            }
        }
    }
    let extent = high - low;
    if !extent.is_finite() || extent <= 0.0 {
        return Err(input_error(
            "invalid_height_extent",
            "Cannot normalize height: world Z extent is empty, zero or unrepresentable",
            "height_mm",
        ));
    }
    let scale = height / extent;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(input_error(
            "invalid_height_scale",
            "Requested height produces a zero or nonfinite scale",
            "height_mm",
        ));
    }
    let mut normalization = IDENTITY;
    for axis in 0..3 {
        normalization[axis][axis] = scale;
    }
    // Keep shared meshes/instances: pre-multiply their affine transforms exactly once.
    for object in &mut asset.objects {
        for row in &mut object.transform[..3] {
            for value in row {
                *value *= scale;
            }
        }
    }
    asset.normalization = normalization;
    Ok(())
}

fn finite_array<const N: usize>(array: &[[f64; N]], field: &str) -> ModelResult<()> {
    if let Some((index, _)) = array
        .iter()
        .enumerate()
        .find(|(_, row)| row.iter().any(|x| !x.is_finite()))
    {
        return Err(input_error(
            "nonfinite_value",
            format!("{field}[{index}] contains a nonfinite component"),
            field,
        ));
    }
    Ok(())
}

fn check_corners<const N: usize>(
    array: &Option<Vec<[f64; N]>>,
    expected: usize,
    budget: &mut DecodedBudget,
    field: &str,
) -> ModelResult<()> {
    if let Some(array) = array {
        if array.len() != expected {
            return Err(input_error(
                "attribute_length",
                format!(
                    "{field} has {} entries; expected {expected} corners",
                    array.len()
                ),
                field,
            ));
        }
        budget.add(array.len(), size_of::<[f64; N]>(), field)?;
        finite_array(array, field)?;
    }
    Ok(())
}

fn material_budget(
    value: &serde_json::Value,
    depth: usize,
    budget: &mut DecodedBudget,
) -> ModelResult<()> {
    if depth > 128 {
        return Err(input_error(
            "invalid_material",
            "Material definition exceeds 128 nesting levels",
            "materials.definition",
        ));
    }
    // Material's table struct already includes its root Value. Descendant array/map
    // entries own additional Values, each charged once here.
    if depth > 0 {
        budget.add(1, size_of::<serde_json::Value>(), "materials.definition")?;
    }
    match value {
        serde_json::Value::String(text) => budget.add(text.len(), 1, "materials.definition")?,
        serde_json::Value::Array(values) => {
            for value in values {
                material_budget(value, depth + 1, budget)?;
            }
        }
        serde_json::Value::Object(values) => {
            for (key, value) in values {
                budget.add(1, size_of::<String>(), "materials.definition")?;
                budget.add(key.len(), 1, "materials.definition")?;
                material_budget(value, depth + 1, budget)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Check representational integrity and resource limits, without topology repair
/// or qualification. Degenerate, duplicate, open and inconsistently wound faces
/// and singular affine transforms remain inspectable.
pub fn validate_asset(asset: &ModelAsset, limits: &ImportLimits) -> ModelResult<()> {
    if asset.objects.len() > limits.max_objects {
        return Err(budget_error(format!(
            "{} objects exceed max_objects {}",
            asset.objects.len(),
            limits.max_objects
        )));
    }
    check_world_work(asset, limits)?;
    check_matrix(&asset.source_to_mm_z_up, "source_to_mm_z_up")?;
    check_matrix(&asset.normalization, "normalization")?;
    let mut budget = DecodedBudget::new(limits);
    budget.add(1, size_of::<ModelAsset>(), "asset")?;
    budget.add(asset.meshes.len(), size_of::<super::mesh::Mesh>(), "meshes")?;
    budget.add(
        asset.objects.len(),
        size_of::<super::mesh::ModelObject>(),
        "objects",
    )?;
    budget.add(
        asset.materials.len(),
        size_of::<super::mesh::Material>(),
        "materials",
    )?;
    budget.add(
        asset.textures.len(),
        size_of::<super::mesh::Texture>(),
        "textures",
    )?;
    budget.add(
        asset.diagnostics.len(),
        size_of::<super::mesh::Diagnostic>(),
        "diagnostics",
    )?;
    let mut vertices = 0_usize;
    let mut triangles = 0_usize;
    for (mi, mesh) in asset.meshes.iter().enumerate() {
        vertices = vertices
            .checked_add(mesh.positions.len())
            .ok_or_else(|| budget_error("Vertex count overflow"))?;
        triangles = triangles
            .checked_add(mesh.triangles.len())
            .ok_or_else(|| budget_error("Triangle count overflow"))?;
        if vertices > limits.max_vertices || triangles > limits.max_triangles {
            return Err(budget_error(format!(
                "meshes[{mi}] raises totals to {vertices} vertices / {triangles} triangles; limits are {} / {}",
                limits.max_vertices, limits.max_triangles
            )));
        }
        if mesh.positions.len() as u64 > u32::MAX as u64 + 1 {
            return Err(budget_error(format!(
                "meshes[{mi}] exceeds the u32 vertex index space"
            )));
        }
        let prefix = format!("meshes[{mi}]");
        budget.add(mesh.id.len(), 1, &prefix)?;
        budget.add(mesh.positions.len(), size_of::<[f64; 3]>(), &prefix)?;
        budget.add(mesh.triangles.len(), size_of::<[u32; 3]>(), &prefix)?;
        budget.add(mesh.face_materials.len(), size_of::<Option<u32>>(), &prefix)?;
        finite_array(&mesh.positions, &format!("{prefix}.positions"))?;
        for (fi, face) in mesh.triangles.iter().enumerate() {
            if face
                .iter()
                .any(|&index| index as usize >= mesh.positions.len())
            {
                return Err(input_error(
                    "invalid_index",
                    format!(
                        "{prefix}.triangles[{fi}] refers outside {} positions",
                        mesh.positions.len()
                    ),
                    "triangles",
                ));
            }
        }
        let corners = mesh
            .triangles
            .len()
            .checked_mul(3)
            .ok_or_else(|| budget_error("Corner count overflow"))?;
        check_corners(
            &mesh.corner_normals,
            corners,
            &mut budget,
            &format!("{prefix}.corner_normals"),
        )?;
        check_corners(
            &mesh.corner_uv0,
            corners,
            &mut budget,
            &format!("{prefix}.corner_uv0"),
        )?;
        check_corners(
            &mesh.corner_colours,
            corners,
            &mut budget,
            &format!("{prefix}.corner_colours"),
        )?;
        if mesh.face_materials.len() != mesh.triangles.len() {
            return Err(input_error(
                "attribute_length",
                format!("{prefix}.face_materials must have one entry per triangle"),
                "face_materials",
            ));
        }
        for (fi, material) in mesh.face_materials.iter().enumerate() {
            if material.is_some_and(|index| index as usize >= asset.materials.len()) {
                return Err(input_error(
                    "invalid_material_index",
                    format!(
                        "{prefix}.face_materials[{fi}] refers outside {} materials",
                        asset.materials.len()
                    ),
                    "face_materials",
                ));
            }
        }
    }
    for (oi, object) in asset.objects.iter().enumerate() {
        budget.add(object.id.len(), 1, "objects.id")?;
        budget.add(object.name.len(), 1, "objects.name")?;
        let mesh = asset.meshes.get(object.mesh).ok_or_else(|| {
            input_error(
                "invalid_mesh_index",
                format!(
                    "objects[{oi}].mesh={} is outside {} meshes",
                    object.mesh,
                    asset.meshes.len()
                ),
                "objects.mesh",
            )
        })?;
        check_matrix(&object.transform, &format!("objects[{oi}].transform"))?;
        for (vi, &point) in mesh.positions.iter().enumerate() {
            world_point(&object.transform, point).map_err(|mut error| {
                error.message = format!("objects[{oi}], position {vi}: {}", error.message);
                error
            })?;
        }
    }
    for material in &asset.materials {
        budget.add(material.name.len(), 1, "materials.name")?;
        material_budget(&material.definition, 0, &mut budget)?;
    }
    let mut texture_bytes = 0_u64;
    for texture in &asset.textures {
        texture_bytes = texture_bytes
            .checked_add(texture.bytes.len() as u64)
            .ok_or_else(|| budget_error("Texture byte count overflow"))?;
        if texture_bytes > limits.max_texture_bytes {
            return Err(budget_error(format!(
                "Textures need {texture_bytes} bytes; max_texture_bytes is {}",
                limits.max_texture_bytes
            )));
        }
        budget.add(texture.name.len(), 1, "textures.name")?;
        budget.add(texture.mime_type.len(), 1, "textures.mime_type")?;
        budget.add(texture.bytes.len(), 1, "textures.bytes")?;
    }
    for diagnostic in &asset.diagnostics {
        budget.add(diagnostic.code.len(), 1, "diagnostics.code")?;
        budget.add(diagnostic.message.len(), 1, "diagnostics.message")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{Material, Texture};

    fn fixture_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example/cad/opening.stl")
    }

    fn options() -> ImportOptions {
        ImportOptions {
            stl_unit_mm: Some(1.0),
            ..ImportOptions::default()
        }
    }

    fn triangle() -> ModelAsset {
        stl::parse_stl(b"solid open\nfacet normal 0 0 0\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 2\nendloop\nendfacet\nendsolid open\n", &options()).unwrap()
    }

    fn world_bounds(asset: &ModelAsset) -> ([f64; 3], [f64; 3]) {
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        for object in &asset.objects {
            for &point in &asset.meshes[object.mesh].positions {
                let transformed = world_point(&object.transform, point).unwrap();
                for axis in 0..3 {
                    low[axis] = low[axis].min(transformed[axis]);
                    high[axis] = high[axis].max(transformed[axis]);
                }
            }
        }
        (low, high)
    }

    #[test]
    fn load_real_file_returns_identical_source_and_normalizes_once_after_units() {
        let bytes = include_bytes!("../../manufacturing/example/cad/opening.stl");
        let opts = ImportOptions {
            stl_unit_mm: Some(2.0),
            height_mm: Some(20.0),
            ..options()
        };
        let (asset, captured, format) = load_source(&fixture_path(), &opts).unwrap();
        assert_eq!(captured.as_slice(), bytes.as_slice());
        assert_eq!(format, "stl");
        assert_eq!(asset.meshes[0].positions[0], [-10.0, -10.0, 4.0]);
        assert_eq!(asset.source_to_mm_z_up[2][2], 2.0);
        assert_eq!(asset.normalization[2][2], 5.0);
        assert_eq!(asset.objects[0].transform[2][2], 5.0);
        assert_eq!(
            world_bounds(&asset),
            ([-50.0, -50.0, 0.0], [50.0, 50.0, 20.0])
        );
        // Validation/re-serialization never treats provenance as another transform.
        let reopened: ModelAsset =
            serde_json::from_slice(&serde_json::to_vec(&asset).unwrap()).unwrap();
        validate_asset(&reopened, &opts.limits).unwrap();
        assert_eq!(reopened, asset);
        assert_eq!(world_bounds(&reopened), world_bounds(&asset));
    }

    #[test]
    fn load_without_height_keeps_canonical_dimensions_and_identity_normalization() {
        let (asset, _, _) = load_source(&fixture_path(), &options()).unwrap();
        assert_eq!(world_bounds(&asset), ([-5.0, -5.0, 0.0], [5.0, 5.0, 2.0]));
        assert_eq!(asset.normalization, IDENTITY);
        assert_eq!(asset.objects[0].transform, IDENTITY);
    }

    #[test]
    fn height_uses_whole_instance_scene_and_preserves_shared_geometry() {
        let mut asset = triangle();
        let mut second = asset.objects[0].clone();
        second.id = "second instance".into();
        second.transform[2][3] = 6.0;
        asset.objects.push(second);
        let positions = asset.meshes[0].positions.clone();
        normalize_height(&mut asset, 40.0, &ImportLimits::default()).unwrap();
        assert_eq!(asset.meshes.len(), 1);
        assert_eq!(asset.meshes[0].positions, positions);
        assert_eq!(asset.objects[1].mesh, asset.objects[0].mesh);
        assert_eq!(asset.objects[1].transform[2][3], 30.0);
        assert_eq!(asset.normalization[2][2], 5.0);
        assert_eq!(world_bounds(&asset), ([0.0, 0.0, 0.0], [5.0, 5.0, 40.0]));
        validate_asset(&asset, &ImportLimits::default()).unwrap();
    }

    #[test]
    fn height_ignores_unused_positions_but_preserves_their_data() {
        let mut asset = triangle();
        asset.meshes[0].positions[2][2] = 1.0;
        asset.meshes[0].positions.push([0.0, 0.0, 100.0]);
        let retained = asset.meshes[0].clone();
        normalize_height(&mut asset, 20.0, &ImportLimits::default()).unwrap();
        assert_eq!(asset.meshes[0], retained);
        assert_eq!(asset.normalization[2][2], 20.0);
        let transform = &asset.objects[0].transform;
        assert_eq!(
            world_point(transform, asset.meshes[0].positions[0]).unwrap()[2],
            0.0
        );
        assert_eq!(
            world_point(transform, asset.meshes[0].positions[2]).unwrap()[2],
            20.0
        );
        assert_eq!(
            world_point(transform, asset.meshes[0].positions[3]).unwrap()[2],
            2000.0
        );
        validate_asset(&asset, &ImportLimits::default()).unwrap();
    }

    #[test]
    fn invalid_requested_height_is_refused_before_reading_source() {
        for height in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let opts = ImportOptions {
                height_mm: Some(height),
                ..options()
            };
            let error = load_source(Path::new("does-not-exist.stl"), &opts).unwrap_err();
            assert_eq!(error.code, "invalid_height");
            assert_eq!(error.field.as_deref(), Some("height_mm"));
        }
    }

    #[test]
    fn flat_or_empty_geometry_cannot_be_normalized_to_a_positive_height() {
        let mut asset = triangle();
        for point in &mut asset.meshes[0].positions {
            point[2] = 7.0;
        }
        validate_asset(&asset, &ImportLimits::default()).unwrap();
        assert_eq!(
            normalize_height(&mut asset, 10.0, &ImportLimits::default())
                .unwrap_err()
                .code,
            "invalid_height_extent"
        );
        asset.objects.clear();
        assert_eq!(
            normalize_height(&mut asset, 10.0, &ImportLimits::default())
                .unwrap_err()
                .code,
            "invalid_height_extent"
        );
    }

    #[test]
    fn failures_preserve_source_and_file_size_budget_is_checked_before_decode() {
        let path = fixture_path();
        let before = std::fs::read(&path).unwrap();
        let error = load_source(&path, &ImportOptions::default()).unwrap_err();
        assert_eq!(error.code, "missing_stl_units");
        let mut opts = options();
        opts.limits.max_source_bytes = before.len() as u64 - 1;
        let error = load_source(&path, &opts).unwrap_err();
        assert_eq!(error.code, "import_budget_exceeded");
        assert!(error.message.contains("max_source_bytes"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn unsupported_formats_and_nonfiles_have_typed_failures() {
        assert_eq!(
            load_source(Path::new("model.obj"), &options())
                .unwrap_err()
                .code,
            "unsupported_format"
        );
        assert_eq!(
            read_bounded(Path::new(env!("CARGO_MANIFEST_DIR")), 1000)
                .unwrap_err()
                .code,
            "invalid_source"
        );
    }

    #[test]
    fn missing_source_is_located_invalid_input_without_output_mutation() {
        let existing = fixture_path();
        let missing = existing.with_file_name("missing-model-source.stl");
        assert!(!missing.exists());
        let source_before = std::fs::read(&existing).unwrap();
        let directory_entries = || {
            let mut names: Vec<_> = std::fs::read_dir(existing.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let entries_before = directory_entries();

        let error = load_source(&missing, &options()).unwrap_err();

        assert_eq!(error.code, "missing_file");
        assert_eq!(error.exit_code, 2);
        assert_eq!(error.field.as_deref(), Some("source"));
        assert!(error.message.contains(&missing.display().to_string()));
        assert!(!missing.exists());
        assert_eq!(directory_entries(), entries_before);
        assert_eq!(std::fs::read(&existing).unwrap(), source_before);
    }

    #[test]
    fn finite_broken_geometry_and_singular_affine_transforms_remain_inspectable() {
        let mut asset = triangle();
        asset.meshes[0].triangles[0] = [0, 0, 0];
        asset.meshes[0].triangles.push([2, 1, 0]);
        asset.meshes[0].face_materials.push(None);
        asset.meshes[0]
            .corner_normals
            .as_mut()
            .unwrap()
            .extend_from_slice(&[[0.0; 3]; 3]);
        asset.objects[0].transform[0][0] = 0.0;
        let retained = asset.clone();
        validate_asset(&asset, &ImportLimits::default()).unwrap();
        assert_eq!(asset, retained);
    }

    #[test]
    fn invalid_vertex_mesh_and_material_indices_are_located() {
        let mut asset = triangle();
        asset.meshes[0].triangles[0][1] = 3;
        let error = validate_asset(&asset, &ImportLimits::default()).unwrap_err();
        assert_eq!(error.code, "invalid_index");
        assert!(error.message.contains("meshes[0].triangles[0]"));
        let mut asset = triangle();
        asset.objects[0].mesh = 1;
        let error = validate_asset(&asset, &ImportLimits::default()).unwrap_err();
        assert_eq!(error.code, "invalid_mesh_index");
        assert!(error.message.contains("objects[0].mesh"));
        let mut asset = triangle();
        asset.meshes[0].face_materials[0] = Some(0);
        let error = validate_asset(&asset, &ImportLimits::default()).unwrap_err();
        assert_eq!(error.code, "invalid_material_index");
        assert!(error.message.contains("face_materials[0]"));
    }

    #[test]
    fn all_corner_arrays_and_face_material_lengths_are_checked() {
        for which in 0..4 {
            let mut asset = triangle();
            let mesh = &mut asset.meshes[0];
            match which {
                0 => {
                    mesh.corner_normals.as_mut().unwrap().pop();
                }
                1 => mesh.corner_uv0 = Some(vec![[0.0; 2]; 2]),
                2 => mesh.corner_colours = Some(vec![[0.0; 4]; 4]),
                3 => mesh.face_materials.clear(),
                _ => unreachable!(),
            }
            assert_eq!(
                validate_asset(&asset, &ImportLimits::default())
                    .unwrap_err()
                    .code,
                "attribute_length"
            );
        }
    }

    #[test]
    fn all_numeric_attributes_require_finite_components() {
        for which in 0..4 {
            let mut asset = triangle();
            let mesh = &mut asset.meshes[0];
            match which {
                0 => mesh.positions[1][0] = f64::NAN,
                1 => mesh.corner_normals.as_mut().unwrap()[2][2] = f64::INFINITY,
                2 => mesh.corner_uv0 = Some(vec![[0.0, f64::NEG_INFINITY]; 3]),
                3 => mesh.corner_colours = Some(vec![[0.0, 0.0, 0.0, f64::NAN]; 3]),
                _ => unreachable!(),
            }
            assert_eq!(
                validate_asset(&asset, &ImportLimits::default())
                    .unwrap_err()
                    .code,
                "nonfinite_value"
            );
        }
    }

    #[test]
    fn every_transform_requires_finite_affine_values_and_finite_world_results() {
        for which in 0..3 {
            let mut asset = triangle();
            let matrix = match which {
                0 => &mut asset.objects[0].transform,
                1 => &mut asset.normalization,
                _ => &mut asset.source_to_mm_z_up,
            };
            matrix[3][0] = 1.0;
            assert_eq!(
                validate_asset(&asset, &ImportLimits::default())
                    .unwrap_err()
                    .code,
                "invalid_transform"
            );
            let matrix = match which {
                0 => &mut asset.objects[0].transform,
                1 => &mut asset.normalization,
                _ => &mut asset.source_to_mm_z_up,
            };
            matrix[3][0] = 0.0;
            matrix[1][2] = f64::INFINITY;
            assert_eq!(
                validate_asset(&asset, &ImportLimits::default())
                    .unwrap_err()
                    .code,
                "nonfinite_value"
            );
        }
        let mut asset = triangle();
        asset.objects[0].transform[2][2] = f64::MAX;
        let error = validate_asset(&asset, &ImportLimits::default()).unwrap_err();
        assert_eq!(error.code, "nonfinite_value");
        assert!(error.message.contains("objects[0], position 2"));
    }

    #[test]
    fn shared_instances_cannot_bypass_world_vertex_work_limit() {
        let mut asset = triangle();
        let mut instance = asset.objects[0].clone();
        instance.id = "second".into();
        asset.objects.push(instance);
        let mut limits = ImportLimits {
            max_vertices: 6,
            ..ImportLimits::default()
        };
        validate_asset(&asset, &limits).unwrap(); // Three stored vertices, six evaluated.
        limits.max_vertices = 5;
        let error = validate_asset(&asset, &limits).unwrap_err();
        assert_eq!(error.code, "import_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("limits.max_vertices"));
        assert!(error.message.contains("objects[1]"));
        assert!(error.message.contains("work to 6"));
        // The height path does its own preflight before iterating or modifying data.
        let retained = asset.clone();
        assert_eq!(
            normalize_height(&mut asset, 20.0, &limits)
                .unwrap_err()
                .code,
            "import_budget_exceeded"
        );
        assert_eq!(asset, retained);
    }

    #[test]
    fn work_preflight_runs_before_world_arithmetic() {
        let mut asset = triangle();
        let mut instance = asset.objects[0].clone();
        instance.id = "second".into();
        asset.objects.push(instance);
        asset.objects[0].transform[2][2] = f64::MAX; // Would overflow on vertex two.
        let limits = ImportLimits {
            max_vertices: 3,
            ..ImportLimits::default()
        };
        assert_eq!(
            validate_asset(&asset, &limits).unwrap_err().code,
            "import_budget_exceeded"
        );
        assert_eq!(
            normalize_height(&mut asset, 20.0, &limits)
                .unwrap_err()
                .code,
            "import_budget_exceeded"
        );
    }

    #[test]
    fn repeated_faces_are_charged_to_height_surface_work_before_iteration() {
        let mut asset = triangle();
        asset.meshes[0].triangles.push([0, 1, 2]);
        asset.meshes[0].face_materials.push(None);
        asset.meshes[0]
            .corner_normals
            .as_mut()
            .unwrap()
            .extend_from_slice(&[[0.0; 3]; 3]);
        let limits = ImportLimits {
            max_vertices: 3,
            ..ImportLimits::default()
        };
        validate_asset(&asset, &limits).unwrap(); // Stored/world positions fit.
        let retained = asset.clone();
        let error = normalize_height(&mut asset, 20.0, &limits).unwrap_err();
        assert_eq!(error.code, "import_budget_exceeded");
        assert!(error.message.contains("surface-corner work to 6"));
        assert!(error.message.contains("objects[0]"));
        assert_eq!(asset, retained);
    }

    #[test]
    fn validation_counts_total_stored_geometry_including_unused_meshes() {
        let mut asset = triangle();
        let mut unused = asset.meshes[0].clone();
        unused.id = "unused".into();
        asset.meshes.push(unused);
        let limits = ImportLimits {
            max_vertices: 5,
            ..ImportLimits::default()
        };
        assert_eq!(
            validate_asset(&asset, &limits).unwrap_err().code,
            "import_budget_exceeded"
        );
        let limits = ImportLimits {
            max_triangles: 1,
            ..ImportLimits::default()
        };
        assert_eq!(
            validate_asset(&asset, &limits).unwrap_err().code,
            "import_budget_exceeded"
        );
    }

    #[test]
    fn attributes_materials_and_texture_bytes_survive_validation_and_are_budgeted() {
        let mut asset = triangle();
        asset.meshes[0].corner_uv0 = Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        asset.meshes[0].corner_colours = Some(vec![[1.0, 0.0, 0.0, 1.0]; 3]);
        asset.meshes[0].face_materials[0] = Some(0);
        asset.materials.push(Material { name: "kept material".into(), definition: serde_json::json!({"pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.0, 0.0, 1.0]}}) });
        // Validator treats encoded texture payloads as opaque; GLB validates format semantics.
        for name in ["first", "second"] {
            asset.textures.push(Texture {
                name: name.into(),
                mime_type: "image/png".into(),
                bytes: vec![1, 2, 3, 4],
            });
        }
        let retained = asset.clone();
        let mut limits = ImportLimits {
            max_texture_bytes: 8,
            ..ImportLimits::default()
        };
        validate_asset(&asset, &limits).unwrap();
        assert_eq!(asset, retained);
        limits.max_texture_bytes = 7;
        assert_eq!(
            validate_asset(&asset, &limits).unwrap_err().code,
            "import_budget_exceeded"
        );
        limits.max_texture_bytes = 8;
        limits.max_decoded_bytes = 0;
        assert_eq!(
            validate_asset(&asset, &limits).unwrap_err().code,
            "import_budget_exceeded"
        );
    }

    #[test]
    fn metadata_cannot_bypass_decoded_byte_limits() {
        for which in 0..3 {
            let mut asset = triangle();
            match which {
                0 => asset.objects[0].name = "x".repeat(8192),
                1 => asset.materials.push(Material {
                    name: "large".into(),
                    definition: serde_json::json!({"metadata": "x".repeat(8192)}),
                }),
                2 => asset.diagnostics.push(crate::modeller::mesh::Diagnostic {
                    code: "kept".into(),
                    message: "x".repeat(8192),
                }),
                _ => unreachable!(),
            }
            let limits = ImportLimits {
                max_decoded_bytes: 4096,
                ..ImportLimits::default()
            };
            assert_eq!(
                validate_asset(&asset, &limits).unwrap_err().code,
                "import_budget_exceeded"
            );
        }
    }
}
