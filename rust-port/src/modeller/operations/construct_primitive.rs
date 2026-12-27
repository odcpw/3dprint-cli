//! Bounded closed primitive bases in the declared millimetre frame.
//! This leaf has no sculpture input and makes no Boolean-attachment claim.
use super::construct_holes::{self, PrismHole};
use super::{Work, cut, edit_error};
use crate::modeller::mesh::{Mesh, ModelError, ModelResult};
use robust::{Coord, orient2d};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

pub const MAX_ELLIPSE_SEGMENTS: u16 = 4096;
const MAX_ID_BYTES: usize = 128;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PrimitiveShape {
    Box,
    /// A straight cylinder with an inscribed elliptical polygon footprint.
    /// Cardinal vertices fix all four declared horizontal extrema exactly.
    EllipticCylinder {
        segments: u16,
    },
    /// Closed, flat-capped polygonal frusta between explicitly declared rings.
    /// This is piecewise linear; it does not imply a fillet or curved surface.
    EllipticProfile {
        segments: u16,
        rings: Vec<ProfileRing>,
    },
    /// One closed, straight-sided polygon extruded over the full height.
    /// Coordinates are normalized within the declared width/depth bounds.
    /// Optional inner holes (world millimetres) are through holes or blind recesses; they
    /// require an explicit `min_wall_mm` (see `construct_holes`).
    PolygonPrism {
        outline_uv: Vec<[f64; 2]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        holes: Vec<PrismHole>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_wall_mm: Option<f64>,
    },
    /// A simple closed meridian polygon, revolved about z with an elliptical
    /// footprint. Each point is [radius_fraction, height_fraction]. Axis
    /// contact, when present, is one edge with two distinct-height endpoints.
    EllipticRevolve {
        segments: u16,
        profile_rz: Vec<[f64; 2]>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRing {
    pub height_fraction: f64,
    pub radial_scale: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrimitiveParams {
    pub id: String,
    pub shape: PrimitiveShape,
    pub center_xy_mm: [f64; 2],
    pub z_min_mm: f64,
    pub width_mm: f64,
    pub depth_mm: f64,
    pub height_mm: f64,
    /// Must name an entry in the caller's material table when present.
    pub material: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum PrimitiveFaceRole {
    Bottom { segment: u16 },
    Top { segment: u16 },
    Side { segment: u16 },
    /// Wall of declared hole `hole` (index in `holes`), facing into the hole.
    HoleWall { hole: u16, segment: u16 },
    /// Ceiling of a blind recess, facing its open side.
    HoleCeiling { hole: u16, segment: u16 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrimitiveResult {
    pub mesh: Mesh,
    /// One source role for each triangle, retained for a later union's source-face map.
    pub face_roles: Vec<PrimitiveFaceRole>,
    /// Exact extrema of the returned f64 positions, in the declared mm frame.
    pub bounds_mm: [[f64; 3]; 2],
    /// Volume of this closed polygonal primitive, before any attachment/union.
    pub polygon_volume_mm3: f64,
}

fn refuse(field: &str, why: impl Into<String>) -> ModelError {
    edit_error("edit_primitive_invalid", field, why, 2)
}

fn numeric_refusal(field: &str) -> ModelError {
    edit_error(
        "edit_primitive_unrepresentable",
        field,
        "Requested dimensions collapse or lose ordinary f64 resolution at this offset",
        2,
    )
}

fn interval(center: f64, size: f64, field: &str) -> ModelResult<(f64, f64)> {
    if !center.is_finite() || !size.is_finite() || size <= 0.0 {
        return Err(refuse(
            field,
            "Require finite centre and positive finite size",
        ));
    }
    let half = size * 0.5;
    let lo = center - half;
    let hi = center + half;
    let actual = hi - lo;
    // This is a representability gate, not mesh welding or a geometric epsilon.
    // It rejects e.g. a 1 mm base requested at a 1e20 mm offset.
    if !lo.is_finite()
        || !hi.is_finite()
        || !actual.is_finite()
        || actual <= 0.0
        || ((actual - size) / size).abs() > 1.0e-9
    {
        return Err(numeric_refusal(field));
    }
    Ok((lo, hi))
}

fn z_interval(z_min: f64, height: f64) -> ModelResult<(f64, f64)> {
    if !z_min.is_finite() || !height.is_finite() || height <= 0.0 {
        return Err(refuse(
            "height_mm",
            "Require finite z_min and positive finite height",
        ));
    }
    let z_max = z_min + height;
    let actual = z_max - z_min;
    if !z_max.is_finite()
        || !actual.is_finite()
        || actual <= 0.0
        || ((actual - height) / height).abs() > 1.0e-9
    {
        return Err(numeric_refusal("height_mm"));
    }
    Ok((z_min, z_max))
}

fn segment_count(shape: &PrimitiveShape) -> ModelResult<usize> {
    match shape {
        PrimitiveShape::Box => Ok(4),
        PrimitiveShape::EllipticCylinder { segments }
        | PrimitiveShape::EllipticProfile { segments, .. }
        | PrimitiveShape::EllipticRevolve { segments, .. }
            if (4..=MAX_ELLIPSE_SEGMENTS).contains(segments) && segments % 4 == 0 =>
        {
            Ok(*segments as usize)
        }
        PrimitiveShape::EllipticCylinder { .. }
        | PrimitiveShape::EllipticProfile { .. }
        | PrimitiveShape::EllipticRevolve { .. } => Err(refuse(
            "shape.segments",
            format!("Require 4..={MAX_ELLIPSE_SEGMENTS} segments divisible by four"),
        )),
        PrimitiveShape::PolygonPrism { .. } => Err(refuse(
            "shape",
            "PolygonPrism uses its own outline vertex count",
        )),
    }
}

fn outline_count(outline_uv: &[[f64; 2]]) -> ModelResult<usize> {
    let n = outline_uv.len();
    if !(3..=4096).contains(&n) {
        return Err(refuse(
            "shape.outline_uv",
            "Require 3..=4096 outline vertices",
        ));
    }
    let mut extrema = [false; 4];
    for &point in outline_uv {
        if point
            .iter()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err(refuse(
                "shape.outline_uv",
                "Require finite normalized u,v coordinates in [0,1]",
            ));
        }
        extrema[0] |= point[0] == 0.0;
        extrema[1] |= point[0] == 1.0;
        extrema[2] |= point[1] == 0.0;
        extrema[3] |= point[1] == 1.0;
    }
    if !extrema.into_iter().all(|x| x) {
        return Err(refuse(
            "shape.outline_uv",
            "Outline must attain u=0, u=1, v=0 and v=1",
        ));
    }
    Ok(n)
}

fn ring_count(shape: &PrimitiveShape) -> ModelResult<usize> {
    let PrimitiveShape::EllipticProfile { rings, .. } = shape else {
        return Ok(2);
    };
    if !(2..=64).contains(&rings.len()) {
        return Err(refuse("shape.rings", "Require 2..=64 profile rings"));
    }
    if rings[0].height_fraction != 0.0 || rings[rings.len() - 1].height_fraction != 1.0 {
        return Err(refuse(
            "shape.rings",
            "First ring height must be 0 and last must be 1",
        ));
    }
    let mut has_maximum = false;
    for (i, ring) in rings.iter().enumerate() {
        if !ring.height_fraction.is_finite()
            || !(0.0..=1.0).contains(&ring.height_fraction)
            || (i > 0 && ring.height_fraction <= rings[i - 1].height_fraction)
        {
            return Err(refuse(
                "shape.rings.height_fraction",
                "Require finite heights in [0,1], strictly increasing",
            ));
        }
        if !ring.radial_scale.is_finite() || ring.radial_scale <= 0.0 || ring.radial_scale > 1.0 {
            return Err(refuse(
                "shape.rings.radial_scale",
                "Require finite radial scales with 0 < scale <= 1",
            ));
        }
        has_maximum |= ring.radial_scale == 1.0;
    }
    if !has_maximum {
        return Err(refuse(
            "shape.rings.radial_scale",
            "At least one ring must attain the declared maximum footprint (scale 1)",
        ));
    }
    Ok(rings.len())
}

fn ring_at(shape: &PrimitiveShape, i: usize) -> ProfileRing {
    match shape {
        PrimitiveShape::EllipticProfile { rings, .. } => rings[i],
        _ => ProfileRing {
            height_fraction: i as f64,
            radial_scale: 1.0,
        },
    }
}

fn revolve_profile_count(profile_rz: &[[f64; 2]]) -> ModelResult<usize> {
    let m = profile_rz.len();
    if !(3..=128).contains(&m) {
        return Err(refuse(
            "shape.profile_rz",
            "Require 3..=128 meridian vertices",
        ));
    }
    let mut radius_max = false;
    let mut z_min = false;
    let mut z_max = false;
    let mut axis_count = 0;
    let mut first_axis = 0;
    let mut last_axis = 0;
    for (i, &point) in profile_rz.iter().enumerate() {
        if point
            .iter()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err(refuse(
                "shape.profile_rz",
                "Require finite normalized r,z in [0,1]",
            ));
        }
        radius_max |= point[0] == 1.0;
        z_min |= point[1] == 0.0;
        z_max |= point[1] == 1.0;
        if point[0] == 0.0 {
            if axis_count == 0 {
                first_axis = i;
            }
            axis_count += 1;
            last_axis = i;
        }
        if point == profile_rz[(i + 1) % m] {
            return Err(refuse(
                "shape.profile_rz",
                format!("Meridian edge {i} collapses"),
            ));
        }
    }
    if !(radius_max && z_min && z_max) {
        return Err(refuse(
            "shape.profile_rz",
            "Meridian must attain radius 1, height 0 and height 1",
        ));
    }
    if axis_count == 1
        || axis_count > 2
        || (axis_count == 2
            && (first_axis + 1 != last_axis && !(first_axis == 0 && last_axis == m - 1)))
    {
        return Err(refuse(
            "shape.profile_rz",
            "Axis contact requires exactly two adjacent distinct-height endpoints forming an edge",
        ));
    }
    Ok(m)
}

fn revolve_face_count(segments: usize, profile_rz: &[[f64; 2]]) -> ModelResult<usize> {
    let m = revolve_profile_count(profile_rz)?;
    let mut panels = 0usize;
    for i in 0..m {
        let a_axis = profile_rz[i][0] == 0.0;
        let b_axis = profile_rz[(i + 1) % m][0] == 0.0;
        panels += match (a_axis, b_axis) {
            (true, true) => 0,
            (true, false) | (false, true) => 1,
            (false, false) => 2,
        };
    }
    segments
        .checked_mul(panels)
        .ok_or_else(|| numeric_refusal("shape.profile_rz"))
}

/// Validates the shape and returns its exact triangle count before allocation.
/// Existing Box/EllipticCylinder shapes retain 4*n faces.
pub(super) fn primitive_face_count(params: &PrimitiveParams) -> ModelResult<usize> {
    if let PrimitiveShape::EllipticRevolve {
        segments,
        profile_rz,
    } = &params.shape
    {
        let n = segment_count(&params.shape)?;
        debug_assert_eq!(n, *segments as usize);
        return revolve_face_count(n, profile_rz);
    }
    if let PrimitiveShape::PolygonPrism {
        outline_uv, holes, ..
    } = &params.shape
    {
        let n = outline_count(outline_uv)?;
        if !holes.is_empty() {
            return construct_holes::face_count(n, holes);
        }
        return n
            .checked_mul(4)
            .and_then(|faces| faces.checked_sub(4))
            .ok_or_else(|| numeric_refusal("shape.outline_uv"));
    }
    let n = segment_count(&params.shape)?;
    let rings = ring_count(&params.shape)?;
    n.checked_mul(2)
        .and_then(|count| count.checked_mul(rings))
        .ok_or_else(|| numeric_refusal("shape"))
}

fn xy(
    shape: &PrimitiveShape,
    i: usize,
    n: usize,
    center: [f64; 2],
    bounds: [[f64; 2]; 2],
) -> [f64; 2] {
    let [[xmin, ymin], [xmax, ymax]] = bounds;
    match shape {
        PrimitiveShape::Box => match i {
            0 => [xmin, ymin],
            1 => [xmax, ymin],
            2 => [xmax, ymax],
            _ => [xmin, ymax],
        },
        PrimitiveShape::EllipticCylinder { .. }
        | PrimitiveShape::EllipticProfile { .. }
        | PrimitiveShape::EllipticRevolve { .. } => match i {
            0 => [xmax, center[1]],
            k if k == n / 4 => [center[0], ymax],
            k if k == n / 2 => [xmin, center[1]],
            k if k == 3 * n / 4 => [center[0], ymin],
            _ => {
                let angle = std::f64::consts::TAU * (i as f64) / (n as f64);
                let (s, c) = angle.sin_cos();
                [
                    center[0] + ((xmax - xmin) * 0.5) * c,
                    center[1] + ((ymax - ymin) * 0.5) * s,
                ]
            }
        },
        PrimitiveShape::PolygonPrism { .. } => unreachable!("polygon prism uses mapped outline"),
    }
}

/// Generates one closed, outward-oriented base. `material_count` is the
/// caller's exact material-table length. No sculpture is read or changed.
pub fn construct_primitive(
    params: &PrimitiveParams,
    material_count: usize,
    work: &mut Work,
) -> ModelResult<PrimitiveResult> {
    let before = work.resident_bytes();
    let result = construct_inner(params, material_count, work);
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

fn construct_inner(
    params: &PrimitiveParams,
    material_count: usize,
    work: &mut Work,
) -> ModelResult<PrimitiveResult> {
    work.check()?;
    if params.id.is_empty()
        || params.id.len() > MAX_ID_BYTES
        || !params
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(refuse(
            "id",
            "Require a nonempty 128-byte-or-less ASCII mesh ID using letters, digits, _, - or .",
        ));
    }
    if params
        .material
        .is_some_and(|material| material as usize >= material_count)
    {
        return Err(refuse(
            "material",
            "Material index is outside the caller's material table",
        ));
    }
    if let PrimitiveShape::PolygonPrism {
        outline_uv,
        holes,
        min_wall_mm,
    } = &params.shape
    {
        if holes.is_empty() && min_wall_mm.is_some() {
            return Err(refuse(
                "shape.min_wall_mm",
                "min_wall_mm constrains declared holes; omit it when there are none",
            ));
        }
        return construct_polygon_prism(params, outline_uv, holes, *min_wall_mm, work);
    }
    if let PrimitiveShape::EllipticRevolve {
        segments,
        profile_rz,
    } = &params.shape
    {
        return construct_elliptic_revolve(params, *segments as usize, profile_rz, work);
    }
    let n = segment_count(&params.shape)?;
    let rings = ring_count(&params.shape)?;
    let (xmin, xmax) = interval(params.center_xy_mm[0], params.width_mm, "width_mm")?;
    let (ymin, ymax) = interval(params.center_xy_mm[1], params.depth_mm, "depth_mm")?;
    let (zmin, zmax) = z_interval(params.z_min_mm, params.height_mm)?;
    let expected_bounds = [[xmin, ymin, zmin], [xmax, ymax, zmax]];
    let vertex_count = n
        .checked_mul(rings)
        .and_then(|x| x.checked_add(2))
        .ok_or_else(|| numeric_refusal("shape.segments"))?;
    let face_count = primitive_face_count(params)?;
    let mut positions = work.vec::<[f64; 3]>(vertex_count)?;
    let center = Coord {
        x: params.center_xy_mm[0],
        y: params.center_xy_mm[1],
    };
    let height = zmax - zmin;
    let mut maximum_twice_area = 0.0_f64;
    let mut previous_z: Option<f64> = None;
    for ring_index in 0..rings {
        work.check()?;
        let spec = ring_at(&params.shape, ring_index);
        let z = if ring_index == 0 {
            zmin
        } else if ring_index == rings - 1 {
            zmax
        } else {
            zmin + height * spec.height_fraction
        };
        if !z.is_finite() {
            return Err(numeric_refusal("shape.rings.height_fraction"));
        }
        if let Some(last_z) = previous_z {
            let previous_fraction = ring_at(&params.shape, ring_index - 1).height_fraction;
            let requested_gap = params.height_mm * (spec.height_fraction - previous_fraction);
            let actual_gap = z - last_z;
            if !requested_gap.is_finite()
                || requested_gap <= 0.0
                || !actual_gap.is_finite()
                || actual_gap <= 0.0
                || ((actual_gap - requested_gap) / requested_gap).abs() > 1.0e-9
            {
                return Err(numeric_refusal("shape.rings.height_fraction"));
            }
        }
        previous_z = Some(z);
        let start = positions.len();
        for i in 0..n {
            work.step(1)?;
            if i & 63 == 0 {
                work.check()?;
            }
            let maximum = xy(
                &params.shape,
                i,
                n,
                params.center_xy_mm,
                [[xmin, ymin], [xmax, ymax]],
            );
            let [x, y] = if spec.radial_scale == 1.0 {
                maximum
            } else {
                [
                    center.x + (maximum[0] - center.x) * spec.radial_scale,
                    center.y + (maximum[1] - center.y) * spec.radial_scale,
                ]
            };
            if !x.is_finite() || !y.is_finite() || x < xmin || x > xmax || y < ymin || y > ymax {
                return Err(numeric_refusal("shape.rings.radial_scale"));
            }
            positions.push([x, y, z]);
        }
        if matches!(&params.shape, PrimitiveShape::EllipticProfile { .. }) {
            // A positive robust orientation alone does not prove the requested
            // footprint survived translation/rounding. The volume formula uses
            // ideal radial scales, so reject distorted cardinal extents.
            let requested_width = params.width_mm * spec.radial_scale;
            let requested_depth = params.depth_mm * spec.radial_scale;
            let actual_width = positions[start][0] - positions[start + n / 2][0];
            let actual_depth = positions[start + n / 4][1] - positions[start + 3 * n / 4][1];
            let represented = |actual: f64, requested: f64| {
                actual.is_finite()
                    && requested.is_finite()
                    && actual > 0.0
                    && requested > 0.0
                    && ((actual - requested) / requested).abs() <= 1.0e-9
            };
            if !represented(actual_width, requested_width)
                || !represented(actual_depth, requested_depth)
            {
                return Err(numeric_refusal("shape.rings.radial_scale"));
            }
        }
        // Every ring must retain distinct positive-area spokes. Neither a
        // collapsed XY pair nor a zero-area annulus is silently welded away.
        let mut twice_area = 0.0_f64;
        for i in 0..n {
            work.step(1)?;
            if i & 63 == 0 {
                work.check()?;
            }
            let a = positions[start + i];
            let b = positions[start + (i + 1) % n];
            let orientation = orient2d(
                center,
                Coord { x: a[0], y: a[1] },
                Coord { x: b[0], y: b[1] },
            );
            if !orientation.is_finite() || orientation <= 0.0 {
                return Err(numeric_refusal("shape.rings.radial_scale"));
            }
            let ax = a[0] - center.x;
            let ay = a[1] - center.y;
            let bx = b[0] - center.x;
            let by = b[1] - center.y;
            twice_area += ax * by - ay * bx;
        }
        if !twice_area.is_finite() || twice_area <= 0.0 {
            return Err(numeric_refusal("shape.rings.radial_scale"));
        }
        if spec.radial_scale == 1.0 {
            maximum_twice_area = twice_area;
        }
    }
    let volume = if matches!(&params.shape, PrimitiveShape::EllipticProfile { .. }) {
        let area = maximum_twice_area * 0.5;
        let mut total = 0.0_f64;
        for band in 0..rings - 1 {
            work.step(1)?;
            let low = ring_at(&params.shape, band).radial_scale;
            let high = ring_at(&params.shape, band + 1).radial_scale;
            let dz = positions[(band + 1) * n][2] - positions[band * n][2];
            // Exact volume of a linear frustum over the inscribed polygon.
            total += area * dz * ((low * low + low * high + high * high) / 3.0);
        }
        total
    } else {
        // Preserve the existing straight-prism volume calculation exactly.
        (maximum_twice_area * 0.5) * height
    };
    if !volume.is_finite() || volume <= 0.0 {
        return Err(numeric_refusal("volume"));
    }
    let bottom_center =
        u32::try_from(positions.len()).map_err(|_| numeric_refusal("shape.segments"))?;
    positions.push([center.x, center.y, zmin]);
    let top_center =
        u32::try_from(positions.len()).map_err(|_| numeric_refusal("shape.segments"))?;
    positions.push([center.x, center.y, zmax]);
    let mut triangles = work.vec::<[u32; 3]>(face_count)?;
    let mut face_roles = work.vec::<PrimitiveFaceRole>(face_count)?;
    let mut face_materials = work.vec::<Option<u32>>(face_count)?;
    for i in 0..n {
        work.step((rings * 2) as u64)?;
        if i & 63 == 0 {
            work.check()?;
        }
        let j = (i + 1) % n;
        let (a, b) = (i as u32, j as u32);
        let (ta, tb) = (((rings - 1) * n + i) as u32, ((rings - 1) * n + j) as u32);
        let segment = i as u16;
        for (tri, role) in [
            ([bottom_center, b, a], PrimitiveFaceRole::Bottom { segment }),
            ([top_center, ta, tb], PrimitiveFaceRole::Top { segment }),
        ] {
            triangles.push(tri);
            face_roles.push(role);
            face_materials.push(params.material);
        }
        for band in 0..rings - 1 {
            let (low_a, low_b) = ((band * n + i) as u32, (band * n + j) as u32);
            let (high_a, high_b) = (((band + 1) * n + i) as u32, ((band + 1) * n + j) as u32);
            for tri in [[low_a, low_b, high_b], [low_a, high_b, high_a]] {
                triangles.push(tri);
                face_roles.push(PrimitiveFaceRole::Side { segment });
                face_materials.push(params.material);
            }
        }
    }
    let mut observed = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    for p in &positions {
        work.step(1)?;
        for axis in 0..3 {
            observed[0][axis] = observed[0][axis].min(p[axis]);
            observed[1][axis] = observed[1][axis].max(p[axis]);
        }
    }
    if observed != expected_bounds {
        return Err(numeric_refusal("bounds_mm"));
    }
    work.admit(params.id.len() as u64)?;
    let mut id = String::new();
    id.try_reserve_exact(params.id.len())
        .map_err(|_| numeric_refusal("id"))?;
    id.push_str(&params.id);
    work.check()?;
    Ok(PrimitiveResult {
        mesh: Mesh {
            id,
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials,
        },
        face_roles,
        bounds_mm: observed,
        polygon_volume_mm3: volume,
    })
}

fn check_revolve_loop(loop_rz: &Vec<[f64; 2]>, work: &mut Work) -> ModelResult<()> {
    let m = loop_rz.len();
    for i in 0..m {
        work.step(1)?;
        let a = loop_rz[(i + m - 1) % m];
        let b = loop_rz[i];
        let c = loop_rz[(i + 1) % m];
        if orient2d(
            Coord { x: a[0], y: a[1] },
            Coord { x: b[0], y: b[1] },
            Coord { x: c[0], y: c[1] },
        ) == 0.0
            && (((a[0] < b[0] && c[0] < b[0]) || (a[0] > b[0] && c[0] > b[0]))
                || ((a[1] < b[1] && c[1] < b[1]) || (a[1] > b[1] && c[1] > b[1])))
        {
            return Err(refuse(
                "shape.profile_rz",
                format!("Meridian backtracks at {i}"),
            ));
        }
    }
    cut::check_loops(std::slice::from_ref(loop_rz), work).map_err(|e| {
        if e.code == "edit_cut_refused" {
            refuse("shape.profile_rz", e.message)
        } else {
            e
        }
    })
}

fn construct_elliptic_revolve(
    params: &PrimitiveParams,
    segments: usize,
    profile_rz: &[[f64; 2]],
    work: &mut Work,
) -> ModelResult<PrimitiveResult> {
    let n = segment_count(&params.shape)?;
    debug_assert_eq!(n, segments);
    let m = revolve_profile_count(profile_rz)?;
    let face_count = revolve_face_count(n, profile_rz)?;
    let axis_count = profile_rz.iter().filter(|p| p[0] == 0.0).count();
    let vertex_count = (m - axis_count)
        .checked_mul(n)
        .and_then(|x| x.checked_add(axis_count))
        .ok_or_else(|| numeric_refusal("shape.profile_rz"))?;
    let (xmin, xmax) = interval(params.center_xy_mm[0], params.width_mm, "width_mm")?;
    let (ymin, ymax) = interval(params.center_xy_mm[1], params.depth_mm, "depth_mm")?;
    let (zmin, zmax) = z_interval(params.z_min_mm, params.height_mm)?;
    let expected_bounds = [[xmin, ymin, zmin], [xmax, ymax, zmax]];
    let center = params.center_xy_mm;

    // The same simple-loop check used by polygon prisms also rejects touching
    // non-neighbour edges. Normalize winding by reversing only the tail.
    let mut profile = work.vec::<[f64; 2]>(m)?;
    for &point in profile_rz {
        work.step(1)?;
        profile.push(point);
    }
    let origin = profile[0];
    let mut twice_area = 0.0;
    for i in 1..m - 1 {
        work.step(1)?;
        let a = [profile[i][0] - origin[0], profile[i][1] - origin[1]];
        let b = [profile[i + 1][0] - origin[0], profile[i + 1][1] - origin[1]];
        twice_area += a[0] * b[1] - a[1] * b[0];
    }
    if !twice_area.is_finite() || twice_area == 0.0 {
        return Err(refuse("shape.profile_rz", "Meridian has zero signed area"));
    }
    if twice_area < 0.0 {
        profile[1..].reverse();
    }
    check_revolve_loop(&profile, work)?;

    let mut starts = work.vec::<usize>(m)?;
    let mut positions = work.vec::<[f64; 3]>(vertex_count)?;
    let ellipse = PrimitiveShape::EllipticCylinder { segments: n as u16 };
    for &[r, h] in &profile {
        work.check()?;
        starts.push(positions.len());
        let z = if h == 0.0 {
            zmin
        } else if h == 1.0 {
            zmax
        } else {
            zmin + (zmax - zmin) * h
        };
        if !z.is_finite() || z < zmin || z > zmax {
            return Err(numeric_refusal("shape.profile_rz"));
        }
        if r == 0.0 {
            work.step(1)?;
            positions.push([center[0], center[1], z]);
            continue;
        }
        for k in 0..n {
            work.step(1)?;
            if k & 63 == 0 {
                work.check()?;
            }
            let maximum = xy(&ellipse, k, n, center, [[xmin, ymin], [xmax, ymax]]);
            let [x, y] = if r == 1.0 {
                maximum
            } else {
                [
                    center[0] + (maximum[0] - center[0]) * r,
                    center[1] + (maximum[1] - center[1]) * r,
                ]
            };
            if !x.is_finite() || !y.is_finite() || x < xmin || x > xmax || y < ymin || y > ymax {
                return Err(numeric_refusal("shape.profile_rz"));
            }
            positions.push([x, y, z]);
        }
        let start = *starts.last().unwrap();
        if !represented_edge(
            r,
            params.width_mm,
            positions[start][0] - positions[start + n / 2][0],
        ) || !represented_edge(
            r,
            params.depth_mm,
            positions[start + n / 4][1] - positions[start + 3 * n / 4][1],
        ) {
            return Err(numeric_refusal("shape.profile_rz"));
        }
    }
    // Translation can turn a narrow, normalized gap into a real contact.
    // Compare local radial distances so a large world center does not bury
    // the intersection test in cancellation. Reuse one admitted buffer.
    let mut mapped = work.vec::<[f64; 2]>(m)?;
    for (k, coord) in [(0, 0), (n / 4, 1), (n / 2, 0), (3 * n / 4, 1)] {
        work.check()?;
        mapped.clear();
        for i in 0..m {
            work.step(1)?;
            let point = positions[starts[i] + if profile[i][0] == 0.0 { 0 } else { k }];
            let radial = (point[coord] - center[coord]).abs();
            let height = point[2] - zmin;
            if !radial.is_finite() || !height.is_finite() {
                return Err(numeric_refusal("shape.profile_rz"));
            }
            mapped.push([radial, height]);
        }
        check_revolve_loop(&mapped, work).map_err(|error| {
            // The normalized meridian already passed. A geometric failure in
            // placed coordinates is loss of representation, not invalid input.
            if error.code == "edit_primitive_invalid" {
                numeric_refusal("shape.profile_rz")
            } else {
                error
            }
        })?;
    }
    drop(mapped);
    work.release((m * size_of::<[f64; 2]>()) as u64);
    for i in 0..m {
        work.step(1)?;
        let j = (i + 1) % m;
        let dr = profile[j][0] - profile[i][0];
        let dh = profile[j][1] - profile[i][1];
        let a = starts[i];
        let b = starts[j];
        if !represented_edge(dh, params.height_mm, positions[b][2] - positions[a][2]) {
            return Err(numeric_refusal("shape.profile_rz"));
        }
        let radial = |start: usize, k: usize, axis: usize, coord: usize| {
            if profile[axis][0] == 0.0 {
                center[coord]
            } else {
                positions[start + k][coord]
            }
        };
        let half_width = params.width_mm * 0.5;
        let half_depth = params.depth_mm * 0.5;
        if !represented_edge(dr, half_width, radial(b, 0, j, 0) - radial(a, 0, i, 0))
            || !represented_edge(
                dr,
                half_width,
                radial(a, n / 2, i, 0) - radial(b, n / 2, j, 0),
            )
            || !represented_edge(
                dr,
                half_depth,
                radial(b, n / 4, j, 1) - radial(a, n / 4, i, 1),
            )
            || !represented_edge(
                dr,
                half_depth,
                radial(a, 3 * n / 4, i, 1) - radial(b, 3 * n / 4, j, 1),
            )
        {
            return Err(numeric_refusal("shape.profile_rz"));
        }
    }

    let mut triangles = work.vec::<[u32; 3]>(face_count)?;
    let mut face_roles = work.vec::<PrimitiveFaceRole>(face_count)?;
    let mut face_materials = work.vec::<Option<u32>>(face_count)?;
    for i in 0..m {
        work.check()?;
        let j = (i + 1) % m;
        let (a_axis, b_axis) = (profile[i][0] == 0.0, profile[j][0] == 0.0);
        if a_axis && b_axis {
            continue;
        }
        let role_at = |segment| {
            if profile[i][1] == profile[j][1] {
                if profile[j][0] > profile[i][0] {
                    PrimitiveFaceRole::Bottom { segment }
                } else {
                    PrimitiveFaceRole::Top { segment }
                }
            } else {
                PrimitiveFaceRole::Side { segment }
            }
        };
        for k in 0..n {
            work.step(if a_axis || b_axis { 1 } else { 2 })?;
            if k & 63 == 0 {
                work.check()?;
            }
            let next = (k + 1) % n;
            let (a, b) = (starts[i] as u32, starts[j] as u32);
            let rows = if a_axis {
                [[a, b + next as u32, b + k as u32], [0; 3]]
            } else if b_axis {
                [[a + k as u32, a + next as u32, b], [0; 3]]
            } else {
                [
                    [a + k as u32, b + next as u32, b + k as u32],
                    [a + k as u32, a + next as u32, b + next as u32],
                ]
            };
            let count = if a_axis || b_axis { 1 } else { 2 };
            for row in rows.into_iter().take(count) {
                triangles.push(row);
                face_roles.push(role_at(k as u16));
                face_materials.push(params.material);
            }
        }
    }
    debug_assert_eq!(triangles.len(), face_count);
    work.release((m * size_of::<usize>() + m * size_of::<[f64; 2]>()) as u64);
    drop(starts);
    drop(profile);

    let mut observed = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    for p in &positions {
        work.step(1)?;
        for axis in 0..3 {
            observed[0][axis] = observed[0][axis].min(p[axis]);
            observed[1][axis] = observed[1][axis].max(p[axis]);
        }
    }
    if observed != expected_bounds {
        return Err(numeric_refusal("bounds_mm"));
    }
    // An anchored determinant measures the returned triangles, rather than
    // an ideal ellipse or the requested normalized meridian.
    let mut volume_six = 0.0;
    let mut correction = 0.0;
    for (i, row) in triangles.iter().enumerate() {
        work.step(1)?;
        if i & 255 == 0 {
            work.check()?;
        }
        let p = row.map(|v| {
            let q = positions[v as usize];
            [q[0] - center[0], q[1] - center[1], q[2] - zmin]
        });
        let u = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
        let v = [p[2][0] - p[0][0], p[2][1] - p[0][1], p[2][2] - p[0][2]];
        let normal = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let area_squared = normal.iter().map(|x| x * x).sum::<f64>();
        if !area_squared.is_finite() || area_squared <= 0.0 {
            return Err(numeric_refusal("shape.profile_rz"));
        }
        let term = p[0][0] * (p[1][1] * p[2][2] - p[1][2] * p[2][1])
            + p[0][1] * (p[1][2] * p[2][0] - p[1][0] * p[2][2])
            + p[0][2] * (p[1][0] * p[2][1] - p[1][1] * p[2][0]);
        let y = term - correction;
        let next = volume_six + y;
        correction = (next - volume_six) - y;
        volume_six = next;
    }
    let volume = volume_six / 6.0;
    if !volume.is_finite() || volume <= 0.0 {
        return Err(numeric_refusal("volume"));
    }
    work.admit(params.id.len() as u64)?;
    let mut id = String::new();
    id.try_reserve_exact(params.id.len())
        .map_err(|_| numeric_refusal("id"))?;
    id.push_str(&params.id);
    work.check()?;
    Ok(PrimitiveResult {
        mesh: Mesh {
            id,
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials,
        },
        face_roles,
        bounds_mm: observed,
        polygon_volume_mm3: volume,
    })
}

fn represented_edge(requested_fraction: f64, dimension: f64, actual: f64) -> bool {
    if requested_fraction == 0.0 {
        return actual == 0.0;
    }
    let requested = dimension * requested_fraction;
    requested.is_finite()
        && requested != 0.0
        && actual.is_finite()
        && ((actual - requested) / requested).abs() <= 1.0e-9
}

fn construct_polygon_prism(
    params: &PrimitiveParams,
    outline_uv: &[[f64; 2]],
    holes: &[PrismHole],
    min_wall_mm: Option<f64>,
    work: &mut Work,
) -> ModelResult<PrimitiveResult> {
    let n = outline_count(outline_uv)?;
    let face_count = primitive_face_count(params)?;
    let vertex_count = n
        .checked_mul(2)
        .ok_or_else(|| numeric_refusal("shape.outline_uv"))?;
    let (xmin, xmax) = interval(params.center_xy_mm[0], params.width_mm, "width_mm")?;
    let (ymin, ymax) = interval(params.center_xy_mm[1], params.depth_mm, "depth_mm")?;
    let (zmin, zmax) = z_interval(params.z_min_mm, params.height_mm)?;
    let expected_bounds = [[xmin, ymin, zmin], [xmax, ymax, zmax]];

    // This is the only intermediate polygon. It is admitted while ear-clipping
    // scratch and the final output coexist, then released after face emission.
    let mut outline = work.vec::<[f64; 2]>(n)?;
    for (i, &[u, v]) in outline_uv.iter().enumerate() {
        work.step(1)?;
        if i & 63 == 0 {
            work.check()?;
        }
        let x = if u == 0.0 {
            xmin
        } else if u == 1.0 {
            xmax
        } else {
            xmin + (xmax - xmin) * u
        };
        let y = if v == 0.0 {
            ymin
        } else if v == 1.0 {
            ymax
        } else {
            ymin + (ymax - ymin) * v
        };
        if !x.is_finite() || !y.is_finite() || x < xmin || x > xmax || y < ymin || y > ymax {
            return Err(numeric_refusal("shape.outline_uv"));
        }
        outline.push([x, y]);
    }
    for i in 0..n {
        work.step(1)?;
        if i & 63 == 0 {
            work.check()?;
        }
        let j = (i + 1) % n;
        let du = outline_uv[j][0] - outline_uv[i][0];
        let dv = outline_uv[j][1] - outline_uv[i][1];
        let dx = outline[j][0] - outline[i][0];
        let dy = outline[j][1] - outline[i][1];
        if (du == 0.0 && dv == 0.0) || (dx == 0.0 && dy == 0.0) {
            return Err(refuse(
                "shape.outline_uv",
                format!("Outline edge {i} collapses"),
            ));
        }
        if !represented_edge(du, params.width_mm, dx) || !represented_edge(dv, params.depth_mm, dy)
        {
            return Err(numeric_refusal("shape.outline_uv"));
        }
    }
    // Anchoring avoids cancellation from a large world translation. Reversing
    // only the tail retains the caller's first vertex as a stable start.
    let origin = outline[0];
    let mut twice_area = 0.0_f64;
    for i in 1..n - 1 {
        work.step(1)?;
        let a = [outline[i][0] - origin[0], outline[i][1] - origin[1]];
        let b = [outline[i + 1][0] - origin[0], outline[i + 1][1] - origin[1]];
        twice_area += a[0] * b[1] - a[1] * b[0];
    }
    if !twice_area.is_finite() || twice_area == 0.0 {
        return Err(refuse(
            "shape.outline_uv",
            "Outline has zero or unrepresentable signed area",
        ));
    }
    if twice_area < 0.0 {
        outline[1..].reverse();
        twice_area = -twice_area;
    }
    // The shared checker skips adjacent edges because their common endpoint
    // is intentional. An immediate collinear backtrack is still a touch.
    for i in 0..n {
        work.step(1)?;
        let a = outline[(i + n - 1) % n];
        let b = outline[i];
        let c = outline[(i + 1) % n];
        if orient2d(
            Coord { x: a[0], y: a[1] },
            Coord { x: b[0], y: b[1] },
            Coord { x: c[0], y: c[1] },
        ) == 0.0
            && (((a[0] < b[0] && c[0] < b[0]) || (a[0] > b[0] && c[0] > b[0]))
                || ((a[1] < b[1] && c[1] < b[1]) || (a[1] > b[1] && c[1] > b[1])))
        {
            return Err(refuse(
                "shape.outline_uv",
                format!("Outline backtracks at vertex {i}"),
            ));
        }
    }
    cut::check_loops(std::slice::from_ref(&outline), work).map_err(|e| {
        if e.code == "edit_cut_refused" {
            refuse("shape.outline_uv", e.message)
        } else {
            e
        }
    })?;
    if !holes.is_empty() {
        let loops =
            construct_holes::validate(&outline, holes, min_wall_mm, (zmin, zmax), work)?;
        let result = construct_holes::build(
            params,
            &outline,
            twice_area,
            &loops,
            (zmin, zmax),
            face_count,
            work,
        )?;
        let scratch: usize = loops.iter().map(|l| l.vertex_count()).sum::<usize>()
            * size_of::<[f64; 2]>()
            + n * size_of::<[f64; 2]>();
        work.release(scratch as u64);
        if result.bounds_mm != expected_bounds {
            return Err(numeric_refusal("bounds_mm"));
        }
        return Ok(result);
    }
    let mut ear_bytes = 0;
    let cap = cut::triangulate(&outline, work, &mut ear_bytes).map_err(|e| {
        if e.code == "edit_cut_refused" {
            refuse("shape.outline_uv", e.message)
        } else {
            e
        }
    })?;
    if cap.len() != n - 2 {
        return Err(refuse(
            "shape.outline_uv",
            "Cap triangulation did not cover the outline",
        ));
    }
    let cap_bytes = cap
        .capacity()
        .checked_mul(size_of::<[usize; 3]>())
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or_else(|| numeric_refusal("shape.outline_uv"))?;
    let dead_ear_bytes = ear_bytes
        .checked_sub(cap_bytes)
        .ok_or_else(|| numeric_refusal("shape.outline_uv"))?;
    work.release(dead_ear_bytes);
    let volume = (twice_area * 0.5) * (zmax - zmin);
    if !volume.is_finite() || volume <= 0.0 {
        return Err(numeric_refusal("volume"));
    }
    let mut positions = work.vec::<[f64; 3]>(vertex_count)?;
    for &[x, y] in &outline {
        work.step(1)?;
        positions.push([x, y, zmin]);
    }
    for &[x, y] in &outline {
        work.step(1)?;
        positions.push([x, y, zmax]);
    }
    let mut triangles = work.vec::<[u32; 3]>(face_count)?;
    let mut face_roles = work.vec::<PrimitiveFaceRole>(face_count)?;
    let mut face_materials = work.vec::<Option<u32>>(face_count)?;
    for (i, &[a, b, c]) in cap.iter().enumerate() {
        work.step(2)?;
        if i & 63 == 0 {
            work.check()?;
        }
        let segment = i as u16; // deterministic cap-triangle ordinal
        for (row, role) in [
            (
                [c as u32, b as u32, a as u32],
                PrimitiveFaceRole::Bottom { segment },
            ),
            (
                [(n + a) as u32, (n + b) as u32, (n + c) as u32],
                PrimitiveFaceRole::Top { segment },
            ),
        ] {
            triangles.push(row);
            face_roles.push(role);
            face_materials.push(params.material);
        }
    }
    for i in 0..n {
        work.step(2)?;
        if i & 63 == 0 {
            work.check()?;
        }
        let j = (i + 1) % n;
        let segment = i as u16;
        for row in [
            [i as u32, j as u32, (n + j) as u32],
            [i as u32, (n + j) as u32, (n + i) as u32],
        ] {
            triangles.push(row);
            face_roles.push(PrimitiveFaceRole::Side { segment });
            face_materials.push(params.material);
        }
    }
    work.release(cap_bytes);
    drop(cap);
    work.release((n * size_of::<[f64; 2]>()) as u64);
    drop(outline);
    let mut observed = [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]];
    for p in &positions {
        work.step(1)?;
        for axis in 0..3 {
            observed[0][axis] = observed[0][axis].min(p[axis]);
            observed[1][axis] = observed[1][axis].max(p[axis]);
        }
    }
    if observed != expected_bounds {
        return Err(numeric_refusal("bounds_mm"));
    }
    work.admit(params.id.len() as u64)?;
    let mut id = String::new();
    id.try_reserve_exact(params.id.len())
        .map_err(|_| numeric_refusal("id"))?;
    id.push_str(&params.id);
    work.check()?;
    Ok(PrimitiveResult {
        mesh: Mesh {
            id,
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials,
        },
        face_roles,
        bounds_mm: observed,
        polygon_volume_mm3: volume,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::operations::EditLimits;
    use std::collections::BTreeMap;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn work() -> Work {
        Work::new(&EditLimits::default()).unwrap()
    }

    fn params(shape: PrimitiveShape) -> PrimitiveParams {
        PrimitiveParams {
            id: "base-01".into(),
            shape,
            center_xy_mm: [3.0, -2.0],
            z_min_mm: -1.0,
            width_mm: 4.0,
            depth_mm: 6.0,
            height_mm: 2.0,
            material: Some(0),
        }
    }

    fn profile(rings: &[(f64, f64)]) -> PrimitiveShape {
        PrimitiveShape::EllipticProfile {
            segments: 16,
            rings: rings
                .iter()
                .map(|&(height_fraction, radial_scale)| ProfileRing {
                    height_fraction,
                    radial_scale,
                })
                .collect(),
        }
    }

    fn l_outline() -> Vec<[f64; 2]> {
        let third = 1.0 / 3.0;
        vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, third],
            [third, third],
            [third, 1.0],
            [0.0, 1.0],
        ]
    }

    fn l_prism(outline_uv: Vec<[f64; 2]>) -> PrimitiveParams {
        let mut p = params(PrimitiveShape::PolygonPrism { outline_uv, holes: vec![], min_wall_mm: None });
        p.center_xy_mm = [1.5, 1.5];
        p.width_mm = 3.0;
        p.depth_mm = 3.0;
        p.z_min_mm = 0.0;
        p.height_mm = 2.0;
        p
    }

    fn assert_closed_directed_prism(result: &PrimitiveResult) {
        let mut uses: BTreeMap<([u64; 3], [u64; 3]), Vec<i8>> = BTreeMap::new();
        for (face, row) in result.mesh.triangles.iter().enumerate() {
            let p = row.map(|i| result.mesh.positions[i as usize]);
            let normal = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            match result.face_roles[face] {
                PrimitiveFaceRole::HoleWall { .. } | PrimitiveFaceRole::HoleCeiling { .. } => {
                    panic!("this fixture declares no holes")
                }
                PrimitiveFaceRole::Top { .. } => assert!(normal[2] > 0.0),
                PrimitiveFaceRole::Bottom { .. } => assert!(normal[2] < 0.0),
                PrimitiveFaceRole::Side { .. } => {
                    assert_eq!(normal[2], 0.0);
                    let edge = sub(p[1], p[0]);
                    assert!(normal[0] * edge[1] - normal[1] * edge[0] > 0.0);
                }
            }
            for e in 0..3 {
                let a = key(p[e]);
                let b = key(p[(e + 1) % 3]);
                assert_ne!(a, b);
                let (edge, dir) = if a < b { ((a, b), 1) } else { ((b, a), -1) };
                uses.entry(edge).or_default().push(dir);
            }
        }
        assert!(!uses.is_empty());
        for directions in uses.values() {
            assert_eq!(directions.len(), 2);
            assert_eq!(directions[0], -directions[1]);
        }
    }

    fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }
    fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }
    fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }
    fn signed_volume(mesh: &Mesh) -> f64 {
        mesh.triangles
            .iter()
            .map(|row| {
                let [a, b, c] = row.map(|i| mesh.positions[i as usize]);
                dot(a, cross(b, c)) / 6.0
            })
            .sum()
    }
    fn key(p: [f64; 3]) -> [u64; 3] {
        p.map(|x| (x + 0.0).to_bits())
    }

    /// Independent closed oriented edge and face-normal oracle, based only on
    /// returned coordinates/triangles and role tags, not construction indices.
    fn assert_closed_outward(result: &PrimitiveResult, center: [f64; 2]) {
        let mut uses: BTreeMap<([u64; 3], [u64; 3]), Vec<i8>> = BTreeMap::new();
        for (face, row) in result.mesh.triangles.iter().enumerate() {
            let p = row.map(|i| result.mesh.positions[i as usize]);
            let normal = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            match result.face_roles[face] {
                PrimitiveFaceRole::HoleWall { .. } | PrimitiveFaceRole::HoleCeiling { .. } => {
                    panic!("this fixture declares no holes")
                }
                PrimitiveFaceRole::Top { .. } => assert!(normal[2] > 0.0),
                PrimitiveFaceRole::Bottom { .. } => assert!(normal[2] < 0.0),
                PrimitiveFaceRole::Side { .. } => {
                    let centroid = [
                        (p[0][0] + p[1][0] + p[2][0]) / 3.0,
                        (p[0][1] + p[1][1] + p[2][1]) / 3.0,
                    ];
                    assert!(
                        normal[0] * (centroid[0] - center[0])
                            + normal[1] * (centroid[1] - center[1])
                            > 0.0
                    );
                }
            }
            for e in 0..3 {
                let a = key(p[e]);
                let b = key(p[(e + 1) % 3]);
                assert_ne!(a, b);
                let (edge, dir) = if a < b { ((a, b), 1) } else { ((b, a), -1) };
                uses.entry(edge).or_default().push(dir);
            }
        }
        assert!(!uses.is_empty());
        for directions in uses.values() {
            assert_eq!(directions.len(), 2);
            assert_eq!(directions[0], -directions[1]);
        }
    }

    fn revolve(points: &[[f64; 2]]) -> PrimitiveShape {
        PrimitiveShape::EllipticRevolve {
            segments: 16,
            profile_rz: points.to_vec(),
        }
    }

    /// Uses returned positions rather than constructor indices so duplicated
    /// axis vertices and unoriented seams fail alongside missing faces.
    fn assert_revolve_closed(result: &PrimitiveResult, expected_euler: isize) {
        let mut edges: BTreeMap<([u64; 3], [u64; 3]), Vec<i8>> = BTreeMap::new();
        let mut vertices = std::collections::BTreeSet::new();
        assert_eq!(result.face_roles.len(), result.mesh.triangles.len());
        assert_eq!(
            result.mesh.face_materials.len(),
            result.mesh.triangles.len()
        );
        for row in &result.mesh.triangles {
            let p = row.map(|i| result.mesh.positions[i as usize]);
            let normal = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            assert!(normal.iter().all(|x| x.is_finite()));
            assert!(
                normal.iter().any(|x| *x != 0.0),
                "zero-area triangle: {row:?}"
            );
            for side in 0..3 {
                let a = key(p[side]);
                let b = key(p[(side + 1) % 3]);
                assert_ne!(a, b);
                vertices.insert(a);
                let (edge, sign) = if a < b { ((a, b), 1) } else { ((b, a), -1) };
                edges.entry(edge).or_default().push(sign);
            }
        }
        for directions in edges.values() {
            assert_eq!(directions.len(), 2);
            assert_eq!(directions[0], -directions[1]);
        }
        assert_eq!(vertices.len(), result.mesh.positions.len());
        assert_eq!(
            vertices.len() as isize - edges.len() as isize + result.mesh.triangles.len() as isize,
            expected_euler
        );
    }

    #[test]
    fn revolve_annulus_has_actual_polygon_volume_and_torus_topology() {
        let p = params(revolve(&[[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]]));
        assert_eq!(primitive_face_count(&p).unwrap(), 128);
        let mut w = work();
        let out = construct_primitive(&p, 1, &mut w).unwrap();
        assert_eq!(out.bounds_mm, [[1.0, -5.0, -1.0], [5.0, 1.0, 1.0]]);
        assert_eq!(out.mesh.positions.len(), 64);
        let expected = 16.0
            * (std::f64::consts::TAU / 16.0).sin()
            * 0.5
            * (2.0 * 3.0)
            * (1.0 - 0.5_f64.powi(2))
            * 2.0;
        assert!((out.polygon_volume_mm3 - expected).abs() < 1.0e-10);
        assert!((signed_volume(&out.mesh) - expected).abs() < 1.0e-10);
        assert_revolve_closed(&out, 0);
        let retained = (out.mesh.positions.len() * size_of::<[f64; 3]>()
            + out.mesh.triangles.len()
                * (size_of::<[u32; 3]>()
                    + size_of::<PrimitiveFaceRole>()
                    + size_of::<Option<u32>>())
            + p.id.len()) as u64;
        assert_eq!(w.resident_bytes(), retained);
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Bottom { .. }))
                .count(),
            32
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Top { .. }))
                .count(),
            32
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Side { .. }))
                .count(),
            64
        );
    }

    #[test]
    fn revolve_ledge_retains_undercut_and_clockwise_equivalence() {
        let ccw = vec![
            [0.25, 0.0],
            [1.0, 0.0],
            [1.0, 0.4],
            [0.65, 0.4],
            [0.65, 0.65],
            [0.9, 0.65],
            [0.9, 1.0],
            [0.25, 1.0],
        ];
        let mut cw = ccw.clone();
        cw[1..].reverse();
        let a = construct_primitive(&params(revolve(&ccw)), 1, &mut work()).unwrap();
        let b = construct_primitive(&params(revolve(&cw)), 1, &mut work()).unwrap();
        assert_eq!(a, b);
        assert_revolve_closed(&a, 0);
        assert!(a.polygon_volume_mm3 > 0.0);
        let z_ledge_low = -1.0 + 2.0 * 0.4;
        let z_ledge_high = -1.0 + 2.0 * 0.65;
        assert!(
            a.mesh
                .positions
                .iter()
                .any(|p| p[0] == 3.0 + 2.0 * 0.65 && p[2] == z_ledge_low)
        );
        assert!(
            a.mesh
                .positions
                .iter()
                .any(|p| p[0] == 3.0 + 2.0 * 0.65 && p[2] == z_ledge_high)
        );
        // Both exposed horizontal ledges survive as distinct face rows.
        assert!(
            a.mesh
                .triangles
                .iter()
                .zip(&a.face_roles)
                .any(|(row, role)| {
                    matches!(role, PrimitiveFaceRole::Top { .. })
                        && row
                            .iter()
                            .all(|&i| a.mesh.positions[i as usize][2] == z_ledge_low)
                })
        );
        assert!(
            a.mesh
                .triangles
                .iter()
                .zip(&a.face_roles)
                .any(|(row, role)| {
                    matches!(role, PrimitiveFaceRole::Bottom { .. })
                        && row
                            .iter()
                            .all(|&i| a.mesh.positions[i as usize][2] == z_ledge_high)
                })
        );
    }

    #[test]
    fn revolve_cone_welds_axis_edge_and_has_sphere_topology() {
        let p = params(revolve(&[[0.0, 0.0], [1.0, 1.0], [0.0, 1.0]]));
        assert_eq!(primitive_face_count(&p).unwrap(), 32);
        let out = construct_primitive(&p, 1, &mut work()).unwrap();
        assert_eq!(out.mesh.positions.len(), 18);
        let expected = 16.0 * (std::f64::consts::TAU / 16.0).sin() * 0.5 * 2.0 * 3.0 * 2.0 / 3.0;
        assert!((out.polygon_volume_mm3 - expected).abs() < 1.0e-10);
        assert!((signed_volume(&out.mesh) - expected).abs() < 1.0e-10);
        assert_revolve_closed(&out, 2);
        assert_eq!(
            out.mesh
                .positions
                .iter()
                .filter(|p| p[0] == 3.0 && p[1] == -2.0)
                .count(),
            2
        );
    }

    #[test]
    fn revolve_accepts_nonwrapping_adjacent_axis_cylinder() {
        let p = params(revolve(&[[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]]));
        let out = construct_primitive(&p, 1, &mut work()).unwrap();
        assert_eq!(out.mesh.positions.len(), 34);
        assert_eq!(out.mesh.triangles.len(), 64);
        let expected = 16.0 * (std::f64::consts::TAU / 16.0).sin() * 0.5 * 2.0 * 3.0 * 2.0;
        assert!((out.polygon_volume_mm3 - expected).abs() < 1.0e-10);
        assert_revolve_closed(&out, 2);
    }

    #[test]
    fn revolve_checks_world_meridian_contacts_without_rejecting_nearby_gap() {
        let spike = |tip_r| {
            params(revolve(&[
                [0.5, 0.0],
                [1.0, 0.0],
                [1.0, 1.0],
                [0.5, 1.0],
                [0.5, 0.6],
                [tip_r, 0.6],
                [tip_r, 0.4],
                [0.5, 0.4],
            ]))
        };
        let mut touching = spike(1.0 - 1.0e-13);
        touching.center_xy_mm = [1.0e6, 1.0e6];
        let mut w = work();
        let error = construct_primitive(&touching, 1, &mut w).unwrap_err();
        assert_eq!(error.code, "edit_primitive_unrepresentable");
        assert_eq!(error.field.as_deref(), Some("shape.profile_rz"));
        assert_eq!(w.resident_bytes(), 0);

        let mut separated = spike(1.0 - 1.0e-6);
        separated.center_xy_mm = touching.center_xy_mm;
        let out = construct_primitive(&separated, 1, &mut work()).unwrap();
        assert_revolve_closed(&out, 0);
        assert!(out.polygon_volume_mm3 > 0.0);
    }

    #[test]
    fn revolve_refuses_collinear_meridian_backtrack() {
        let p = params(revolve(&[
            [0.5, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.5, 1.0],
            [0.5, 0.6],
            [0.75, 0.6],
            [0.65, 0.6],
            [0.65, 0.4],
            [0.5, 0.4],
        ]));
        let error = construct_primitive(&p, 1, &mut work()).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("shape.profile_rz"));
        assert!(error.message.contains("backtracks"));
    }

    #[test]
    fn revolve_refuses_pinch_crossing_collapsed_translation_budget_and_cancel() {
        for bad in [
            vec![[0.0, 0.0], [1.0, 1.0], [0.5, 1.0]], // one axis point pinches
            vec![[0.0, 0.0], [1.0, 0.0], [0.0, 0.5], [1.0, 1.0], [0.0, 1.0]],
            vec![[0.25, 0.0], [1.0, 1.0], [1.0, 0.0], [0.25, 1.0]],
            vec![[0.2, 0.0], [1.0, 0.0], [0.2, 1.0], [1.0, 1.0], [0.7, 0.5]],
            vec![[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0], [0.5, 0.0]],
        ] {
            let mut w = work();
            let e = construct_primitive(&params(revolve(&bad)), 1, &mut w).unwrap_err();
            assert_eq!(e.code, "edit_primitive_invalid");
            assert_eq!(e.field.as_deref(), Some("shape.profile_rz"));
            assert_eq!(w.resident_bytes(), 0);
        }
        let mut p = params(revolve(&[
            [0.3, 0.0],
            [1.0, 0.0],
            [1.0, 0.5],
            [0.9, 0.5],
            [0.9, 0.5000000000000001],
            [1.0, 0.5000000000000001],
            [1.0, 1.0],
            [0.3, 1.0],
        ]));
        p.z_min_mm = 1.0e12;
        p.height_mm = 1.0;
        let mut w = work();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_primitive_unrepresentable"
        );
        assert_eq!(w.resident_bytes(), 0);
        let p = params(revolve(&[[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]]));
        let mut limits = EditLimits::default();
        limits.max_bytes = 100;
        let mut w = Work::new(&limits).unwrap();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_budget_exceeded"
        );
        assert_eq!(w.resident_bytes(), 0);
        let mut limits = EditLimits::default();
        limits.max_work_steps = 5;
        let mut w = Work::new(&limits).unwrap();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_budget_exceeded"
        );
        assert_eq!(w.resident_bytes(), 0);
        let token = Arc::new(AtomicBool::new(false));
        let mut limits = EditLimits::default();
        limits.cancellation = Some(token.clone());
        let mut w = Work::new(&limits).unwrap();
        token.store(true, Ordering::Relaxed);
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().exit_code,
            130
        );
        assert_eq!(w.resident_bytes(), 0);
    }

    #[test]
    fn revolve_contract_refuses_bad_normalization_and_segments() {
        for bad in [
            vec![[0.5, 0.0], [0.9, 0.0], [0.9, 1.0], [0.5, 1.0]],
            vec![[0.5, 0.0], [1.0, 0.0], [1.0, 1.1], [0.5, 1.0]],
            vec![[0.5, 0.0], [1.0, f64::NAN], [1.0, 1.0], [0.5, 1.0]],
            vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
        ] {
            assert_eq!(
                primitive_face_count(&params(revolve(&bad)))
                    .unwrap_err()
                    .field
                    .as_deref(),
                Some("shape.profile_rz")
            );
        }
        for n in [3, 6, 4097] {
            let p = params(PrimitiveShape::EllipticRevolve {
                segments: n,
                profile_rz: vec![[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]],
            });
            assert_eq!(
                primitive_face_count(&p).unwrap_err().field.as_deref(),
                Some("shape.segments")
            );
        }
        assert!(
            serde_json::from_value::<PrimitiveShape>(serde_json::json!({
                "kind":"elliptic_revolve", "segments":16,
                "profile_rz":[[0.5,0],[1,0],[1,1],[0.5,1]], "extra":true
            }))
            .is_err()
        );
        let shape = revolve(&[[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]]);
        assert_eq!(
            serde_json::from_value::<PrimitiveShape>(serde_json::to_value(&shape).unwrap())
                .unwrap(),
            shape
        );
    }

    #[test]
    fn box_is_closed_outward_exact_bbox_with_analytic_volume_and_roles() {
        let p = params(PrimitiveShape::Box);
        let out = construct_primitive(&p, 1, &mut work()).unwrap();
        assert_eq!(out.bounds_mm, [[1.0, -5.0, -1.0], [5.0, 1.0, 1.0]]);
        assert_eq!(out.mesh.positions.len(), 10);
        assert_eq!(out.mesh.triangles.len(), 16);
        assert_eq!(
            &out.mesh.triangles[..4],
            &[[8, 1, 0], [9, 4, 5], [0, 1, 5], [0, 5, 4]]
        );
        assert_eq!(out.face_roles.len(), 16);
        assert!(out.mesh.face_materials.iter().all(|m| *m == Some(0)));
        assert_eq!(out.polygon_volume_mm3, 48.0);
        assert!((signed_volume(&out.mesh) - 48.0).abs() < 1.0e-12);
        assert_closed_outward(&out, p.center_xy_mm);
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Side { .. }))
                .count(),
            8
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Top { .. }))
                .count(),
            4
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Bottom { .. }))
                .count(),
            4
        );
    }

    #[test]
    fn elliptic_polygon_hits_cardinal_extents_and_independent_volume() {
        let mut p = params(PrimitiveShape::EllipticCylinder { segments: 16 });
        p.center_xy_mm = [1.0, -2.0];
        p.width_mm = 6.0;
        p.depth_mm = 4.0;
        p.z_min_mm = -1.0;
        p.height_mm = 3.0;
        p.material = None;
        let out = construct_primitive(&p, 0, &mut work()).unwrap();
        assert_eq!(out.bounds_mm, [[-2.0, -4.0, -1.0], [4.0, 0.0, 2.0]]);
        assert_eq!(out.mesh.positions.len(), 34);
        assert_eq!(out.mesh.triangles.len(), 64);
        assert_eq!(
            &out.mesh.triangles[..4],
            &[[32, 1, 0], [33, 16, 17], [0, 1, 17], [0, 17, 16]]
        );
        let expected = 0.5 * 16.0 * 3.0 * 2.0 * (std::f64::consts::TAU / 16.0).sin() * 3.0;
        assert!((signed_volume(&out.mesh) - expected).abs() < 1.0e-12);
        assert!((out.polygon_volume_mm3 - expected).abs() < 1.0e-12);
        assert_closed_outward(&out, p.center_xy_mm);
    }

    #[test]
    fn elliptic_profile_has_closed_directed_edges_cardinals_and_frustum_volume() {
        let mut p = params(profile(&[
            (0.0, 0.5),
            (0.25, 1.0),
            (0.75, 0.75),
            (1.0, 0.5),
        ]));
        p.center_xy_mm = [1.0, -2.0];
        p.width_mm = 6.0;
        p.depth_mm = 4.0;
        p.z_min_mm = -1.0;
        p.height_mm = 8.0;
        p.material = None;
        assert_eq!(primitive_face_count(&p).unwrap(), 128);
        let out = construct_primitive(&p, 0, &mut work()).unwrap();
        assert_eq!(out.bounds_mm, [[-2.0, -4.0, -1.0], [4.0, 0.0, 7.0]]);
        assert_eq!(out.mesh.positions.len(), 16 * 4 + 2);
        assert_eq!(out.mesh.triangles.len(), 128);
        assert_eq!(out.face_roles.len(), 128);
        // The sole maximum ring has exact extrema, including both cardinals.
        assert_eq!(out.mesh.positions[16], [4.0, -2.0, 1.0]);
        assert_eq!(out.mesh.positions[16 + 4], [1.0, 0.0, 1.0]);
        assert_eq!(out.mesh.positions[16 + 8], [-2.0, -2.0, 1.0]);
        assert_eq!(out.mesh.positions[16 + 12], [1.0, -4.0, 1.0]);
        // The area is the inscribed 16-gon, not the continuous ellipse.
        let polygon_area = 16.0 * 3.0 * 2.0 * (std::f64::consts::TAU / 16.0).sin() * 0.5;
        let bands = [(2.0, 0.5, 1.0), (4.0, 1.0, 0.75), (2.0, 0.75, 0.5)];
        let expected: f64 = bands
            .iter()
            .map(|&(dz, a, b)| polygon_area * dz * (a * a + a * b + b * b) / 3.0)
            .sum();
        assert!((out.polygon_volume_mm3 - expected).abs() < 1.0e-10);
        assert!((signed_volume(&out.mesh) - expected).abs() < 1.0e-10);
        assert_closed_outward(&out, p.center_xy_mm);
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Side { .. }))
                .count(),
            96
        );
    }

    #[test]
    fn concave_polygon_prism_caps_do_not_cover_notch_and_volume_is_ten() {
        let p = l_prism(l_outline());
        assert_eq!(primitive_face_count(&p).unwrap(), 20);
        let mut w = work();
        let out = construct_primitive(&p, 1, &mut w).unwrap();
        assert_eq!(out.mesh.positions.len(), 12);
        assert_eq!(out.mesh.triangles.len(), 20);
        assert_eq!(out.bounds_mm, [[0.0, 0.0, 0.0], [3.0, 3.0, 2.0]]);
        assert_eq!(out.polygon_volume_mm3, 10.0);
        assert!((signed_volume(&out.mesh) - 10.0).abs() < 1.0e-12);
        assert_closed_directed_prism(&out);
        let in_top_triangle = |row: &[u32; 3]| {
            let p = row.map(|i| out.mesh.positions[i as usize]);
            let q = [2.0, 2.0]; // inside the missing upper-right square
            (0..3).all(|i| {
                let a = p[i];
                let b = p[(i + 1) % 3];
                orient2d(
                    Coord { x: a[0], y: a[1] },
                    Coord { x: b[0], y: b[1] },
                    Coord { x: q[0], y: q[1] },
                ) >= 0.0
            })
        };
        assert!(
            out.mesh
                .triangles
                .iter()
                .zip(&out.face_roles)
                .filter(|(_, role)| matches!(role, PrimitiveFaceRole::Top { .. }))
                .all(|(row, _)| !in_top_triangle(row))
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Top { .. }))
                .count(),
            4
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Bottom { .. }))
                .count(),
            4
        );
        assert_eq!(
            out.face_roles
                .iter()
                .filter(|r| matches!(r, PrimitiveFaceRole::Side { .. }))
                .count(),
            12
        );
        // The ear-clipper's three transient vectors and cap list are no longer
        // resident in Work after construction succeeds.
        let expected = (12 * size_of::<[f64; 3]>()
            + 20 * (size_of::<[u32; 3]>()
                + size_of::<PrimitiveFaceRole>()
                + size_of::<Option<u32>>())
            + p.id.len()) as u64;
        assert_eq!(w.resident_bytes(), expected);
    }

    #[test]
    fn clockwise_outline_normalizes_to_identical_counterclockwise_mesh() {
        let ccw = l_outline();
        let mut cw = ccw.clone();
        cw[1..].reverse();
        let a = construct_primitive(&l_prism(ccw), 1, &mut work()).unwrap();
        let b = construct_primitive(&l_prism(cw), 1, &mut work()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn polygon_prism_refuses_crossings_repetition_zero_area_and_bad_bounds() {
        let crossing = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.0, 0.5]];
        let mut closed = l_outline();
        closed.push(closed[0]);
        let degenerate = vec![[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]];
        let repeated = vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.5, 0.5],
            [1.0, 0.0],
        ];
        for bad in [crossing, closed, degenerate, repeated] {
            let p = l_prism(bad);
            let mut w = work();
            let before = w.resident_bytes();
            let e = construct_primitive(&p, 1, &mut w).unwrap_err();
            assert_eq!(e.code, "edit_primitive_invalid");
            assert_eq!(e.field.as_deref(), Some("shape.outline_uv"));
            assert_eq!(w.resident_bytes(), before);
        }
        for bad in [
            vec![[0.0, 0.0], [1.0, 0.0]],
            vec![[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]],
            vec![[0.0, 0.0], [1.0, 0.0], [1.0, f64::NAN], [0.0, 1.0]],
        ] {
            let p = l_prism(bad);
            assert_eq!(
                primitive_face_count(&p).unwrap_err().field.as_deref(),
                Some("shape.outline_uv")
            );
        }
        let p = l_prism(vec![[0.0, 0.0]; 4097]);
        assert_eq!(
            primitive_face_count(&p).unwrap_err().field.as_deref(),
            Some("shape.outline_uv")
        );
        assert!(
            serde_json::from_value::<PrimitiveShape>(serde_json::json!({
                "kind":"polygon_prism","outline_uv":[[0,0],[1,0],[0,1]],"extra":true
            }))
            .is_err()
        );
    }

    #[test]
    fn polygon_prism_refuses_translated_notch_distortion_budget_and_cancel() {
        let mut p = l_prism(vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.5001, 1.0],
            [0.5001, 0.5],
            [0.5, 0.5],
            [0.5, 1.0],
            [0.0, 1.0],
        ]);
        p.center_xy_mm = [1.0e12, 1.0e12];
        p.width_mm = 4.0;
        p.depth_mm = 4.0;
        let mut w = work();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_primitive_unrepresentable"
        );
        assert_eq!(w.resident_bytes(), 0);
        let p = l_prism(l_outline());
        let mut limits = EditLimits::default();
        limits.max_bytes = 100;
        let mut w = Work::new(&limits).unwrap();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_budget_exceeded"
        );
        assert_eq!(w.resident_bytes(), 0);
        let token = Arc::new(AtomicBool::new(false));
        let mut limits = EditLimits::default();
        limits.cancellation = Some(token.clone());
        let mut w = Work::new(&limits).unwrap();
        token.store(true, Ordering::Relaxed);
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().exit_code,
            130
        );
        assert_eq!(w.resident_bytes(), 0);
    }

    #[test]
    fn profile_shape_and_strict_json_contract_refuse_bad_declarations() {
        let valid = params(profile(&[(0.0, 0.5), (1.0, 1.0)]));
        assert_eq!(primitive_face_count(&valid).unwrap(), 64);
        assert_eq!(
            primitive_face_count(&params(PrimitiveShape::Box)).unwrap(),
            16
        );
        assert_eq!(
            primitive_face_count(&params(PrimitiveShape::EllipticCylinder { segments: 16 }))
                .unwrap(),
            64
        );
        for rings in [
            vec![(0.0, 1.0)],
            vec![(0.1, 1.0), (1.0, 0.5)],
            vec![(0.0, 1.0), (0.75, 0.5)],
            vec![(0.0, 1.0), (0.5, 0.8), (0.5, 0.6), (1.0, 0.5)],
            vec![(0.0, 1.0), (f64::NAN, 0.5), (1.0, 0.5)],
            vec![(0.0, 1.0), (1.0, 0.0)],
            vec![(0.0, 1.0), (1.0, 1.1)],
            vec![(0.0, 0.5), (1.0, 0.75)],
        ] {
            let p = params(profile(&rings));
            assert_eq!(
                primitive_face_count(&p).unwrap_err().code,
                "edit_primitive_invalid"
            );
            assert_eq!(
                construct_primitive(&p, 1, &mut work()).unwrap_err().code,
                "edit_primitive_invalid"
            );
        }
        let p = params(PrimitiveShape::EllipticProfile {
            segments: 6,
            rings: vec![
                ProfileRing {
                    height_fraction: 0.0,
                    radial_scale: 1.0,
                },
                ProfileRing {
                    height_fraction: 1.0,
                    radial_scale: 1.0,
                },
            ],
        });
        assert_eq!(
            primitive_face_count(&p).unwrap_err().field.as_deref(),
            Some("shape.segments")
        );
        assert!(
            serde_json::from_value::<PrimitiveShape>(serde_json::json!({
                "kind":"elliptic_profile","segments":16,"rings":[
                    {"height_fraction":0.0,"radial_scale":1.0,"extra":0},
                    {"height_fraction":1.0,"radial_scale":1.0}]
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<PrimitiveShape>(serde_json::json!({
                "kind":"elliptic_profile","segments":16,"rings":[
                    {"height_fraction":0.0,"radial_scale":1.0},
                    {"height_fraction":1.0,"radial_scale":1.0}],"extra":0
            }))
            .is_err()
        );
        assert_eq!(
            serde_json::from_value::<PrimitiveShape>(serde_json::to_value(&valid.shape).unwrap())
                .unwrap(),
            valid.shape
        );
    }

    #[test]
    fn profile_collapse_budget_and_cancellation_leave_no_admitted_output() {
        let mut p = params(profile(&[(0.0, 1.0), (0.5, f64::MIN_POSITIVE), (1.0, 1.0)]));
        assert_eq!(
            construct_primitive(&p, 1, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("shape.rings.radial_scale")
        );
        // At 1e12 mm, a 4 mm footprint scaled by 1e-4 remains positive after
        // rounding, but 0.0004 mm becomes about 0.000488 mm. Refuse it before
        // returning an ideal-frustum volume for that distorted real contour.
        p.shape = profile(&[(0.0, 1.0), (0.5, 1.0e-4), (1.0, 1.0)]);
        p.center_xy_mm = [1.0e12, 1.0e12];
        assert_eq!(
            construct_primitive(&p, 1, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("shape.rings.radial_scale")
        );
        p.shape = profile(&[(0.0, 1.0), (1.0e-16, 1.0), (1.0, 1.0)]);
        p.center_xy_mm = [3.0, -2.0];
        p.z_min_mm = 1.0e6;
        p.height_mm = 1.0;
        assert_eq!(
            construct_primitive(&p, 1, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("shape.rings.height_fraction")
        );
        let p = params(profile(&[(0.0, 1.0), (0.5, 0.75), (1.0, 1.0)]));
        let mut limits = EditLimits::default();
        limits.max_bytes = 100;
        let mut w = Work::new(&limits).unwrap();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_budget_exceeded"
        );
        assert_eq!(w.resident_bytes(), 0);
        let token = Arc::new(AtomicBool::new(false));
        let mut limits = EditLimits::default();
        limits.cancellation = Some(token.clone());
        let mut w = Work::new(&limits).unwrap();
        token.store(true, Ordering::Relaxed);
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().exit_code,
            130
        );
        assert_eq!(w.resident_bytes(), 0);
    }

    #[test]
    fn invalid_size_segments_material_and_huge_offset_refuse_without_output() {
        let mut p = params(PrimitiveShape::Box);
        p.width_mm = 0.0;
        assert_eq!(
            construct_primitive(&p, 1, &mut work()).unwrap_err().code,
            "edit_primitive_invalid"
        );
        p.width_mm = 4.0;
        p.center_xy_mm[0] = f64::NAN;
        assert_eq!(
            construct_primitive(&p, 1, &mut work()).unwrap_err().code,
            "edit_primitive_invalid"
        );
        p.center_xy_mm[0] = 1.0e20;
        assert_eq!(
            construct_primitive(&p, 1, &mut work()).unwrap_err().code,
            "edit_primitive_unrepresentable"
        );
        p.center_xy_mm[0] = 3.0;
        p.z_min_mm = 1.0e20;
        assert_eq!(
            construct_primitive(&p, 1, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("height_mm")
        );
        let p = params(PrimitiveShape::EllipticCylinder { segments: 6 });
        assert_eq!(
            construct_primitive(&p, 1, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("shape.segments")
        );
        let p = params(PrimitiveShape::EllipticCylinder { segments: 4100 });
        assert_eq!(
            construct_primitive(&p, 1, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("shape.segments")
        );
        let p = params(PrimitiveShape::Box);
        assert_eq!(
            construct_primitive(&p, 0, &mut work())
                .unwrap_err()
                .field
                .as_deref(),
            Some("material")
        );
    }

    #[test]
    fn underflowed_polygon_area_cancel_and_tight_budget_refuse() {
        let mut p = params(PrimitiveShape::EllipticCylinder { segments: 32 });
        p.center_xy_mm = [0.0, 0.0];
        p.width_mm = 1.0e-300;
        p.depth_mm = 1.0e-300;
        assert_eq!(
            construct_primitive(&p, 1, &mut work()).unwrap_err().code,
            "edit_primitive_unrepresentable"
        );
        let p = params(PrimitiveShape::Box);
        let mut limits = EditLimits::default();
        limits.max_work_steps = 5;
        let mut w = Work::new(&limits).unwrap();
        let before = w.resident_bytes();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_budget_exceeded"
        );
        assert_eq!(w.resident_bytes(), before);
        let mut limits = EditLimits::default();
        limits.max_bytes = 100;
        let mut w = Work::new(&limits).unwrap();
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().code,
            "edit_budget_exceeded"
        );
        assert_eq!(w.resident_bytes(), 0);
        let token = Arc::new(AtomicBool::new(false));
        let mut limits = EditLimits::default();
        limits.cancellation = Some(token.clone());
        let mut w = Work::new(&limits).unwrap();
        token.store(true, Ordering::Relaxed);
        assert_eq!(
            construct_primitive(&p, 1, &mut w).unwrap_err().exit_code,
            130
        );
    }
}
