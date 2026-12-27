//! Located world-mm measurements on a caller-built index of the same asset.
//! Sections are triangle-soup intersections, not closed contours or solids.
use super::{Work, budget, invalid};
use crate::modeller::{
    camera::{dot, finite, norm, normalized_plane, sub, unit},
    mesh::{ModelAsset, ModelError, ModelResult},
    section::{
        self, SectionDiagnostic, SectionDiagnosticKind, SectionOptions, SectionReport,
        SectionSegment,
    },
    spatial::{FaceRef, SpatialIndex},
};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

const FRAME: &str = "world_mm";
const PRECISION_SCOPE: &str = "Numerical roundoff is estimated, not bounded; these dimensions do not certify a global minimum or physical fit.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PointRef {
    World {
        point_mm: [f64; 3],
    },
    /// Finite weights in [0,1], summing within 1e-12 of one. Accepted weights
    /// are normalized, then interpolated in mesh-local coordinates before one
    /// object transform. No out-of-triangle extrapolation is accepted.
    FaceBarycentric {
        face: FaceRef,
        barycentric: [f64; 3],
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DistanceTarget {
    Point {
        point: PointRef,
    },
    Axis {
        origin: PointRef,
        direction: [f64; 3],
    },
    /// dot(normal, point) + offset = 0; the coefficient scale is immaterial.
    Plane {
        equation: [f64; 4],
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DistanceOptions {
    pub source: PointRef,
    pub target: DistanceTarget,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DistanceMethod {
    PointToPoint,
    PointToAxis,
    SignedPointToPlane,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocatedPoint {
    pub handle: PointRef,
    pub world_mm: [f64; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct DistanceReport {
    pub frame: &'static str,
    pub method: DistanceMethod,
    pub source: LocatedPoint,
    pub target: DistanceTarget,
    pub closest_on_target_mm: [f64; 3],
    pub distance_mm: f64,
    /// Only point-to-plane has an orientation and signed distance.
    pub signed_distance_mm: Option<f64>,
    pub numerical_error_estimate_mm: f64,
    pub numerically_unresolved: bool,
    pub precision_scope: &'static str,
}

fn numerical(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("measure_numerical_ambiguity", message, 2);
    error.field = Some(field.into());
    error.hint =
        "Use a better-conditioned local frame or geometry; retain this measurement as unknown."
            .into();
    error
}

fn world_face_point(
    asset: &ModelAsset,
    face: FaceRef,
    barycentric: [f64; 3],
) -> ModelResult<[f64; 3]> {
    let object = asset
        .objects
        .get(face.object)
        .ok_or_else(|| invalid("source.face", format!("No object at {face:?}")))?;
    if object.mesh != face.mesh {
        return Err(invalid(
            "source.face",
            format!("Mesh identity disagrees at {face:?}"),
        ));
    }
    let mesh = asset
        .meshes
        .get(face.mesh)
        .ok_or_else(|| invalid("source.face", format!("No mesh at {face:?}")))?;
    let triangle = mesh
        .triangles
        .get(face.face)
        .ok_or_else(|| invalid("source.face", format!("No face at {face:?}")))?;
    let sum = (barycentric[0] + barycentric[1]) + barycentric[2];
    if barycentric
        .iter()
        .any(|w| !w.is_finite() || !(0.0..=1.0).contains(w))
        || !sum.is_finite()
        || (sum - 1.0).abs() > 1e-12
    {
        return Err(invalid(
            "barycentric",
            format!("{face:?}: weights must be finite, in [0,1], and sum to one"),
        ));
    }
    if object
        .transform
        .iter()
        .flatten()
        .any(|value| !value.is_finite())
        || object.transform[3] != [0.0, 0.0, 0.0, 1.0]
    {
        return Err(invalid(
            "source.face",
            format!("Invalid affine transform at {face:?}"),
        ));
    }
    let mut local_points = [[0.0; 3]; 3];
    for (corner, &vertex) in triangle.iter().enumerate() {
        let local = mesh
            .positions
            .get(vertex as usize)
            .ok_or_else(|| invalid("source.face", format!("Invalid vertex index at {face:?}")))?;
        if !finite(*local) {
            return Err(invalid(
                "source.face",
                format!("Nonfinite vertex at {face:?}"),
            ));
        }
        local_points[corner] = *local;
    }
    // Normalization removes a permitted sum residual before the object translation
    // can amplify it. Anchoring at vertex 0 keeps large world coordinates out of
    // the interpolation. Source conversion/normalization history is not reapplied.
    let w1 = barycentric[1] / sum;
    let w2 = barycentric[2] / sum;
    let local_point: [f64; 3] = std::array::from_fn(|axis| {
        local_points[0][axis]
            + w1 * (local_points[1][axis] - local_points[0][axis])
            + w2 * (local_points[2][axis] - local_points[0][axis])
    });
    if !finite(local_point) {
        return Err(numerical(
            "barycentric",
            format!("Unrepresentable point at {face:?}"),
        ));
    }
    let point: [f64; 3] = std::array::from_fn(|row| {
        let m = object.transform[row];
        m[0] * local_point[0] + m[1] * local_point[1] + m[2] * local_point[2] + m[3]
    });
    if !finite(point) {
        return Err(numerical(
            "source.face",
            format!("Unrepresentable world point at {face:?}"),
        ));
    }
    Ok(point)
}

fn locate(asset: &ModelAsset, handle: &PointRef, work: &mut Work<'_>) -> ModelResult<[f64; 3]> {
    work.step(1)?;
    match handle {
        PointRef::World { point_mm } if finite(*point_mm) => Ok(*point_mm),
        PointRef::World { .. } => Err(invalid("point_mm", "World point must be finite")),
        PointRef::FaceBarycentric { face, barycentric } => {
            world_face_point(asset, *face, *barycentric)
        }
    }
}

fn finite_result(field: &str, point: [f64; 3]) -> ModelResult<[f64; 3]> {
    if finite(point) {
        Ok(point)
    } else {
        Err(numerical(
            field,
            "World-coordinate result is unrepresentable",
        ))
    }
}

/// World-space point/axis/plane distance without building a spatial index.
pub fn distance(
    asset: &ModelAsset,
    options: &DistanceOptions,
    work: &mut Work<'_>,
) -> ModelResult<DistanceReport> {
    work.check()?;
    let source_mm = locate(asset, &options.source, work)?;
    let (method, closest, signed, distance_mm) = match &options.target {
        DistanceTarget::Point { point } => {
            let target_mm = locate(asset, point, work)?;
            let distance_mm = norm(finite_result("distance", sub(source_mm, target_mm))?);
            (DistanceMethod::PointToPoint, target_mm, None, distance_mm)
        }
        DistanceTarget::Axis { origin, direction } => {
            let origin_mm = locate(asset, origin, work)?;
            let axis =
                unit(*direction, "direction").map_err(|e| invalid("direction", e.message))?;
            let delta = finite_result("axis", sub(source_mm, origin_mm))?;
            let along = dot(delta, axis);
            if !along.is_finite() {
                return Err(numerical("axis", "Axis projection is unrepresentable"));
            }
            let closest = finite_result(
                "axis",
                std::array::from_fn(|k| origin_mm[k] + along * axis[k]),
            )?;
            let perpendicular =
                finite_result("axis", std::array::from_fn(|k| delta[k] - along * axis[k]))?;
            (
                DistanceMethod::PointToAxis,
                closest,
                None,
                norm(perpendicular),
            )
        }
        DistanceTarget::Plane { equation } => {
            let plane = normalized_plane(*equation).map_err(|e| invalid("equation", e.message))?;
            let signed = dot([plane[0], plane[1], plane[2]], source_mm) + plane[3];
            if !signed.is_finite() {
                return Err(numerical(
                    "plane",
                    "Signed plane distance is unrepresentable",
                ));
            }
            let closest = finite_result(
                "plane",
                std::array::from_fn(|k| source_mm[k] - signed * plane[k]),
            )?;
            (
                DistanceMethod::SignedPointToPlane,
                closest,
                Some(signed),
                signed.abs(),
            )
        }
    };
    if !distance_mm.is_finite() {
        return Err(numerical("distance", "Distance is unrepresentable"));
    }
    let scale = source_mm
        .iter()
        .chain(closest.iter())
        .map(|x| x.abs())
        .fold(distance_mm, f64::max);
    let numerical_error_estimate_mm = 64.0 * f64::EPSILON * scale;
    work.check()?;
    Ok(DistanceReport {
        frame: FRAME,
        method,
        source: LocatedPoint {
            handle: options.source.clone(),
            world_mm: source_mm,
        },
        target: options.target.clone(),
        closest_on_target_mm: closest,
        distance_mm,
        signed_distance_mm: signed,
        numerical_error_estimate_mm,
        numerically_unresolved: distance_mm <= numerical_error_estimate_mm,
        precision_scope: PRECISION_SCOPE,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalSectionOptions {
    pub plane: [f64; 4],
    pub center: PointRef,
    pub radius_mm: f64,
    #[serde(default)]
    pub section_options: SectionOptions,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalSectionSegment {
    pub face: FaceRef,
    /// Full triangle-plane segment before the circular local crop.
    pub source_endpoints_mm: [[f64; 3]; 2],
    pub endpoints_mm: [[f64; 3]; 2],
    pub length_mm: f64,
    pub clipped_to_radius: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalSectionDiagnostic {
    pub face: FaceRef,
    pub kind: SectionDiagnosticKind,
    pub point_mm: Option<[f64; 3]>,
}

#[derive(Debug, Serialize)]
pub struct LocalSectionReport {
    pub frame: &'static str,
    pub method: &'static str,
    pub plane: [f64; 4],
    pub center: LocatedPoint,
    pub radius_mm: f64,
    pub tolerance_mm: f64,
    pub triangles_checked: usize,
    pub full_plane_segments: usize,
    pub outside_segments: usize,
    pub unresolved_clips: usize,
    pub source_diagnostic_count: usize,
    pub diagnostic_examples: Vec<LocalSectionDiagnostic>,
    pub segments: Vec<LocalSectionSegment>,
    pub local_coverage_uncertain: bool,
    pub interpretation: &'static str,
}

enum Clip {
    Outside,
    Unresolved,
    Inside([[f64; 3]; 2], bool, f64),
}

fn disk_clip(endpoints: [[f64; 3]; 2], center: [f64; 3], radius: f64) -> Clip {
    let delta = sub(endpoints[1], endpoints[0]);
    let offset = sub(endpoints[0], center);
    if !finite(delta) || !finite(offset) {
        return Clip::Unresolved;
    }
    let scale = delta
        .iter()
        .chain(offset.iter())
        .map(|x| x.abs())
        .fold(radius, f64::max);
    let v = delta.map(|x| x / scale);
    let w = offset.map(|x| x / scale);
    let r = radius / scale;
    let a = dot(v, v);
    let b = 2.0 * dot(w, v);
    let c = dot(w, w) - r * r;
    if !a.is_finite() || !b.is_finite() || !c.is_finite() || a == 0.0 {
        return Clip::Unresolved;
    }
    let discriminant = b * b - 4.0 * a * c;
    let uncertainty = 64.0 * f64::EPSILON * (b * b + (4.0 * a * c).abs());
    if !discriminant.is_finite() || !uncertainty.is_finite() {
        return Clip::Unresolved;
    }
    if discriminant < -uncertainty {
        return Clip::Outside;
    }
    if discriminant <= uncertainty {
        return Clip::Unresolved; // Tangency cannot create a measured length.
    }
    let root = discriminant.sqrt();
    let lower = ((-b - root) / (2.0 * a)).max(0.0);
    let upper = ((-b + root) / (2.0 * a)).min(1.0);
    if lower >= upper {
        return Clip::Outside;
    }
    let clipped = [
        std::array::from_fn(|k| endpoints[0][k] + lower * delta[k]),
        std::array::from_fn(|k| endpoints[0][k] + upper * delta[k]),
    ];
    let length_mm = norm(sub(clipped[1], clipped[0]));
    if clipped.iter().any(|&p| !finite(p)) || !length_mm.is_finite() || length_mm == 0.0 {
        return Clip::Unresolved;
    }
    Clip::Inside(clipped, lower > 0.0 || upper < 1.0, length_mm)
}

fn capacity_bytes<T>(values: &Vec<T>) -> u64 {
    (values.capacity() as u64).saturating_mul(size_of::<T>() as u64)
}

fn section_capacity(count: usize, declared_limit: usize) -> usize {
    if count == 0 {
        0
    } else {
        count
            .max(16)
            .checked_next_power_of_two()
            .unwrap_or(usize::MAX)
            .min(declared_limit)
    }
}

fn section_reserve(index: &SpatialIndex, options: &SectionOptions) -> ModelResult<u64> {
    let triangles = index.triangles().len();
    let segments = section_capacity(triangles.min(options.max_segments), options.max_segments);
    // A face can produce a near-plane diagnostic and one edge/tangent diagnostic.
    let diagnostics = section_capacity(
        triangles.saturating_mul(2).min(options.max_diagnostics),
        options.max_diagnostics,
    );
    let bytes = (size_of::<SectionReport>() as u64)
        .checked_add(
            (segments as u64)
                .checked_mul(size_of::<SectionSegment>() as u64)
                .ok_or_else(|| budget("limits.max_bytes", "Section segment reserve overflow"))?,
        )
        .and_then(|n| {
            n.checked_add((diagnostics as u64).checked_mul(size_of::<SectionDiagnostic>() as u64)?)
        })
        .ok_or_else(|| budget("limits.max_bytes", "Section reserve overflow"))?;
    Ok(bytes.min(options.max_output_bytes))
}

/// Intersect all world triangles with the plane using the existing bounded
/// section kernel, then crop each resulting segment to a disk in that plane.
/// Output membership is local; an incomplete full-plane pass never yields a
/// deceptively complete local answer. The caller owns the borrowed index cost.
pub fn local_section(
    asset: &ModelAsset,
    index: &SpatialIndex,
    options: &LocalSectionOptions,
    work: &mut Work<'_>,
) -> ModelResult<LocalSectionReport> {
    work.check()?;
    if !options.radius_mm.is_finite() || options.radius_mm <= 0.0 {
        return Err(invalid(
            "radius_mm",
            "Local section radius must be finite and positive",
        ));
    }
    let center_mm = locate(asset, &options.center, work)?;
    let plane = normalized_plane(options.plane).map_err(|e| invalid("plane", e.message))?;
    let center_offset = dot([plane[0], plane[1], plane[2]], center_mm) + plane[3];
    if !center_offset.is_finite()
        || !options.section_options.tolerance_mm.is_finite()
        || options.section_options.tolerance_mm < 0.0
        || center_offset.abs() > options.section_options.tolerance_mm
    {
        return Err(invalid(
            "center",
            "Center must lie on the section plane within the declared tolerance",
        ));
    }
    // SectionOptions already guards its own output allocations. Reserve its
    // entire admitted output while both that report and our local output coexist.
    let section_bytes = section_reserve(index, &options.section_options)?.min(work.bytes_left());
    if section_bytes == 0 {
        return Err(budget(
            "limits.max_bytes",
            "No resident room for section output",
        ));
    }
    work.admit(section_bytes)?;
    let mut child = options.section_options.clone();
    child.max_output_bytes = section_bytes;
    child.max_elapsed_ms = match work.remaining_ms() {
        Ok(remaining) => child.max_elapsed_ms.min(remaining),
        Err(error) => {
            work.release(section_bytes);
            return Err(error);
        }
    };
    let triangle_steps = u64::try_from(index.triangles().len()).map_err(|_| {
        budget(
            "limits.max_work_steps",
            "Triangle count exceeds work representation",
        )
    });
    let source_report = match triangle_steps
        .and_then(|n| work.step(n))
        .and_then(|_| section::section(index, options.plane, &child))
    {
        Ok(report) => report,
        Err(error) => {
            work.release(section_bytes);
            return Err(error);
        }
    };

    let segment_capacity = source_report.segments.len().min(work.limits().max_samples);
    let mut segments = match work.vec::<LocalSectionSegment>(segment_capacity) {
        Ok(values) => values,
        Err(error) => {
            drop(source_report);
            work.release(section_bytes);
            return Err(error);
        }
    };
    let mut examples = match work.vec::<LocalSectionDiagnostic>(
        source_report
            .diagnostics
            .len()
            .min(work.limits().max_examples),
    ) {
        Ok(values) => values,
        Err(error) => {
            let segment_bytes = capacity_bytes(&segments);
            drop(segments);
            drop(source_report);
            work.release(segment_bytes);
            work.release(section_bytes);
            return Err(error);
        }
    };
    let output = (|| -> ModelResult<LocalSectionReport> {
        let mut outside = 0usize;
        let mut unresolved = 0usize;
        for segment in &source_report.segments {
            work.step(1)?;
            match disk_clip(segment.endpoints_mm, center_mm, options.radius_mm) {
                Clip::Outside => outside += 1,
                Clip::Unresolved => unresolved += 1,
                Clip::Inside(endpoints_mm, clipped_to_radius, length_mm) => {
                    if segments.len() >= work.limits().max_samples {
                        return Err(budget(
                            "limits.max_samples",
                            "Local section contains more retained segments than max_samples",
                        ));
                    }
                    segments.push(LocalSectionSegment {
                        face: segment.face,
                        source_endpoints_mm: segment.endpoints_mm,
                        endpoints_mm,
                        length_mm,
                        clipped_to_radius,
                    });
                }
            }
        }
        for diagnostic in &source_report.diagnostics {
            work.step(1)?;
            if examples.len() < work.limits().max_examples {
                examples.push(LocalSectionDiagnostic {
                    face: diagnostic.face,
                    kind: diagnostic.kind,
                    point_mm: diagnostic.point_mm,
                });
            }
        }
        work.check()?;
        Ok(LocalSectionReport {
            frame: FRAME,
            method: "world_triangle_plane_intersection_then_disk_clip",
            plane,
            center: LocatedPoint {
                handle: options.center.clone(),
                world_mm: center_mm,
            },
            radius_mm: options.radius_mm,
            tolerance_mm: options.section_options.tolerance_mm,
            triangles_checked: source_report.triangles_checked,
            full_plane_segments: source_report.segments.len(),
            outside_segments: outside,
            unresolved_clips: unresolved,
            source_diagnostic_count: source_report.diagnostics.len(),
            diagnostic_examples: std::mem::take(&mut examples),
            segments: std::mem::take(&mut segments),
            local_coverage_uncertain: unresolved != 0 || !source_report.diagnostics.is_empty(),
            interpretation: "Individual triangle-soup segments clipped to a local disk; no closed-loop, wall, solid, or global-minimum claim.",
        })
    })();
    drop(source_report);
    work.release(section_bytes);
    if output.is_err() {
        let segment_bytes = capacity_bytes(&segments);
        let example_bytes = capacity_bytes(&examples);
        drop(segments);
        drop(examples);
        work.release(segment_bytes);
        work.release(example_bytes);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::{
        mesh::{IDENTITY, Mesh, ModelObject},
        spatial::SpatialLimits,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn asset(transform: [[f64; 4]; 4]) -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "oblique".into(),
                positions: vec![[0.0, 0.0, -1.0], [2.0, 0.0, 1.0], [0.0, 2.0, 1.0]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "reflected".into(),
                name: "reflected".into(),
                mesh: 0,
                transform,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn reflected() -> [[f64; 4]; 4] {
        [
            [-1.0, 0.0, 0.0, 10.0],
            [0.0, 1.0, 0.0, 3.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }
    fn face() -> FaceRef {
        FaceRef {
            object: 0,
            mesh: 0,
            face: 0,
        }
    }
    fn sample() -> PointRef {
        PointRef::FaceBarycentric {
            face: face(),
            barycentric: [0.25, 0.25, 0.5],
        }
    }
    fn world(point_mm: [f64; 3]) -> PointRef {
        PointRef::World { point_mm }
    }
    fn near(a: f64, b: f64) {
        assert!((a - b).abs() <= 1e-12, "{a} != {b}");
    }

    #[test]
    fn reflected_instance_point_axis_and_oblique_plane_are_world_mm() {
        let model = asset(reflected());
        let limits = super::super::MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let source = sample(); // local (0.5,1,0.5) -> reflected world (9.5,4,0.5)
        let point = distance(
            &model,
            &DistanceOptions {
                source: source.clone(),
                target: DistanceTarget::Point {
                    point: world([9.5, 4.0, 4.5]),
                },
            },
            &mut work,
        )
        .unwrap();
        assert_eq!(point.source.world_mm, [9.5, 4.0, 0.5]);
        near(point.distance_mm, 4.0);
        let axis = distance(
            &model,
            &DistanceOptions {
                source: source.clone(),
                target: DistanceTarget::Axis {
                    origin: world([0.0, 4.0, 0.0]),
                    direction: [10.0, 0.0, 0.0],
                },
            },
            &mut work,
        )
        .unwrap();
        near(axis.distance_mm, 0.5);
        assert_eq!(axis.closest_on_target_mm, [9.5, 4.0, 0.0]);
        // x+z=10 is oblique to the sampled triangle; signed distance is zero.
        let plane = distance(
            &model,
            &DistanceOptions {
                source,
                target: DistanceTarget::Plane {
                    equation: [2.0, 0.0, 2.0, -20.0],
                },
            },
            &mut work,
        )
        .unwrap();
        near(plane.signed_distance_mm.unwrap(), 0.0);
        assert!(plane.numerically_unresolved);
        assert_eq!(plane.frame, "world_mm");
    }

    #[test]
    fn tolerated_barycentric_sum_residual_does_not_move_a_large_translation() {
        let mut model = asset(IDENTITY);
        model.meshes[0].positions = vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]];
        model.objects[0].transform[0][3] = 1.0e12;
        let limits = super::super::MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        // The accepted 5e-13 sum residual would add about 0.5 mm if the
        // translated world vertices were weighted without normalization.
        let measured = distance(
            &model,
            &DistanceOptions {
                source: PointRef::FaceBarycentric {
                    face: face(),
                    barycentric: [0.5 + 5.0e-13, 0.5, 0.0],
                },
                target: DistanceTarget::Point {
                    point: world([1.0e12 + 1.0, 0.0, 0.0]),
                },
            },
            &mut work,
        )
        .unwrap();
        assert_eq!(measured.source.world_mm, [1.0e12 + 1.0, 0.0, 0.0]);
        assert_eq!(measured.distance_mm, 0.0);
        assert!(measured.numerically_unresolved);
    }

    #[test]
    fn reflected_oblique_section_has_located_clipped_length_and_parallel_miss() {
        let model = asset(reflected());
        let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
        let limits = super::super::MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let options = LocalSectionOptions {
            plane: [0.0, 0.0, 2.0, 0.0],
            center: world([9.5, 3.5, 0.0]),
            radius_mm: 0.5,
            section_options: SectionOptions::default(),
        };
        let report = local_section(&model, &index, &options, &mut work).unwrap();
        assert_eq!(report.triangles_checked, 1);
        assert_eq!(report.full_plane_segments, 1);
        assert_eq!(report.segments.len(), 1);
        assert_eq!(report.segments[0].face, face());
        assert!(report.segments[0].clipped_to_radius);
        near(report.segments[0].length_mm, 1.0);
        assert!(!report.local_coverage_uncertain);
        let parallel = LocalSectionOptions {
            plane: [0.0, 0.0, 1.0, -2.0],
            center: world([9.5, 3.5, 2.0]),
            radius_mm: 1.0,
            section_options: SectionOptions::default(),
        };
        let miss = local_section(&model, &index, &parallel, &mut work).unwrap();
        assert_eq!(miss.full_plane_segments, 0);
        assert!(miss.segments.is_empty());
    }

    #[test]
    fn malformed_handles_and_degenerate_axes_planes_refuse() {
        let model = asset(IDENTITY);
        let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
        let limits = super::super::MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        for barycentric in [[0.3, 0.3, 0.3], [1.1, -0.1, 0.0], [f64::NAN, 0.0, 1.0]] {
            let bad = PointRef::FaceBarycentric {
                face: face(),
                barycentric,
            };
            let error = distance(
                &model,
                &DistanceOptions {
                    source: bad,
                    target: DistanceTarget::Point {
                        point: world([0.0; 3]),
                    },
                },
                &mut work,
            )
            .unwrap_err();
            assert_eq!(error.field.as_deref(), Some("barycentric"));
        }
        let zero_axis = distance(
            &model,
            &DistanceOptions {
                source: world([1.0, 0.0, 0.0]),
                target: DistanceTarget::Axis {
                    origin: world([0.0; 3]),
                    direction: [0.0; 3],
                },
            },
            &mut work,
        )
        .unwrap_err();
        assert_eq!(zero_axis.field.as_deref(), Some("direction"));
        let zero_plane = distance(
            &model,
            &DistanceOptions {
                source: world([1.0, 0.0, 0.0]),
                target: DistanceTarget::Plane { equation: [0.0; 4] },
            },
            &mut work,
        )
        .unwrap_err();
        assert_eq!(zero_plane.field.as_deref(), Some("equation"));
        let bad_center = local_section(
            &model,
            &index,
            &LocalSectionOptions {
                plane: [0.0, 0.0, 1.0, 0.0],
                center: world([0.0, 0.0, 1.0]),
                radius_mm: 1.0,
                section_options: SectionOptions::default(),
            },
            &mut work,
        )
        .unwrap_err();
        assert_eq!(bad_center.field.as_deref(), Some("center"));
        assert!(
            serde_json::from_value::<DistanceOptions>(serde_json::json!({
                "source":{"kind":"world","point_mm":[0,0,0]},
                "target":{"kind":"plane","equation":[0,0,1,0]},"typo_budget":1
            }))
            .is_err()
        );
    }

    #[test]
    fn work_memory_and_cancellation_refuse_without_partial_section() {
        let model = asset(IDENTITY);
        let index = SpatialIndex::build(&model, &SpatialLimits::default()).unwrap();
        let options = LocalSectionOptions {
            plane: [0.0, 0.0, 1.0, 0.0],
            center: world([0.5, 0.5, 0.0]),
            radius_mm: 2.0,
            section_options: SectionOptions::default(),
        };
        let mut small = super::super::MeasureLimits::default();
        small.max_work_steps = 1;
        let mut work = Work::new(&small).unwrap();
        let error = local_section(&model, &index, &options, &mut work).unwrap_err();
        assert_eq!(error.code, "measure_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("limits.max_work_steps"));

        let mut small = super::super::MeasureLimits::default();
        small.max_bytes = 1;
        let mut work = Work::new(&small).unwrap();
        let error = local_section(&model, &index, &options, &mut work).unwrap_err();
        assert_eq!(error.code, "section_budget_exceeded");

        let cancelled = Arc::new(AtomicBool::new(false));
        let mut limits = super::super::MeasureLimits::default();
        limits.cancellation = Some(cancelled.clone());
        let mut work = Work::new(&limits).unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let error = distance(
            &model,
            &DistanceOptions {
                source: world([0.0; 3]),
                target: DistanceTarget::Point {
                    point: world([1.0, 0.0, 0.0]),
                },
            },
            &mut work,
        )
        .unwrap_err();
        assert_eq!(error.exit_code, 130);
    }
}
