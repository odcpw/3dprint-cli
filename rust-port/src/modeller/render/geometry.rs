use super::*;
use crate::modeller::camera::{cross, dot, norm, sub};
use crate::modeller::mesh::ImportLimits;
use std::collections::BTreeMap;

// Previous attributes/ID (52 bytes) plus a flat original geometric plane (16).
pub(super) const STRIDE: u64 = 68;
const CHUNK_FACES: usize = 32_768;
#[derive(Debug)]
pub(super) struct Geometry {
    pub faces: Arc<[FaceRef]>,
    pub bounds: Option<[[f64; 3]; 2]>,
    pub origin: [f64; 3],
    pub max_abs: [f64; 3],
    pub conversion_error: f64,
    pub cpu_bytes: u64,
    pub appearance_error: Option<ModelError>,
    pub fallback_normals: bool,
}

pub(super) fn build(
    asset: &ModelAsset,
    limits: &RenderLimits,
    start: Instant,
    mut upload: impl FnMut(&[u8], usize) -> ModelResult<()>,
) -> ModelResult<Geometry> {
    let mut triangles = 0usize;
    for object in &asset.objects {
        let mesh = asset.meshes.get(object.mesh).ok_or_else(|| {
            error(
                "invalid_render_asset",
                "objects.mesh",
                "Object refers to an absent mesh",
                2,
            )
        })?;
        triangles = triangles
            .checked_add(mesh.triangles.len())
            .ok_or_else(|| budget("max_triangles", u64::MAX, limits.max_triangles as u64))?;
    }
    enforce(
        "max_triangles",
        triangles as u64,
        limits.max_triangles as u64,
    )?;
    enforce("face_id_capacity", triangles as u64, u32::MAX as u64 - 1)?;
    let cpu_bytes = checked_mul(
        triangles as u64,
        std::mem::size_of::<FaceRef>() as u64,
        "max_cpu_bytes",
    )?;
    // Arc conversion, grouping (including Vec growth/tree nodes), and one chunk
    // coexist at peak. Source asset is caller-owned and validated separately.
    let groups = triangles.min(asset.materials.len().saturating_add(1));
    let peak = checked_mul(cpu_bytes, 2, "max_cpu_bytes")?
        .checked_add(checked_mul(triangles as u64, 16, "max_cpu_bytes")?)
        .and_then(|n| n.checked_add((groups as u64).saturating_mul(256)))
        .and_then(|n| n.checked_add(triangles.min(CHUNK_FACES) as u64 * 3 * STRIDE))
        .ok_or_else(|| budget("max_cpu_bytes", u64::MAX, limits.max_cpu_bytes))?;
    enforce("max_cpu_bytes", peak, limits.max_cpu_bytes)?;
    crate::modeller::import::validate_asset(
        asset,
        &ImportLimits {
            max_source_bytes: u64::MAX,
            max_decoded_bytes: limits.max_cpu_bytes,
            max_vertices: usize::MAX,
            max_triangles: limits.max_triangles,
            max_objects: limits.max_draw_calls,
            max_texture_bytes: u64::MAX,
        },
    )?;
    deadline(start, limits)?;
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    let mut faces = reserved(triangles)?;
    for (oi, object) in asset.objects.iter().enumerate() {
        let mesh = &asset.meshes[object.mesh];
        for (fi, triangle) in mesh.triangles.iter().enumerate() {
            if fi % 4096 == 0 {
                deadline(start, limits)?;
            }
            faces.push(FaceRef {
                object: oi,
                mesh: object.mesh,
                face: fi,
            });
            for &v in triangle {
                let p = point(&object.transform, mesh.positions[v as usize]);
                for axis in 0..3 {
                    low[axis] = low[axis].min(p[axis]);
                    high[axis] = high[axis].max(p[axis]);
                }
            }
        }
    }
    let bounds = if triangles == 0 {
        None
    } else {
        Some([low, high])
    };
    let origin = if triangles == 0 {
        [0.0; 3]
    } else {
        std::array::from_fn(|i| low[i] * 0.5 + high[i] * 0.5)
    };
    let mut result = Geometry {
        faces: faces.into(),
        bounds,
        origin,
        max_abs: [0.0; 3],
        conversion_error: 0.0,
        cpu_bytes,
        appearance_error: None,
        fallback_normals: false,
    };
    let mut face_offset = 0usize;
    for object in &asset.objects {
        let mesh = &asset.meshes[object.mesh];
        // Group without changing face identity; alternating materials must not
        // produce one GPU draw call per face.
        let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (fi, material) in mesh.face_materials.iter().enumerate() {
            if fi % 4096 == 0 {
                deadline(start, limits)?;
            }
            let group = groups
                .entry(
                    material
                        .map(|x| x as usize)
                        .unwrap_or(asset.materials.len()),
                )
                .or_default();
            group
                .try_reserve(1)
                .map_err(|e| error("render_allocation", "max_cpu_bytes", e.to_string(), 3))?;
            group.push(fi);
        }
        let normal_matrix = inverse_transpose(&object.transform);
        for (material, indices) in groups {
            for chunk in indices.chunks(CHUNK_FACES) {
                deadline(start, limits)?;
                let mut bytes = reserved(chunk.len() * 3 * STRIDE as usize)?;
                for &fi in chunk {
                    let triangle = mesh.triangles[fi];
                    let world =
                        triangle.map(|v| point(&object.transform, mesh.positions[v as usize]));
                    let geometric =
                        normalized(cross(sub(world[1], world[0]), sub(world[2], world[0])))
                            .unwrap_or([0.0; 3]);
                    let plane = [
                        geometric[0],
                        geometric[1],
                        geometric[2],
                        -dot(geometric, sub(world[0], origin)),
                    ]
                    .map(|v| v as f32);
                    // Keep the original face/visibility even when its plane is
                    // unresolved. A zero normal makes the fragment write a
                    // negative depth sentinel; readback refuses the observation.
                    let plane = if plane.iter().all(|v| v.is_finite()) {
                        plane
                    } else {
                        [0.0; 4]
                    };
                    for corner in 0..3 {
                        let ci = fi * 3 + corner;
                        let relative = sub(world[corner], origin);
                        let position = relative.map(|v| v as f32);
                        if position.iter().any(|v| !v.is_finite()) {
                            return Err(error(
                                "render_precision",
                                "positions",
                                "World span cannot be represented by camera-relative f32; choose a bounded scene",
                                2,
                            ));
                        }
                        for axis in 0..3 {
                            result.max_abs[axis] = result.max_abs[axis].max(relative[axis].abs());
                        }
                        let quantization =
                            norm(std::array::from_fn(|i| relative[i] - position[i] as f64));
                        result.conversion_error = result.conversion_error.max(quantization);
                        let normal = mesh.corner_normals.as_ref().and_then(|normals| {
                            normal_matrix.and_then(|m| {
                                normalized(std::array::from_fn(|r| dot(m[r], normals[ci])))
                            })
                        });
                        if mesh.corner_normals.is_some() && normal.is_none() {
                            result.fallback_normals = true;
                        }
                        let normal = normal.unwrap_or(geometric).map(|x| x as f32);
                        let uv = mesh
                            .corner_uv0
                            .as_ref()
                            .map(|uv| uv[ci])
                            .unwrap_or([0.0; 2]);
                        let colour = mesh
                            .corner_colours
                            .as_ref()
                            .map(|c| c[ci])
                            .unwrap_or([1.0; 4]);
                        let bad_uv = uv
                            .iter()
                            .any(|x| !(*x as f32).is_finite() || x.abs() > 8_388_608.0);
                        let bad_colour = colour.iter().any(|x| !(0.0..=1.0).contains(x));
                        if (bad_uv || bad_colour) && result.appearance_error.is_none() {
                            result.appearance_error = Some(error(
                                "unsupported_appearance",
                                "corner_attributes",
                                "Source colour needs UVs representable as f32 and linear corner colours within [0,1]; neutral geometry remains available",
                                2,
                            ));
                        }
                        for value in position
                            .into_iter()
                            .chain(normal)
                            .chain(if bad_uv {
                                [0.0; 2]
                            } else {
                                uv.map(|x| x as f32)
                            })
                            .chain(if bad_colour {
                                [1.0; 4]
                            } else {
                                colour.map(|x| x as f32)
                            })
                        {
                            bytes.extend_from_slice(&value.to_le_bytes());
                        }
                        bytes.extend_from_slice(&((face_offset + fi + 1) as u32).to_le_bytes());
                        for value in plane {
                            bytes.extend_from_slice(&value.to_le_bytes());
                        }
                    }
                }
                upload(&bytes, material)?;
            }
        }
        face_offset += mesh.triangles.len();
    }
    if result.conversion_error > limits.max_position_error_mm {
        return Err(error(
            "render_precision",
            "max_position_error_mm",
            format!(
                "Vertex f32 conversion error {} mm exceeds requested {} mm",
                result.conversion_error, limits.max_position_error_mm
            ),
            2,
        ));
    }
    Ok(result)
}

