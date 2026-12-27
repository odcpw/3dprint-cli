//! Saved ID/depth verification against full-resolution CPU geometry.
//! Observation/revision digests and crop/resize binding belong to the caller.
use super::camera::{CameraFrame, dot, finite, norm, sub};
use super::mesh::{ModelError, ModelResult};
use super::spatial::{FaceRef, RayHit, SpatialIndex, SpatialLimits, WorldTriangle};
use serde::{Deserialize, Serialize};
use std::{
    mem::size_of,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const MAX_PICK_RAYS: u64 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSample {
    pub face: Option<FaceRef>,
    /// Positive camera-forward millimetres, not ray distance or GPU normalized depth.
    pub depth_mm: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PickOptions {
    pub depth_tolerance_mm: f64,
    pub position_tolerance_mm: f64,
    pub barycentric_tolerance: f64,
    pub tie_tolerance_mm: f64,
    pub edge_tolerance_pixels: f64,
    /// Maximum hits per ray; at most five rays are queried sequentially.
    pub max_hits: usize,
    /// Bound plane evaluations per visible hit and per pixel-corner probe.
    pub max_clip_planes: usize,
}
impl Default for PickOptions {
    fn default() -> Self {
        Self {
            depth_tolerance_mm: 0.001,
            position_tolerance_mm: 1e-7,
            barycentric_tolerance: 1e-9,
            tie_tolerance_mm: 1e-6,
            edge_tolerance_pixels: 0.75,
            max_hits: 64,
            max_clip_planes: 32,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PickHit {
    pub face: FaceRef,
    pub distance_mm: f64,
    pub depth_mm: f64,
    pub barycentric: [f64; 3],
    pub position_mm: [f64; 3],
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PickResult {
    Unique {
        hit: PickHit,
    },
    Ambiguous {
        hits: Vec<PickHit>,
        reasons: Vec<String>,
    },
    Background,
}

fn error(code: &str, field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new(code, message, 2);
    error.field = Some(field.into());
    error.hint = "Use the exact bound observation buffers, or request a closer view of an ambiguous surface.".into();
    error
}

/// One deadline/cancellation scope covers picking, including CPU verification.
/// Without shared spatial query counters, reserve one fifth of the candidate and
/// node-visit budget per ray. Unused quotas are deliberately not transferred.
struct PickBudget {
    start: Instant,
    duration: Duration,
    query_limits: SpatialLimits,
    rays: u64,
    ticks: u8,
}

impl PickBudget {
    fn new(limits: &SpatialLimits) -> ModelResult<Self> {
        let mut query_limits = limits.clone();
        query_limits.max_candidate_tests /= MAX_PICK_RAYS;
        query_limits.max_node_visits /= MAX_PICK_RAYS;
        let budget = Self {
            start: Instant::now(),
            duration: Duration::from_millis(limits.max_elapsed_ms),
            query_limits,
            rays: 0,
            ticks: 0,
        };
        budget.check()?;
        Ok(budget)
    }

    fn check(&self) -> ModelResult<()> {
        if self
            .query_limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            let mut e = error(
                "pick_cancelled",
                "cancellation",
                "Pick was cancelled before complete verification",
            );
            e.exit_code = 130;
            return Err(e);
        }
        if self.start.elapsed() >= self.duration {
            return Err(error(
                "pick_budget_exceeded",
                "max_elapsed_ms",
                "Pick exceeded its total elapsed-time budget",
            ));
        }
        Ok(())
    }

    fn poll(&mut self) -> ModelResult<()> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks == 0 {
            self.check()
        } else {
            Ok(())
        }
    }

    fn ray_hits(
        &mut self,
        index: &SpatialIndex,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
        max_hits: usize,
        clip_planes: &[[f64; 4]],
    ) -> ModelResult<Vec<RayHit>> {
        self.check()?;
        if self.rays >= MAX_PICK_RAYS {
            return Err(error(
                "pick_budget_exceeded",
                "rays",
                "Pick exhausted its five-ray budget",
            ));
        }
        // Round remaining time down: a query cannot obtain a fresh whole-operation
        // timeout or extend the deadline through millisecond rounding.
        let remaining = self
            .duration
            .checked_sub(self.start.elapsed())
            .ok_or_else(|| {
                error(
                    "pick_budget_exceeded",
                    "max_elapsed_ms",
                    "Pick exhausted its total elapsed-time budget",
                )
            })?;
        self.query_limits.max_elapsed_ms = remaining.as_millis().min(u128::from(u64::MAX)) as u64;
        self.rays += 1;
        let hits = index.ray_hits_clipped(
            origin,
            direction,
            near,
            far,
            max_hits,
            clip_planes,
            &self.query_limits,
        )?;
        self.check()?;
        Ok(hits)
    }
}

fn validate_options(options: &PickOptions) -> ModelResult<()> {
    for (name, value) in [
        ("depth_tolerance_mm", options.depth_tolerance_mm),
        ("position_tolerance_mm", options.position_tolerance_mm),
        ("barycentric_tolerance", options.barycentric_tolerance),
        ("tie_tolerance_mm", options.tie_tolerance_mm),
        ("edge_tolerance_pixels", options.edge_tolerance_pixels),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(error(
                "invalid_pick",
                name,
                "Pick tolerances must be finite and nonnegative",
            ));
        }
    }
    if options.barycentric_tolerance >= 1.0 || options.max_hits == 0 {
        return Err(error(
            "invalid_pick",
            "options",
            "Require barycentric_tolerance < 1 and max_hits > 0",
        ));
    }
    Ok(())
}

fn verify_hit(
    hit: &RayHit,
    triangle: &WorldTriangle,
    origin: [f64; 3],
    direction: [f64; 3],
    options: &PickOptions,
) -> ModelResult<()> {
    if !finite(hit.position_mm)
        || !finite(hit.barycentric)
        || !hit.distance_mm.is_finite()
        || hit.distance_mm < 0.0
        || hit
            .barycentric
            .iter()
            .any(|&b| b < -options.barycentric_tolerance || b > 1.0 + options.barycentric_tolerance)
        || (hit.barycentric.iter().sum::<f64>() - 1.0).abs() > options.barycentric_tolerance
    {
        return Err(error(
            "pick_geometry_mismatch",
            "barycentric",
            "CPU hit has invalid barycentrics, position or distance",
        ));
    }
    let reconstructed: [f64; 3] = std::array::from_fn(|i| {
        (0..3)
            .map(|k| triangle.positions[k][i] * hit.barycentric[k])
            .sum()
    });
    let on_ray: [f64; 3] = std::array::from_fn(|i| origin[i] + direction[i] * hit.distance_mm);
    if !finite(reconstructed)
        || !finite(on_ray)
        || norm(sub(reconstructed, hit.position_mm)) > options.position_tolerance_mm
        || norm(sub(on_ray, hit.position_mm)) > options.position_tolerance_mm
    {
        return Err(error(
            "pick_geometry_mismatch",
            "position_mm",
            "CPU barycentrics, source triangle and ray disagree beyond position_tolerance_mm",
        ));
    }
    Ok(())
}

fn edge_distance(pixel: [f64; 2], a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let scale = dx.abs().max(dy.abs());
    if scale == 0.0 {
        return (pixel[0] - a[0]).hypot(pixel[1] - a[1]);
    }
    let ux = dx / scale;
    let uy = dy / scale;
    let t = (((pixel[0] - a[0]) / scale * ux + (pixel[1] - a[1]) / scale * uy)
        / (ux * ux + uy * uy))
        .clamp(0.0, 1.0);
    (pixel[0] - (a[0] + t * dx)).hypot(pixel[1] - (a[1] + t * dy))
}

fn ray_interval(
    camera: &CameraFrame,
    origin: [f64; 3],
    direction: [f64; 3],
) -> ModelResult<(f64, f64)> {
    let rate = dot(direction, camera.forward);
    let origin_depth = dot(sub(origin, camera.origin_mm), camera.forward);
    let near = ((camera.near_mm - origin_depth) / rate).max(0.0);
    let far = (camera.far_mm - origin_depth) / rate;
    if !rate.is_finite() || rate <= 0.0 || !near.is_finite() || !far.is_finite() || far <= near {
        return Err(error(
            "invalid_pick",
            "camera",
            "Camera ray has an unrepresentable clipping interval",
        ));
    }
    Ok((near, far))
}

fn footprint_face(
    index: &SpatialIndex,
    camera: &CameraFrame,
    pixel: [f64; 2],
    options: &PickOptions,
    budget: &mut PickBudget,
) -> ModelResult<Option<FaceRef>> {
    let (origin, direction) = camera.ray(pixel)?;
    let (near, far) = ray_interval(camera, origin, direction)?;
    let hits = budget.ray_hits(
        index,
        origin,
        direction,
        near,
        far,
        options.max_hits,
        camera.clip_planes(),
    )?;
    let mut nearest = f64::INFINITY;
    let mut face = None;
    for hit in &hits {
        budget.poll()?;
        if camera.contains(hit.position_mm)? && hit.distance_mm < nearest {
            nearest = hit.distance_mm;
            face = Some(hit.face);
        }
    }
    for hit in &hits {
        budget.poll()?;
        if Some(hit.face) != face
            && hit.distance_mm - nearest <= options.tie_tolerance_mm
            && camera.contains(hit.position_mm)?
        {
            return Ok(None);
        }
    }
    Ok(face)
}

/// Validate the saved centre sample before returning any selectable surface.
/// Tied, edge and subpixel hits stay ambiguous; occluded/stale IDs are errors.
///
/// `limits.max_candidate_tests` and `max_node_visits` bound the sum across the
/// centre and up to four corner queries: each gets floor(total / 5), without
/// borrowing unused shares. `max_elapsed_ms` is one deadline for the entire pick;
/// cancellation is checked between rays, during verification and before success.
/// `max_bytes` includes resident spatial arrays, one query and the retained pick
/// output/scratch. Index size limits remain resident limits, not divided quotas.
pub fn pick(
    index: &SpatialIndex,
    camera: &CameraFrame,
    pixel: [u32; 2],
    saved: &SavedSample,
    options: &PickOptions,
    limits: &SpatialLimits,
) -> ModelResult<PickResult> {
    let mut budget = PickBudget::new(limits)?;
    validate_options(options)?;
    if camera.clip_plane_count() > options.max_clip_planes {
        return Err(error(
            "pick_budget_exceeded",
            "max_clip_planes",
            format!(
                "Camera has {} clip planes; pick limit is {}",
                camera.clip_plane_count(),
                options.max_clip_planes
            ),
        ));
    }
    if pixel[0] >= camera.width || pixel[1] >= camera.height {
        return Err(error(
            "invalid_pick",
            "pixel",
            "Integer pixel is outside the saved image",
        ));
    }
    match (saved.face, saved.depth_mm) {
        (None, None) => {}
        (Some(_), Some(depth)) if depth.is_finite() && depth > 0.0 => {}
        _ => {
            return Err(error(
                "invalid_pick_sample",
                "saved",
                "Face and finite positive forward depth must both be present, or both absent for background",
            ));
        }
    }
    if let Some(face) = saved.face {
        if index.triangle(face).is_none() {
            return Err(error(
                "pick_buffer_mismatch",
                "saved.face",
                "Saved object/mesh/face identity does not exist in this spatial index",
            ));
        }
    }
    let centre = [f64::from(pixel[0]) + 0.5, f64::from(pixel[1]) + 0.5];
    let (origin, direction) = camera.ray(centre)?;
    let (near, far) = ray_interval(camera, origin, direction)?;
    // The BVH already charges its resident arrays and ray-hit storage. Reserve
    // space for our simultaneously live result array and bounded small scratch
    // before asking it to allocate; corner probes also coexist with that array.
    let output_bytes = options
        .max_hits
        .min(index.triangles().len())
        .checked_mul(size_of::<PickHit>())
        .and_then(|bytes| u64::try_from(bytes).ok())
        .and_then(|bytes| bytes.checked_add(2048))
        .ok_or_else(|| {
            error(
                "pick_budget_exceeded",
                "max_bytes",
                "Pick output byte count overflows",
            )
        })?;
    budget.query_limits.max_bytes =
        limits.max_bytes.checked_sub(output_bytes).ok_or_else(|| {
            error(
                "pick_budget_exceeded",
                "max_bytes",
                "Pick result and scratch exceed max_bytes",
            )
        })?;
    let hits = budget.ray_hits(
        index,
        origin,
        direction,
        near,
        far,
        options.max_hits,
        camera.clip_planes(),
    )?;
    let mut visible = Vec::new();
    visible.try_reserve_exact(hits.len()).map_err(|_| {
        error(
            "pick_budget_exceeded",
            "hits",
            "Unable to reserve bounded pick candidates",
        )
    })?;
    for hit in hits {
        budget.poll()?;
        if camera.contains(hit.position_mm)? {
            let triangle = index.triangle(hit.face).ok_or_else(|| {
                error(
                    "pick_geometry_mismatch",
                    "face",
                    "Spatial hit has no source triangle",
                )
            })?;
            verify_hit(&hit, triangle, origin, direction, options)?;
            let depth_mm = camera.project(hit.position_mm)?[2];
            visible.push(PickHit {
                face: hit.face,
                distance_mm: hit.distance_mm,
                depth_mm,
                barycentric: hit.barycentric,
                position_mm: hit.position_mm,
            });
        }
    }
    budget.check()?;
    if visible.is_empty() {
        return if saved.face.is_none() {
            Ok(PickResult::Background)
        } else {
            Err(error(
                "pick_buffer_mismatch",
                "saved.face",
                "Saved face is not a visible CPU hit at this pixel",
            ))
        };
    }
    let Some(face) = saved.face else {
        return Err(error(
            "pick_buffer_mismatch",
            "saved.face",
            "Saved background contradicts a visible full-resolution CPU surface",
        ));
    };
    // Filtering retains the spatial query's distance/FaceRef order.
    let nearest = visible[0].distance_mm;
    let mut tie_count = 0;
    let mut selected_index = None;
    for hit in &visible {
        budget.poll()?;
        if hit.distance_mm - nearest > options.tie_tolerance_mm {
            break;
        }
        if hit.face == face {
            selected_index = Some(tie_count);
        }
        tie_count += 1;
    }
    visible.truncate(tie_count); // Deliberate nearest-depth equivalence set; farther occluded hits cannot win.
    let selected = &visible[selected_index.ok_or_else(|| {
        error(
            "pick_buffer_mismatch",
            "saved.face",
            "Saved face is occluded or disagrees with the nearest full-resolution hit",
        )
    })?];
    let depth = saved.depth_mm.expect("paired presence checked above");
    if (depth - selected.depth_mm).abs() > options.depth_tolerance_mm {
        return Err(error(
            "pick_buffer_mismatch",
            "saved.depth_mm",
            format!(
                "Saved forward depth {depth} mm differs from CPU depth {} mm",
                selected.depth_mm
            ),
        ));
    }
    let triangle = index
        .triangle(face)
        .expect("selected hit source was checked");
    let mut reasons = Vec::new();
    if visible.len() > 1 {
        reasons.push("Multiple source faces tie at the nearest visible depth".into());
    }
    if selected
        .barycentric
        .iter()
        .any(|&b| b <= options.barycentric_tolerance)
    {
        reasons.push("Hit lies on a source triangle edge or vertex".into());
    }
    let projected: ModelResult<Vec<_>> = triangle
        .positions
        .iter()
        .map(|&p| camera.project(p))
        .collect();
    match projected {
        Ok(projected) => {
            let near_edge = (0..3).any(|i| {
                let distance = edge_distance(centre, projected[i], projected[(i + 1) % 3]);
                !distance.is_finite() || distance <= options.edge_tolerance_pixels
            });
            if near_edge {
                reasons
                    .push("Pixel footprint meets a triangle edge, seam or subpixel feature".into());
            }
        }
        Err(_) => reasons.push(
            "Triangle crosses the camera plane; projected pixel coverage is ambiguous".into(),
        ),
    }
    if reasons.is_empty() {
        // Four additional bounded rays detect footprint changes at clipping and
        // occlusion boundaries. These samples are not a proof of full-pixel coverage.
        for offset in [[-0.5, -0.5], [0.5, -0.5], [-0.5, 0.5], [0.5, 0.5]] {
            let probe = [centre[0] + offset[0], centre[1] + offset[1]];
            if footprint_face(index, camera, probe, options, &mut budget)? != Some(face) {
                reasons.push("Pixel-corner probes meet background, clipping, a depth tie or another visible face".into());
                break;
            }
        }
    }
    budget.check()?;
    if reasons.is_empty() {
        Ok(PickResult::Unique {
            hit: selected.clone(),
        })
    } else {
        Ok(PickResult::Ambiguous {
            hits: visible,
            reasons,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::camera::{Camera, Projection};
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
    fn camera() -> Camera {
        Camera {
            eye_mm: [0.0, 0.0, 10.0],
            target_mm: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            projection: Projection::Orthographic { width_mm: 10.0 },
            near_mm: 1.0,
            far_mm: 30.0,
            width: 101,
            height: 101,
            clip_planes: vec![],
        }
    }
    fn asset(triangles: &[[[f64; 3]; 3]]) -> ModelAsset {
        let positions = triangles.iter().flatten().copied().collect();
        ModelAsset {
            meshes: vec![Mesh {
                id: "source".into(),
                positions,
                triangles: (0..triangles.len())
                    .map(|i| [3 * i as u32, 3 * i as u32 + 1, 3 * i as u32 + 2])
                    .collect(),
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None; triangles.len()],
            }],
            objects: vec![ModelObject {
                id: "object".into(),
                name: "object".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn broad(z: f64) -> [[f64; 3]; 3] {
        [[-4.0, -4.0, z], [4.0, -4.0, z], [0.0, 4.0, z]]
    }
    fn sample(face: usize, depth: f64) -> SavedSample {
        SavedSample {
            face: Some(FaceRef {
                object: 0,
                mesh: 0,
                face,
            }),
            depth_mm: Some(depth),
        }
    }
    fn query(asset: &ModelAsset, camera: &Camera, saved: &SavedSample) -> ModelResult<PickResult> {
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(asset, &limits)?;
        pick(
            &index,
            &camera.frame()?,
            [50, 50],
            saved,
            &PickOptions::default(),
            &limits,
        )
    }
    #[test]
    fn analytical_unique_hit_returns_original_face_position_and_barycentrics() {
        let source = asset(&[broad(0.0)]);
        let PickResult::Unique { hit } = query(&source, &camera(), &sample(0, 10.0)).unwrap()
        else {
            panic!("expected unique interior hit")
        };
        assert_eq!(hit.face.face, 0);
        assert_eq!(hit.position_mm, [0.0; 3]);
        assert_eq!(hit.depth_mm, 10.0);
        for (actual, expected) in hit.barycentric.into_iter().zip([0.25, 0.25, 0.5]) {
            assert!((actual - expected).abs() < 1e-12);
        }
    }
    #[test]
    fn mirror_nonuniform_transform_and_provenance_are_applied_once() {
        let mut source = asset(&[broad(1.0)]);
        source.objects[0].transform[0][0] = -2.0;
        source.objects[0].transform[1][1] = 0.5;
        source.objects[0].transform[2][0] = 0.25;
        source.objects[0].transform[2][3] = 2.0;
        source.source_to_mm_z_up[2][2] = 1000.0;
        source.normalization[2][2] = 17.0;
        let PickResult::Unique { hit } = query(&source, &camera(), &sample(0, 7.0)).unwrap() else {
            panic!("interior transformed triangle")
        };
        assert!((hit.position_mm[2] - 3.0).abs() < 1e-12);
        assert_eq!(hit.face.object, 0);
    }
    #[test]
    fn occluded_face_stale_identity_wrong_depth_and_false_background_are_rejected() {
        let source = asset(&[broad(2.0), broad(0.0)]);
        assert!(matches!(
            query(&source, &camera(), &sample(0, 8.0)).unwrap(),
            PickResult::Unique { .. }
        ));
        for saved in [
            sample(1, 10.0),
            sample(0, 0.5),
            sample(99, 8.0),
            SavedSample {
                face: None,
                depth_mm: None,
            },
        ] {
            assert_eq!(
                query(&source, &camera(), &saved).unwrap_err().code,
                "pick_buffer_mismatch"
            );
        }
    }
    #[test]
    fn seam_and_coincident_faces_are_ambiguous_even_when_saved_id_is_valid() {
        let square = asset(&[
            [[-4.0, -4.0, 0.0], [4.0, -4.0, 0.0], [4.0, 4.0, 0.0]],
            [[-4.0, -4.0, 0.0], [4.0, 4.0, 0.0], [-4.0, 4.0, 0.0]],
        ]);
        let PickResult::Ambiguous { hits, reasons } =
            query(&square, &camera(), &sample(0, 10.0)).unwrap()
        else {
            panic!("shared edge must be ambiguous")
        };
        assert_eq!(hits.len(), 2);
        assert!(!reasons.is_empty());
        assert!(matches!(
            query(
                &asset(&[broad(0.0), broad(0.0)]),
                &camera(),
                &sample(1, 10.0)
            )
            .unwrap(),
            PickResult::Ambiguous { .. }
        ));
    }
    #[test]
    fn subpixel_triangle_cannot_be_a_confident_pick() {
        let source = asset(&[[[-0.01, -0.01, 0.0], [0.01, -0.01, 0.0], [0.0, 0.01, 0.0]]]);
        assert!(matches!(
            query(&source, &camera(), &sample(0, 10.0)).unwrap(),
            PickResult::Ambiguous { .. }
        ));
    }
    #[test]
    fn clipping_reveals_a_back_face_and_rejects_clipped_saved_ids() {
        let source = asset(&[broad(2.0), broad(0.0)]);
        let mut clipped = camera();
        clipped.clip_planes.push([0.0, 0.0, -1.0, 1.0]);
        assert!(matches!(
            query(&source, &clipped, &sample(1, 10.0)).unwrap(),
            PickResult::Unique { .. }
        ));
        assert_eq!(
            query(&source, &clipped, &sample(0, 8.0)).unwrap_err().code,
            "pick_buffer_mismatch"
        );
        clipped.clip_planes = vec![[0.0, 0.0, 1.0, -5.0]];
        assert!(matches!(
            query(
                &source,
                &clipped,
                &SavedSample {
                    face: None,
                    depth_mm: None
                }
            )
            .unwrap(),
            PickResult::Background
        ));
    }

    #[test]
    fn pixel_on_a_clipping_boundary_is_ambiguous() {
        let source = asset(&[broad(0.0)]);
        let mut clipped = camera();
        clipped.clip_planes.push([1.0, 0.0, 0.0, 0.0]);
        let PickResult::Ambiguous { reasons, .. } =
            query(&source, &clipped, &sample(0, 10.0)).unwrap()
        else {
            panic!("clipping cuts the selected pixel footprint");
        };
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("Pixel-corner probes"))
        );
    }
    #[test]
    fn invalid_buffer_pairs_and_nonfinite_depth_are_rejected() {
        let source = asset(&[broad(0.0)]);
        for saved in [
            SavedSample {
                face: None,
                depth_mm: Some(10.0),
            },
            SavedSample {
                face: sample(0, 1.0).face,
                depth_mm: None,
            },
            sample(0, f64::NAN),
            sample(0, -1.0),
        ] {
            assert_eq!(
                query(&source, &camera(), &saved).unwrap_err().code,
                "invalid_pick_sample"
            );
        }
    }
    #[test]
    fn oblique_perspective_pick_compares_forward_depth_not_ray_distance() {
        let source = asset(&[[[0.0, -4.0, 0.0], [8.0, -4.0, 0.0], [4.0, 4.0, 0.0]]]);
        let mut perspective = camera();
        perspective.width = 100;
        perspective.height = 100;
        perspective.projection = Projection::Perspective {
            vertical_fov_degrees: 90.0,
        };
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let frame = perspective.frame().unwrap();
        let result = pick(
            &index,
            &frame,
            [69, 49],
            &sample(0, 10.0),
            &PickOptions::default(),
            &limits,
        )
        .unwrap();
        let PickResult::Unique { hit } = result else {
            panic!("expected interior oblique hit")
        };
        assert!((hit.depth_mm - 10.0).abs() < 1e-10);
        assert!(hit.distance_mm > 10.0);
        assert_eq!(
            pick(
                &index,
                &frame,
                [69, 49],
                &sample(0, hit.distance_mm),
                &PickOptions::default(),
                &limits
            )
            .unwrap_err()
            .code,
            "pick_buffer_mismatch"
        );
    }
    #[test]
    fn exhausted_spatial_hit_budget_is_not_background_or_unique() {
        let source = asset(&[broad(0.0), broad(0.0)]);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let options = PickOptions {
            max_hits: 1,
            ..PickOptions::default()
        };
        let error = pick(
            &index,
            &camera().frame().unwrap(),
            [50, 50],
            &sample(0, 10.0),
            &options,
            &limits,
        )
        .unwrap_err();
        assert!(error.code.contains("budget"));
    }

    #[test]
    fn pick_plane_and_result_memory_budgets_are_checked_before_query_work() {
        let source = asset(&[broad(0.0)]);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let mut camera = camera();
        camera.clip_planes.push([0.0, 0.0, 1.0, 1.0]);
        let frame = camera.frame().unwrap();
        let options = PickOptions {
            max_clip_planes: 0,
            ..PickOptions::default()
        };
        let e = pick(
            &index,
            &frame,
            [50, 50],
            &sample(0, 10.0),
            &options,
            &limits,
        )
        .unwrap_err();
        assert_eq!(e.code, "pick_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("max_clip_planes"));
        let limits = SpatialLimits {
            max_bytes: 2048,
            ..limits
        };
        let e = pick(
            &index,
            &frame,
            [50, 50],
            &sample(0, 10.0),
            &PickOptions::default(),
            &limits,
        )
        .unwrap_err();
        assert_eq!(e.code, "pick_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("max_bytes"));
    }

    #[test]
    fn parallel_disjoint_triangle_does_not_block_a_visible_pick() {
        // Its AABB meets the centre ray, but the face lies in x+y=1 and the
        // ray has x+y=0. Exact parallelism alone is not ambiguity.
        let miss = [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 2.0]];
        let source = asset(&[miss, broad(-2.0)]);
        let result = query(&source, &camera(), &sample(1, 12.0)).unwrap();
        let PickResult::Unique { hit } = result else {
            panic!("expected the visible interior surface")
        };
        assert_eq!(hit.face, sample(1, 12.0).face.unwrap());
        assert_eq!(hit.position_mm, [0.0, 0.0, -2.0]);
        assert_eq!(hit.depth_mm, 12.0);
    }

    #[test]
    fn proven_fully_clipped_coplanar_face_is_excluded_before_ray_ambiguity() {
        let coplanar = [[0.0, -1.0, 2.0], [0.0, 1.0, 2.0], [0.0, 0.0, 4.0]];
        let source = asset(&[coplanar, broad(0.0)]);
        let mut view = camera();
        view.clip_planes.push([0.0, 0.0, -1.0, 1.0]); // keep z<=1
        let result = query(&source, &view, &sample(1, 10.0)).unwrap();
        let PickResult::Unique { hit } = result else {
            panic!("the coplanar face is strictly clipped")
        };
        assert_eq!(hit.face, sample(1, 10.0).face.unwrap());
        assert_eq!(hit.position_mm, [0.0; 3]);
        assert_eq!(hit.depth_mm, 10.0);

        // Keeping any of the coplanar intersection must retain the ambiguity.
        for planes in [vec![], vec![[0.0, 0.0, -1.0, 3.0]]] {
            view.clip_planes = planes;
            assert_eq!(
                query(&source, &view, &sample(1, 10.0)).unwrap_err().code,
                "spatial_numerical_ambiguity"
            );
        }
    }

    #[test]
    fn nearest_ties_keep_spatial_order_after_filtering() {
        let source = asset(&[broad(-2.0), broad(0.0), broad(0.0)]);
        let PickResult::Ambiguous { hits, .. } =
            query(&source, &camera(), &sample(2, 10.0)).unwrap()
        else {
            panic!("two nearest faces must remain tied")
        };
        assert_eq!(hits.iter().map(|h| h.face.face).collect::<Vec<_>>(), [1, 2]);
        assert!(
            hits.iter()
                .all(|h| h.distance_mm == 10.0 && h.depth_mm == 10.0)
        );
    }

    #[test]
    fn candidate_and_node_budgets_cover_all_five_rays() {
        let source = asset(&[broad(0.0)]);
        let limits = SpatialLimits::default();
        let index = SpatialIndex::build(&source, &limits).unwrap();
        let frame = camera().frame().unwrap();
        let enough = SpatialLimits {
            max_candidate_tests: 5,
            max_node_visits: 5,
            ..limits
        };
        assert!(matches!(
            pick(
                &index,
                &frame,
                [50, 50],
                &sample(0, 10.0),
                &PickOptions::default(),
                &enough
            )
            .unwrap(),
            PickResult::Unique { .. }
        ));
        for field in ["max_candidate_tests", "max_node_visits"] {
            let mut short = enough.clone();
            if field == "max_candidate_tests" {
                short.max_candidate_tests = 4;
            } else {
                short.max_node_visits = 4;
            }
            let e = pick(
                &index,
                &frame,
                [50, 50],
                &sample(0, 10.0),
                &PickOptions::default(),
                &short,
            )
            .unwrap_err();
            assert_eq!(e.code, "spatial_budget_exceeded");
            assert_eq!(e.field.as_deref(), Some(field));
        }
    }

    #[test]
    fn total_deadline_and_cancellation_refuse_without_publishing_a_pick() {
        let index = SpatialIndex::build(&asset(&[broad(0.0)]), &SpatialLimits::default()).unwrap();
        let frame = camera().frame().unwrap();
        let expired = SpatialLimits {
            max_elapsed_ms: 0,
            ..SpatialLimits::default()
        };
        let e = pick(
            &index,
            &frame,
            [50, 50],
            &sample(0, 10.0),
            &PickOptions::default(),
            &expired,
        )
        .unwrap_err();
        assert_eq!(e.code, "pick_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("max_elapsed_ms"));
        let cancelled = SpatialLimits {
            cancellation: Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                true,
            ))),
            ..SpatialLimits::default()
        };
        let e = pick(
            &index,
            &frame,
            [50, 50],
            &sample(0, 10.0),
            &PickOptions::default(),
            &cancelled,
        )
        .unwrap_err();
        assert_eq!(e.code, "pick_cancelled");
        assert_eq!(e.exit_code, 130);
    }

    #[test]
    fn pick_options_allow_partial_defaults_and_reject_unknown_fields() {
        let options: PickOptions = serde_json::from_str(r#"{"max_hits":2}"#).unwrap();
        assert_eq!(options.max_hits, 2);
        assert_eq!(options.depth_tolerance_mm, 0.001);
        let defaults: PickOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.max_hits, 64);
        let e = serde_json::from_str::<PickOptions>(r#"{"max_hitz":2}"#).unwrap_err();
        assert!(e.to_string().contains("max_hitz"));
        assert!(e.to_string().contains("unknown field"));
    }
}
