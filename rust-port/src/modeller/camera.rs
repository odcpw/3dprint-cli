//! Explicit world-space cameras. Pixel origin is top left; depth is forward mm.
use super::mesh::{Matrix4, ModelError, ModelResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Projection {
    Orthographic { width_mm: f64 },
    Perspective { vertical_fov_degrees: f64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Camera {
    pub eye_mm: [f64; 3],
    pub target_mm: [f64; 3],
    pub up: [f64; 3],
    pub projection: Projection,
    pub near_mm: f64,
    pub far_mm: f64,
    pub width: u32,
    pub height: u32,
    /// Keep dot(normal, point) + offset >= 0. Coefficients need not be unit length.
    pub clip_planes: Vec<[f64; 4]>,
}

#[derive(Debug, Clone)]
pub struct CameraFrame {
    pub origin_mm: [f64; 3],
    pub forward: [f64; 3],
    pub right: [f64; 3],
    pub up: [f64; 3],
    pub width: u32,
    pub height: u32,
    pub near_mm: f64,
    pub far_mm: f64,
    projection: Projection,
    half_width: f64,
    half_height: f64,
    world_matrix: Matrix4,
    relative_matrix: Matrix4,
    clip_planes: Vec<[f64; 4]>,
}

pub(crate) fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("invalid_camera", message, 2);
    error.field = Some(field.into());
    error.hint =
        "Use finite camera coordinates, a nonparallel up vector and a valid clipping range.".into();
    error
}

pub(crate) fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(crate) fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub(crate) fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(crate) fn finite(point: [f64; 3]) -> bool {
    point.iter().all(|x| x.is_finite())
}
pub(crate) fn norm(point: [f64; 3]) -> f64 {
    point[0].hypot(point[1]).hypot(point[2])
}

pub(crate) fn unit(vector: [f64; 3], field: &str) -> ModelResult<[f64; 3]> {
    if !finite(vector) {
        return Err(invalid(field, "Vector has a nonfinite component"));
    }
    let scale = vector.iter().map(|x| x.abs()).fold(0.0, f64::max);
    if scale == 0.0 {
        return Err(invalid(field, "Vector must be nonzero"));
    }
    let scaled = vector.map(|x| x / scale);
    let length = norm(scaled);
    Ok(scaled.map(|x| x / length))
}

pub(crate) fn normalized_plane(plane: [f64; 4]) -> ModelResult<[f64; 4]> {
    if !plane.iter().all(|x| x.is_finite()) {
        return Err(invalid("clip_planes", "Plane coefficients must be finite"));
    }
    let n = [plane[0], plane[1], plane[2]];
    let scale = n.iter().map(|x| x.abs()).fold(0.0, f64::max);
    let normal = unit(n, "clip_planes")?;
    let length = norm(n.map(|x| x / scale));
    // Divide in the order that avoids an unnecessary overflowing intermediate:
    // e.g. d=MAX with n=[0.75;3] has a representable normalized offset.
    let offset = if scale < 1.0 {
        (plane[3] / length) / scale
    } else {
        (plane[3] / scale) / length
    };
    if !offset.is_finite() {
        return Err(invalid(
            "clip_planes",
            "Normalized plane offset is unrepresentable",
        ));
    }
    Ok([normal[0], normal[1], normal[2], offset])
}

fn basis(direction: [f64; 3], up: [f64; 3]) -> ModelResult<([f64; 3], [f64; 3], [f64; 3])> {
    let forward = unit(direction, "target_mm")?;
    let up = unit(up, "up")?;
    let lateral = cross(forward, up);
    if norm(lateral) <= 64.0 * f64::EPSILON {
        return Err(invalid(
            "up",
            "Up and forward directions are parallel or numerically indistinguishable",
        ));
    }
    let right = unit(lateral, "up")?;
    Ok((forward, right, unit(cross(right, forward), "up")?))
}

impl Camera {
    pub fn frame(&self) -> ModelResult<CameraFrame> {
        if !finite(self.eye_mm) || !finite(self.target_mm) {
            return Err(invalid(
                "eye_mm/target_mm",
                "Camera positions must be finite",
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(invalid("width/height", "Image dimensions must be nonzero"));
        }
        if !self.near_mm.is_finite()
            || !self.far_mm.is_finite()
            || self.near_mm <= 0.0
            || self.far_mm <= self.near_mm
        {
            return Err(invalid(
                "near_mm/far_mm",
                "Require finite 0 < near_mm < far_mm; zero forward depth is reserved for background",
            ));
        }
        let (forward, right, up) = basis(sub(self.target_mm, self.eye_mm), self.up)?;
        let aspect = f64::from(self.width) / f64::from(self.height);
        let (half_width, half_height) = match self.projection {
            Projection::Orthographic { width_mm } => {
                if !width_mm.is_finite() || width_mm <= 0.0 {
                    return Err(invalid(
                        "projection.width_mm",
                        "Orthographic width must be finite and positive",
                    ));
                }
                (width_mm / 2.0, width_mm / (2.0 * aspect))
            }
            Projection::Perspective {
                vertical_fov_degrees,
            } => {
                if !vertical_fov_degrees.is_finite()
                    || vertical_fov_degrees <= 0.0
                    || vertical_fov_degrees >= 180.0
                {
                    return Err(invalid(
                        "projection",
                        "Perspective requires 0 < vertical FOV < 180 degrees",
                    ));
                }
                let tangent = (vertical_fov_degrees.to_radians() / 2.0).tan();
                (tangent * aspect, tangent)
            }
        };
        if !half_width.is_finite()
            || !half_height.is_finite()
            || half_width <= 0.0
            || half_height <= 0.0
        {
            return Err(invalid("projection", "Projection scale is unrepresentable"));
        }
        let range = self.far_mm - self.near_mm;
        let mut relative_matrix = [[0.0; 4]; 4];
        for axis in 0..3 {
            relative_matrix[0][axis] = right[axis] / half_width;
            relative_matrix[1][axis] = up[axis] / half_height;
            match self.projection {
                Projection::Orthographic { .. } => relative_matrix[2][axis] = forward[axis] / range,
                Projection::Perspective { .. } => {
                    relative_matrix[2][axis] = forward[axis] * (self.far_mm / range);
                    relative_matrix[3][axis] = forward[axis];
                }
            }
        }
        match self.projection {
            Projection::Orthographic { .. } => {
                relative_matrix[2][3] = -self.near_mm / range;
                relative_matrix[3][3] = 1.0;
            }
            Projection::Perspective { .. } => {
                relative_matrix[2][3] = -self.near_mm * (self.far_mm / range)
            }
        }
        let mut world_matrix = relative_matrix;
        for row in &mut world_matrix {
            row[3] -= dot([row[0], row[1], row[2]], self.eye_mm);
        }
        if world_matrix
            .iter()
            .flatten()
            .chain(relative_matrix.iter().flatten())
            .any(|x| !x.is_finite())
        {
            return Err(invalid(
                "projection",
                "World-to-clip matrix overflows; choose a representable camera frame",
            ));
        }
        let mut clip_planes = Vec::new();
        clip_planes
            .try_reserve_exact(self.clip_planes.len())
            .map_err(|_| invalid("clip_planes", "Unable to reserve clip-plane storage"))?;
        for &plane in &self.clip_planes {
            clip_planes.push(normalized_plane(plane)?);
        }
        Ok(CameraFrame {
            origin_mm: self.eye_mm,
            forward,
            right,
            up,
            width: self.width,
            height: self.height,
            near_mm: self.near_mm,
            far_mm: self.far_mm,
            projection: self.projection,
            half_width,
            half_height,
            world_matrix,
            relative_matrix,
            clip_planes,
        })
    }

    /// Fit the AABB to an orthographic frame with explicit viewing direction/up.
    /// Padding is physical image-plane padding; no anatomical orientation is inferred.
    pub fn fit_orthographic(
        bounds: [[f64; 3]; 2],
        direction: [f64; 3],
        up: [f64; 3],
        width: u32,
        height: u32,
        padding_mm: f64,
    ) -> ModelResult<Self> {
        if !finite(bounds[0])
            || !finite(bounds[1])
            || (0..3).any(|i| bounds[0][i] > bounds[1][i])
            || !padding_mm.is_finite()
            || padding_mm < 0.0
            || width == 0
            || height == 0
        {
            return Err(invalid(
                "bounds/padding",
                "Fit requires ordered finite bounds, nonnegative finite padding and nonzero image dimensions",
            ));
        }
        let span = sub(bounds[1], bounds[0]);
        if !finite(span) {
            return Err(invalid("bounds", "Bounds span is unrepresentable"));
        }
        let half = span.map(|x| x / 2.0);
        let center = std::array::from_fn(|i| bounds[0][i] + half[i]);
        let (forward, right, corrected_up) = basis(direction, up)?;
        let radius = |axis: [f64; 3]| dot(axis.map(f64::abs), half);
        let aspect = f64::from(width) / f64::from(height);
        let half_width =
            (radius(right) + padding_mm).max((radius(corrected_up) + padding_mm) * aspect);
        let width_mm = 2.0 * half_width;
        let front_radius = radius(forward);
        let distance = front_radius + width_mm;
        let camera = Self {
            eye_mm: std::array::from_fn(|i| center[i] - forward[i] * distance),
            target_mm: center,
            up: corrected_up,
            projection: Projection::Orthographic { width_mm },
            near_mm: width_mm / 2.0,
            far_mm: 1.5 * width_mm + 2.0 * front_radius,
            width,
            height,
            clip_planes: Vec::new(),
        };
        camera.frame()?;
        Ok(camera)
    }
}

impl CameraFrame {
    pub fn clip_plane_count(&self) -> usize {
        self.clip_planes.len()
    }

    /// Validated unit-normal world planes; keep dot(n, point) + d >= 0.
    /// Spatial queries can use these to prove a whole triangle invisible before
    /// evaluating a potentially ambiguous ray/triangle intersection.
    pub fn clip_planes(&self) -> &[[f64; 4]] {
        &self.clip_planes
    }

    pub fn world_to_clip(&self) -> Matrix4 {
        self.world_matrix
    }
    pub fn relative_world_to_clip(&self) -> Matrix4 {
        self.relative_matrix
    }

    /// Return continuous image coordinates, without viewport/plane clipping.
    pub fn project(&self, point: [f64; 3]) -> ModelResult<[f64; 3]> {
        let relative = sub(point, self.origin_mm);
        if !finite(relative) {
            return Err(invalid(
                "point",
                "Point or camera-relative position is nonfinite",
            ));
        }
        let depth = dot(relative, self.forward);
        let denominator = match self.projection {
            Projection::Orthographic { .. } => 1.0,
            Projection::Perspective { .. } if depth > 0.0 => depth,
            Projection::Perspective { .. } => {
                return Err(invalid(
                    "point",
                    "Perspective point is on or behind the camera plane",
                ));
            }
        };
        let x = dot(relative, self.right) / denominator / self.half_width;
        let y = dot(relative, self.up) / denominator / self.half_height;
        let result = [
            (x + 1.0) * f64::from(self.width) / 2.0,
            (1.0 - y) * f64::from(self.height) / 2.0,
            depth,
        ];
        if !finite(result) {
            return Err(invalid("point", "Projection overflows"));
        }
        Ok(result)
    }

    /// Pixel-centre coordinates are supplied by the caller, e.g. [x+0.5,y+0.5].
    pub fn ray(&self, pixel: [f64; 2]) -> ModelResult<([f64; 3], [f64; 3])> {
        if !pixel.iter().all(|x| x.is_finite())
            || pixel[0] < 0.0
            || pixel[0] > f64::from(self.width)
            || pixel[1] < 0.0
            || pixel[1] > f64::from(self.height)
        {
            return Err(invalid(
                "pixel",
                "Ray coordinate is outside the continuous image rectangle",
            ));
        }
        let x = (2.0 * pixel[0] / f64::from(self.width) - 1.0) * self.half_width;
        let y = (1.0 - 2.0 * pixel[1] / f64::from(self.height)) * self.half_height;
        let lateral: [f64; 3] = std::array::from_fn(|i| self.right[i] * x + self.up[i] * y);
        match self.projection {
            Projection::Orthographic { .. } => {
                let origin = std::array::from_fn(|i| self.origin_mm[i] + lateral[i]);
                if !finite(origin) {
                    return Err(invalid("pixel", "Orthographic ray origin overflows"));
                }
                Ok((origin, self.forward))
            }
            Projection::Perspective { .. } => Ok((
                self.origin_mm,
                unit(
                    std::array::from_fn(|i| self.forward[i] + lateral[i]),
                    "pixel",
                )?,
            )),
        }
    }

    pub fn contains(&self, point: [f64; 3]) -> ModelResult<bool> {
        if !finite(point) {
            return Err(invalid("point", "Visibility point must be finite"));
        }
        let depth = dot(sub(point, self.origin_mm), self.forward);
        if !depth.is_finite() {
            return Err(invalid("point", "Forward depth overflows"));
        }
        if depth < self.near_mm
            || depth > self.far_mm
            || (depth <= 0.0 && matches!(self.projection, Projection::Perspective { .. }))
        {
            return Ok(false);
        }
        let projected = self.project(point)?;
        if projected[0] < 0.0
            || projected[0] > f64::from(self.width)
            || projected[1] < 0.0
            || projected[1] > f64::from(self.height)
        {
            return Ok(false);
        }
        for plane in &self.clip_planes {
            let distance = dot([plane[0], plane[1], plane[2]], point) + plane[3];
            if !distance.is_finite() {
                return Err(invalid("clip_planes", "Clip-plane evaluation overflows"));
            }
            if distance < 0.0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Cast after subtracting the eye; report an upper bound on Euclidean f32
    /// roundoff. The outward-rounded L1 bound is conservative in three dimensions.
    pub fn relative_f32(&self, point: [f64; 3]) -> ModelResult<([f32; 3], f64)> {
        let relative = sub(point, self.origin_mm);
        let converted = relative.map(|x| x as f32);
        if !finite(relative) || converted.iter().any(|x| !x.is_finite()) {
            return Err(invalid(
                "point",
                "Camera-relative point cannot be represented as finite f32",
            ));
        }
        let mut error = 0.0_f64;
        for i in 0..3 {
            let component = (relative[i] - f64::from(converted[i])).abs();
            if component != 0.0 {
                error = (error + component).next_up();
            }
        }
        Ok((converted, error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn camera(projection: Projection) -> Camera {
        Camera {
            eye_mm: [0.0, 0.0, 10.0],
            target_mm: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            projection,
            near_mm: 1.0,
            far_mm: 21.0,
            width: 200,
            height: 100,
            clip_planes: Vec::new(),
        }
    }
    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-10, "{a} != {b}");
    }
    fn ndc(matrix: Matrix4, point: [f64; 3]) -> [f64; 3] {
        let h: [f64; 4] = std::array::from_fn(|r| {
            dot([matrix[r][0], matrix[r][1], matrix[r][2]], point) + matrix[r][3]
        });
        [h[0] / h[3], h[1] / h[3], h[2] / h[3]]
    }
    #[test]
    fn orthographic_projection_pixel_centres_and_inverse_rays() {
        let frame = camera(Projection::Orthographic { width_mm: 20.0 })
            .frame()
            .unwrap();
        assert_eq!(frame.project([0.0; 3]).unwrap(), [100.0, 50.0, 10.0]);
        assert_eq!(frame.project([-10.0, 5.0, 0.0]).unwrap(), [0.0, 0.0, 10.0]);
        let (origin, direction) = frame.ray([0.5, 0.5]).unwrap();
        close(origin[0], -9.95);
        close(origin[1], 4.95);
        assert_eq!(direction, [0.0, 0.0, -1.0]);
        let projected = frame.project([origin[0], origin[1], 0.0]).unwrap();
        close(projected[0], 0.5);
        close(projected[1], 0.5);
    }
    #[test]
    fn perspective_depth_is_forward_mm_not_ray_distance() {
        let frame = camera(Projection::Perspective {
            vertical_fov_degrees: 90.0,
        })
        .frame()
        .unwrap();
        let point = [10.0, 5.0, 0.0];
        let p = frame.project(point).unwrap();
        close(p[0], 150.0);
        close(p[1], 25.0);
        close(p[2], 10.0);
        let (origin, direction) = frame.ray([p[0], p[1]]).unwrap();
        let distance = norm(sub(point, origin));
        assert!(distance > p[2]);
        for i in 0..3 {
            close(origin[i] + direction[i] * distance, point[i]);
        }
    }

    #[test]
    fn translated_side_view_has_independent_basis_and_projection_coordinates() {
        let mut camera = camera(Projection::Orthographic { width_mm: 20.0 });
        camera.eye_mm = [10.0, 20.0, 30.0];
        camera.target_mm = [11.0, 20.0, 30.0];
        camera.up = [0.0, 0.0, 1.0];
        let frame = camera.frame().unwrap();
        assert_eq!(frame.forward, [1.0, 0.0, 0.0]);
        assert_eq!(frame.right, [0.0, -1.0, 0.0]);
        assert_eq!(
            frame.project([15.0, 18.0, 31.0]).unwrap(),
            [120.0, 40.0, 5.0]
        );
        let n = ndc(frame.world_to_clip(), [15.0, 18.0, 31.0]);
        for value in n {
            close(value, 0.2);
        }
        let (origin, direction) = frame.ray([120.0, 40.0]).unwrap();
        assert_eq!(origin, [10.0, 18.0, 31.0]);
        assert_eq!(direction, [1.0, 0.0, 0.0]);
    }
    #[test]
    fn matrices_map_near_far_to_zero_one_and_match_projection() {
        for projection in [
            Projection::Orthographic { width_mm: 20.0 },
            Projection::Perspective {
                vertical_fov_degrees: 60.0,
            },
        ] {
            let frame = camera(projection).frame().unwrap();
            close(ndc(frame.world_to_clip(), [0.0, 0.0, 9.0])[2], 0.0);
            close(ndc(frame.world_to_clip(), [0.0, 0.0, -11.0])[2], 1.0);
            let point = [1.0, 2.0, 0.0];
            let n = ndc(frame.world_to_clip(), point);
            let p = frame.project(point).unwrap();
            close((n[0] + 1.0) * 100.0, p[0]);
            close((1.0 - n[1]) * 50.0, p[1]);
            let relative = ndc(frame.relative_world_to_clip(), sub(point, frame.origin_mm));
            for i in 0..3 {
                close(n[i], relative[i]);
            }
        }
    }
    #[test]
    fn clipping_and_behind_eye_behavior_are_explicit() {
        let mut camera = camera(Projection::Perspective {
            vertical_fov_degrees: 90.0,
        });
        camera.clip_planes.push([2.0, 0.0, 0.0, -2.0]);
        let frame = camera.frame().unwrap();
        assert!(frame.contains([1.0, 0.0, 0.0]).unwrap());
        assert!(!frame.contains([0.0, 0.0, 0.0]).unwrap());
        assert!(!frame.contains([2.0, 0.0, 9.5]).unwrap());
        assert!(!frame.contains([2.0, 0.0, -12.0]).unwrap());
        assert!(frame.project([0.0, 0.0, 11.0]).is_err());
        assert!(!frame.contains([0.0, 0.0, 11.0]).unwrap());
    }
    #[test]
    fn invalid_basis_ranges_and_nonfinite_scalars_are_rejected() {
        let base = camera(Projection::Orthographic { width_mm: 20.0 });
        for case in 0..9 {
            let mut bad = base.clone();
            match case {
                0 => bad.eye_mm[0] = f64::NAN,
                1 => bad.target_mm = bad.eye_mm,
                2 => bad.up = [0.0; 3],
                3 => bad.up = [0.0, 0.0, 1.0],
                4 => bad.width = 0,
                5 => bad.near_mm = bad.far_mm,
                6 => bad.far_mm = f64::INFINITY,
                7 => {
                    bad.projection = Projection::Perspective {
                        vertical_fov_degrees: 180.0,
                    }
                }
                _ => bad.clip_planes.push([0.0; 4]),
            }
            assert!(bad.frame().is_err(), "case {case}");
        }
    }

    #[test]
    fn plane_normalization_preserves_a_representable_large_offset() {
        let plane = normalized_plane([0.75, 0.75, 0.75, f64::MAX]).unwrap();
        let expected = f64::MAX / 0.75_f64.hypot(0.75).hypot(0.75);
        assert!(plane[3].is_finite());
        assert!((plane[3] / expected - 1.0).abs() < 4.0 * f64::EPSILON);
        for component in &plane[..3] {
            close(*component, 1.0 / 3.0_f64.sqrt());
        }
        let mut camera = camera(Projection::Orthographic { width_mm: 20.0 });
        camera.clip_planes.push([0.75, 0.75, 0.75, f64::MAX]);
        let frame = camera.frame().unwrap();
        assert_eq!(frame.clip_plane_count(), 1);
        assert!(frame.contains([0.0; 3]).unwrap());
        assert!(normalized_plane([0.25, 0.0, 0.0, f64::MAX]).is_err());
    }
    #[test]
    fn explicit_fit_contains_all_aabb_corners_and_honours_aspect() {
        let bounds = [[-4.0, -2.0, -1.0], [6.0, 3.0, 7.0]];
        let camera =
            Camera::fit_orthographic(bounds, [1.0, 2.0, -3.0], [0.0, 0.0, 1.0], 160, 90, 1.0)
                .unwrap();
        let frame = camera.frame().unwrap();
        for mask in 0..8 {
            assert!(
                frame
                    .contains(std::array::from_fn(|i| bounds[(mask >> i) & 1][i]))
                    .unwrap()
            );
        }
        assert!(dot(frame.forward, unit([1.0, 2.0, -3.0], "direction").unwrap()) > 1.0 - 1e-12);
    }
    #[test]
    fn relative_f32_preserves_small_geometry_at_large_world_origin() {
        let mut camera = camera(Projection::Orthographic { width_mm: 20.0 });
        camera.eye_mm[0] = 1e12;
        camera.target_mm[0] = 1e12;
        let frame = camera.frame().unwrap();
        let (relative, error) = frame.relative_f32([1e12 + 0.125, 0.0, 0.0]).unwrap();
        assert_eq!(relative, [0.125, 0.0, -10.0]);
        assert_eq!(error, 0.0);
        assert!(frame.relative_f32([f64::MAX, 0.0, 0.0]).is_err());
        assert!(frame.ray([f64::NAN, 1.0]).is_err());
    }

    #[test]
    fn reported_f32_conversion_bound_covers_nonexact_coordinate_conversion() {
        let frame = camera(Projection::Orthographic { width_mm: 20.0 })
            .frame()
            .unwrap();
        let point = [1.0 / 3.0, 2.0 / 7.0, 10.0 + 4.0 / 9.0];
        let (converted, bound) = frame.relative_f32(point).unwrap();
        let actual = norm(std::array::from_fn(|i| {
            point[i] - frame.origin_mm[i] - f64::from(converted[i])
        }));
        assert!(bound > 0.0);
        assert!(bound >= actual);
    }

    #[test]
    fn both_projections_require_positive_near_depth_for_foreground() {
        for projection in [
            Projection::Orthographic { width_mm: 20.0 },
            Projection::Perspective {
                vertical_fov_degrees: 60.0,
            },
        ] {
            let mut view = camera(projection);
            for near in [0.0, -0.0, -1.0] {
                view.near_mm = near;
                let e = view.frame().unwrap_err();
                assert_eq!(e.code, "invalid_camera");
                assert_eq!(e.field.as_deref(), Some("near_mm/far_mm"));
            }
            view.near_mm = 1.0;
            let frame = view.frame().unwrap();
            assert!(frame.contains([0.0, 0.0, 9.0]).unwrap());
            assert!(!frame.contains(view.eye_mm).unwrap());
            assert_eq!(frame.project([0.0, 0.0, 9.0]).unwrap()[2], 1.0);
        }
    }

    #[test]
    fn camera_and_each_projection_reject_unknown_fields() {
        for projection in [
            Projection::Orthographic { width_mm: 20.0 },
            Projection::Perspective {
                vertical_fov_degrees: 60.0,
            },
        ] {
            let original = camera(projection);
            let mut json = serde_json::to_value(&original).unwrap();
            assert_eq!(
                serde_json::from_value::<Camera>(json.clone()).unwrap(),
                original
            );
            json["near_mn"] = serde_json::json!(0.0);
            let e = serde_json::from_value::<Camera>(json).unwrap_err();
            assert!(e.to_string().contains("near_mn"));
            let mut json = serde_json::to_value(&projection).unwrap();
            json["widht_mm"] = serde_json::json!(1.0);
            let e = serde_json::from_value::<Projection>(json).unwrap_err();
            assert!(e.to_string().contains("widht_mm"));
            assert!(e.to_string().contains("unknown field"));
        }
    }
}