fn point(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| dot([m[r][0], m[r][1], m[r][2]], p) + m[r][3])
}
fn normalized(n: [f64; 3]) -> Option<[f64; 3]> {
    let scale = n.iter().map(|x| x.abs()).fold(0.0, f64::max);
    if scale == 0.0 || !scale.is_finite() {
        return None;
    }
    let n = n.map(|v| v / scale);
    let len = norm(n);
    if !len.is_finite() || len == 0.0 {
        None
    } else {
        Some(n.map(|v| v / len))
    }
}
fn inverse_transpose(m: &Matrix4) -> Option<[[f64; 3]; 3]> {
    // Common scale keeps cofactors finite; final normals are normalized again.
    let scale = m[..3]
        .iter()
        .flat_map(|r| r[..3].iter())
        .map(|x| x.abs())
        .fold(0.0, f64::max);
    if scale == 0.0 {
        return None;
    }
    let cols: [[f64; 3]; 3] = std::array::from_fn(|c| std::array::from_fn(|r| m[r][c] / scale));
    let cofactor = [
        cross(cols[1], cols[2]),
        cross(cols[2], cols[0]),
        cross(cols[0], cols[1]),
    ];
    let det = dot(cols[0], cofactor[0]);
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    Some(std::array::from_fn(|r| {
        std::array::from_fn(|c| cofactor[c][r] * det.signum())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inverse_transpose_preserves_nonuniform_scale_and_reflection() {
        let m = [
            [-2.0, 0.0, 0.0, 3.0],
            [0.0, 4.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let n = inverse_transpose(&m).unwrap();
        let actual = normalized(std::array::from_fn(|r| dot(n[r], [1.0, 1.0, 0.0]))).unwrap();
        let expected = normalized([-0.5, 0.25, 0.0]).unwrap();
        for i in 0..3 {
            assert!((actual[i] - expected[i]).abs() < 1e-12);
        }
        assert_eq!(point(&m, [1.0, 2.0, 3.0]), [1.0, 8.0, 3.0]);
    }
}
