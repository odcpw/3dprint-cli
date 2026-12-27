//! CPU line/glyph pictures of existing triangle-soup sections. No triangle renderer,
//! polygon filling, loop inference, geometry edits, publication or picking occurs here.
use super::camera::{Camera, CameraFrame, Projection, dot, normalized_plane};
use super::mesh::{ModelError, ModelResult};
use super::section::{SectionDiagnosticKind, SectionReport};
use super::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const BACKGROUND: [u8; 4] = [248, 250, 252, 255];
const SEGMENT: [u8; 4] = [32, 50, 70, 255];
const KINDS: [SectionDiagnosticKind; 6] = [
    SectionDiagnosticKind::Coplanar,
    SectionDiagnosticKind::WithinTolerance,
    SectionDiagnosticKind::EdgeOnPlane,
    SectionDiagnosticKind::TangentVertex,
    SectionDiagnosticKind::DegenerateTriangle,
    SectionDiagnosticKind::NumericalAmbiguity,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SectionViewLimits {
    pub max_pixels: u64,
    pub max_segments: usize,
    pub max_diagnostics: usize,
    pub max_clip_planes: usize,
    /// Pixel visits, including diagnostic glyphs and repeated/overlapping strokes.
    pub max_raster_steps: u64,
    /// Dense RGBA bytes plus serialized metadata bytes; source report is caller-owned.
    pub max_output_bytes: u64,
    pub max_elapsed_ms: u64,
}
impl Default for SectionViewLimits {
    fn default() -> Self {
        Self {
            max_pixels: 1_048_576,
            max_segments: 100_000,
            max_diagnostics: 10_000,
            max_clip_planes: 32,
            max_raster_steps: 20_000_000,
            max_output_bytes: 8 * 1024 * 1024,
            max_elapsed_ms: 5_000,
        }
    }
}
#[derive(Debug)]
pub struct SectionImage {
    pub width: u32,
    pub height: u32,
    /// Dense, top-left row-major sRGB RGBA8. These pixels are not face IDs.
    pub rgba: Vec<u8>,
    /// Small view/legend/count record. Exact segments/FaceRefs stay in SectionReport.
    pub metadata: Value,
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("section_view_invalid_input", message, 2);
    e.field = Some(field.into());
    e.hint="Use the unchanged SectionReport with a finite orthographic camera and explicit sufficient section-view limits.".into();
    e
}
fn budget(field: &str, actual: u64, bound: u64) -> ModelError {
    let mut e = invalid(
        field,
        format!(
            "Section picture needs {actual}; requested {field} is {bound}. No partial image is returned."
        ),
    );
    e.code = "section_view_budget_exceeded".into();
    e.hint="Repeat the section picture with a smaller resolution/scope or explicitly raise the named limit.".into();
    e
}
fn enforce(field: &str, actual: u64, bound: u64) -> ModelResult<()> {
    if actual > bound {
        Err(budget(field, actual, bound))
    } else {
        Ok(())
    }
}

struct Work<'a> {
    start: Instant,
    limits: &'a SectionViewLimits,
    steps: u64,
}
impl Work<'_> {
    fn check(&self) -> ModelResult<()> {
        if self.limits.max_elapsed_ms == 0
            || self.start.elapsed() >= Duration::from_millis(self.limits.max_elapsed_ms)
        {
            Err(budget(
                "max_elapsed_ms",
                self.start.elapsed().as_millis().min(u64::MAX as u128) as u64,
                self.limits.max_elapsed_ms,
            ))
        } else {
            Ok(())
        }
    }
    fn step(&mut self) -> ModelResult<()> {
        self.steps = self
            .steps
            .checked_add(1)
            .ok_or_else(|| budget("max_raster_steps", u64::MAX, self.limits.max_raster_steps))?;
        enforce("max_raster_steps", self.steps, self.limits.max_raster_steps)?;
        if self.steps & 1023 == 0 {
            self.check()?;
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
struct FaceStyle {
    kind: SectionDiagnosticKind,
    has_segment: bool,
    visible_segment: bool,
}
#[derive(Clone, Copy, Default)]
struct DiagnosticCount {
    total: usize,
    point_markers: usize,
    segment_locations: usize,
    unlocated: usize,
    clipped: usize,
}
fn index(kind: SectionDiagnosticKind) -> usize {
    match kind {
        SectionDiagnosticKind::Coplanar => 0,
        SectionDiagnosticKind::WithinTolerance => 1,
        SectionDiagnosticKind::EdgeOnPlane => 2,
        SectionDiagnosticKind::TangentVertex => 3,
        SectionDiagnosticKind::DegenerateTriangle => 4,
        SectionDiagnosticKind::NumericalAmbiguity => 5,
    }
}
fn colour(kind: SectionDiagnosticKind) -> [u8; 4] {
    match kind {
        SectionDiagnosticKind::Coplanar => [127, 65, 176, 255],
        SectionDiagnosticKind::WithinTolerance => [180, 120, 0, 255],
        SectionDiagnosticKind::EdgeOnPlane => [215, 88, 24, 255],
        SectionDiagnosticKind::TangentVertex => [198, 38, 124, 255],
        SectionDiagnosticKind::DegenerateTriangle => [220, 45, 45, 255],
        SectionDiagnosticKind::NumericalAmbiguity => [119, 20, 38, 255],
    }
}
fn glyph(kind: SectionDiagnosticKind) -> &'static str {
    match kind {
        SectionDiagnosticKind::Coplanar => "square",
        SectionDiagnosticKind::WithinTolerance => "diamond",
        SectionDiagnosticKind::EdgeOnPlane => "plus",
        SectionDiagnosticKind::TangentVertex => "cross",
        SectionDiagnosticKind::DegenerateTriangle => "square_cross",
        SectionDiagnosticKind::NumericalAmbiguity => "diamond_cross",
    }
}

/// Render the report's actual segments as clipped one-pixel strokes. Section
/// diagnostics with no point and no matching segment cannot be positioned: they
/// are explicitly counted as unlocated rather than drawn at invented coordinates.
pub fn render_section(
    report: &SectionReport,
    camera: &Camera,
    limits: &SectionViewLimits,
) -> ModelResult<SectionImage> {
    let mut work = Work {
        start: Instant::now(),
        limits,
        steps: 0,
    };
    work.check()?;
    if !matches!(camera.projection, Projection::Orthographic { .. }) {
        let mut e = invalid(
            "camera.projection",
            "Section pictures currently require an orthographic projection",
        );
        e.code = "section_view_unsupported_projection".into();
        e.hint="Set camera.projection to {\"kind\":\"orthographic\",\"width_mm\":<positive width>} and retain explicit eye/target/up/near/far.".into();
        return Err(e);
    }
    enforce(
        "max_segments",
        report.segments.len() as u64,
        limits.max_segments as u64,
    )?;
    enforce(
        "max_diagnostics",
        report.diagnostics.len() as u64,
        limits.max_diagnostics as u64,
    )?;
    enforce(
        "max_clip_planes",
        camera.clip_planes.len() as u64,
        limits.max_clip_planes as u64,
    )?;
    let pixels = camera.width as u64 * camera.height as u64;
    enforce("max_pixels", pixels, limits.max_pixels)?;
    let rgba_bytes = pixels
        .checked_mul(4)
        .ok_or_else(|| budget("max_output_bytes", u64::MAX, limits.max_output_bytes))?;
    enforce("max_output_bytes", rgba_bytes, limits.max_output_bytes)?;
    let frame = camera.frame()?;
    let planes: Vec<[f64; 4]> = camera
        .clip_planes
        .iter()
        .map(|&p| normalized_plane(p))
        .collect::<ModelResult<_>>()?;
    normalized_plane(report.plane).map_err(|e| invalid("report.plane", e.message))?;
    if !report.tolerance_mm.is_finite() || report.tolerance_mm < 0.0 {
        return Err(invalid(
            "report.tolerance_mm",
            "Section tolerance must be finite and nonnegative",
        ));
    }
    let mut styles: BTreeMap<FaceRef, FaceStyle> = BTreeMap::new();
    for (i, d) in report.diagnostics.iter().enumerate() {
        if i & 255 == 0 {
            work.check()?;
        }
        if d.point_mm.is_some_and(|p| p.iter().any(|x| !x.is_finite())) {
            return Err(invalid(
                &format!("diagnostics[{i}].point_mm"),
                format!("Nonfinite diagnostic point at {:?}", d.face),
            ));
        }
        let style = styles.entry(d.face).or_insert(FaceStyle {
            kind: d.kind,
            has_segment: false,
            visible_segment: false,
        });
        // Overlapping diagnostic classes stay in metadata; the most severe class
        // controls a shared face's line colour deterministically.
        if index(d.kind) > index(style.kind) {
            style.kind = d.kind;
        }
    }
    let capacity = usize::try_from(rgba_bytes)
        .map_err(|_| budget("max_output_bytes", rgba_bytes, usize::MAX as u64))?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(capacity)
        .map_err(|_| budget("max_output_bytes", rgba_bytes, limits.max_output_bytes))?;
    for i in 0..pixels {
        if i & 4095 == 0 {
            work.check()?;
        }
        rgba.extend_from_slice(&BACKGROUND);
    }
    work.check()?;
    let mut drawn = 0usize;
    let mut clipped = 0usize;
    let mut shortened = 0usize;
    let mut highlighted = 0usize;
    // Draw plain strokes first so diagnostic strokes cannot be hidden by an
    // unrelated normal segment later in report order.
    for diagnostic_pass in [false, true] {
        for (i, segment) in report.segments.iter().enumerate() {
            if i & 255 == 0 {
                work.check()?;
            }
            if styles.contains_key(&segment.face) != diagnostic_pass {
                continue;
            }
            let projection = clip_segment(&frame, &planes, segment.endpoints_mm).map_err(|e| {
                invalid(
                    &format!("segments[{i}].endpoints_mm"),
                    format!("{}; face {:?}", e.message, segment.face),
                )
            })?;
            if let Some(style) = styles.get_mut(&segment.face) {
                style.has_segment = true;
            }
            let Some((a, b, was_shortened)) = projection else {
                clipped += 1;
                continue;
            };
            let line_colour = if let Some(style) = styles.get_mut(&segment.face) {
                style.visible_segment = true;
                highlighted += 1;
                colour(style.kind)
            } else {
                SEGMENT
            };
            draw_line(
                &mut rgba,
                camera.width,
                camera.height,
                a,
                b,
                line_colour,
                &mut work,
            )?;
            drawn += 1;
            if was_shortened {
                shortened += 1;
            }
        }
    }
    let mut counts = [DiagnosticCount::default(); 6];
    for (i, d) in report.diagnostics.iter().enumerate() {
        if i & 255 == 0 {
            work.check()?;
        }
        let count = &mut counts[index(d.kind)];
        count.total += 1;
        if let Some(point) = d.point_mm {
            if let Some(p) = clip_point(&frame, &planes, point).map_err(|e| {
                invalid(
                    &format!("diagnostics[{i}].point_mm"),
                    format!("{}; face {:?}", e.message, d.face),
                )
            })? {
                draw_glyph(&mut rgba, camera.width, camera.height, p, d.kind, &mut work)?;
                count.point_markers += 1;
            } else {
                count.clipped += 1;
            }
        } else if let Some(style) = styles.get(&d.face).filter(|s| s.has_segment) {
            count.segment_locations += 1;
            if !style.visible_segment {
                count.clipped += 1;
            }
        } else {
            count.unlocated += 1;
        }
    }
    work.check()?;
    let legend:Vec<Value>=KINDS.iter().map(|&kind|{let c=counts[index(kind)];json!({"kind":kind,"rgba":colour(kind),"glyph":glyph(kind),
        "total":c.total,"point_markers":c.point_markers,"located_by_face_segment":c.segment_locations,"unlocated":c.unlocated,"clipped":c.clipped})}).collect();
    let metadata = json!({"kind":"section_visualization","backend":"cpu_section_lines","width":camera.width,"height":camera.height,
        "camera":camera,"camera_forward":frame.forward,"world_to_clip":frame.world_to_clip(),
        "section_plane":report.plane,"section_tolerance_mm":report.tolerance_mm,"triangles_checked":report.triangles_checked,
        "segments":{"input":report.segments.len(),"drawn":drawn,"fully_clipped":clipped,"shortened_by_clipping":shortened,"diagnostic_colour":highlighted},
        "diagnostics":{"input":report.diagnostics.len(),"legend":legend,"unlocated":counts.iter().map(|c|c.unlocated).sum::<usize>()},
        "pixel_origin":"top_left","pixel_centres":"x+0.5,y+0.5","colour_encoding":"srgb_rgba8",
        "background_rgba":BACKGROUND,"segment_rgba":SEGMENT,
        "clipping":"orthographic line parameter interval against near/far, viewport and every camera halfspace; no section-plane snapping",
        "rasterization":"one-pixel Bresenham strokes; projected coordinates floor to containing pixels; right/bottom boundaries clamp to the last pixel",
        "diagnostic_glyphs":"screen-space radius 3 pixels; anchors obey world clipping; glyph extents clip to the viewport",
        "diagnostic_overlap":"higher-severity face diagnostics colour matching segments; all classes remain in the legend counts",
        "source_segments":"unchanged in the separately retained SectionReport; image is not a replacement",
        "claims":{"closed_loops":false,"solid":false,"repair":false,"pick_ids":false,"hidden_surface_removal":false},
        "raster_steps":work.steps,"elapsed_ms":work.start.elapsed().as_secs_f64()*1000.0});
    let metadata_bytes = serde_json::to_vec(&metadata)
        .map_err(|e| invalid("metadata", e.to_string()))?
        .len() as u64;
    let output_bytes = rgba_bytes
        .checked_add(metadata_bytes)
        .ok_or_else(|| budget("max_output_bytes", u64::MAX, limits.max_output_bytes))?;
    enforce("max_output_bytes", output_bytes, limits.max_output_bytes)?;
    work.check()?;
    Ok(SectionImage {
        width: camera.width,
        height: camera.height,
        rgba,
        metadata,
    })
}

/// Intersect t in [0,1] with the linearly varying halfspace d(t)>=0.
fn halfspace(interval: &mut [f64; 2], a: f64, b: f64) -> ModelResult<bool> {
    if !a.is_finite() || !b.is_finite() {
        return Err(invalid("clipping", "Halfspace evaluation is nonfinite"));
    }
    if a >= 0.0 && b >= 0.0 {
        return Ok(true);
    }
    if a < 0.0 && b < 0.0 {
        return Ok(false);
    }
    // Scaling prevents a-b from overflowing for finite opposite-sign distances.
    let scale = a.abs().max(b.abs());
    let a_scaled = a / scale;
    let b_scaled = b / scale;
    let t = (a_scaled / (a_scaled - b_scaled)).clamp(0.0, 1.0);
    if a < 0.0 {
        interval[0] = interval[0].max(t);
    } else {
        interval[1] = interval[1].min(t);
    }
    Ok(interval[0] <= interval[1])
}
fn plane_distance(plane: [f64; 4], point: [f64; 3]) -> f64 {
    dot([plane[0], plane[1], plane[2]], point) + plane[3]
}
fn projection_resolution(point: [f64; 3]) -> ModelResult<()> {
    // Huge offscreen coordinates can collapse distinct entry/exit parameters to
    // the same f64, turning a viewport-spanning line into a false point. Refuse
    // when arithmetic no longer has comfortably subpixel resolution.
    if point[..2]
        .iter()
        .any(|x| x.abs() * 32.0 * f64::EPSILON > 0.0625)
    {
        let mut e = invalid(
            "projection",
            "Projected coordinates are too large for reliable subpixel line clipping; use a closer/bounded section view",
        );
        e.code = "section_view_precision".into();
        return Err(e);
    }
    Ok(())
}
fn clip_segment(
    frame: &CameraFrame,
    planes: &[[f64; 4]],
    points: [[f64; 3]; 2],
) -> ModelResult<Option<([f64; 2], [f64; 2], bool)>> {
    let a = frame.project(points[0])?;
    let b = frame.project(points[1])?;
    projection_resolution(a)?;
    projection_resolution(b)?;
    let mut t = [0.0, 1.0];
    for (da, db) in [
        (a[0], b[0]),
        (frame.width as f64 - a[0], frame.width as f64 - b[0]),
        (a[1], b[1]),
        (frame.height as f64 - a[1], frame.height as f64 - b[1]),
        (a[2] - frame.near_mm, b[2] - frame.near_mm),
        (frame.far_mm - a[2], frame.far_mm - b[2]),
    ] {
        if !halfspace(&mut t, da, db)? {
            return Ok(None);
        }
    }
    for &plane in planes {
        if !halfspace(
            &mut t,
            plane_distance(plane, points[0]),
            plane_distance(plane, points[1]),
        )? {
            return Ok(None);
        }
    }
    let at = |t: f64| [a[0] * (1.0 - t) + b[0] * t, a[1] * (1.0 - t) + b[1] * t];
    let first = at(t[0]);
    let last = at(t[1]);
    if first.iter().chain(&last).any(|x| !x.is_finite()) {
        return Err(invalid("projection", "Clipped image coordinates overflow"));
    }
    Ok(Some((first, last, t != [0.0, 1.0])))
}
fn clip_point(
    frame: &CameraFrame,
    planes: &[[f64; 4]],
    point: [f64; 3],
) -> ModelResult<Option<[f64; 2]>> {
    let p = frame.project(point)?;
    if p[0] < 0.0
        || p[0] > frame.width as f64
        || p[1] < 0.0
        || p[1] > frame.height as f64
        || p[2] < frame.near_mm
        || p[2] > frame.far_mm
    {
        return Ok(None);
    }
    for &plane in planes {
        let d = plane_distance(plane, point);
        if !d.is_finite() {
            return Err(invalid("clipping", "Diagnostic plane distance overflows"));
        }
        if d < 0.0 {
            return Ok(None);
        }
    }
    Ok(Some([p[0], p[1]]))
}
fn pixel(point: [f64; 2], width: u32, height: u32) -> [i64; 2] {
    [
        point[0].floor().clamp(0.0, (width - 1) as f64) as i64,
        point[1].floor().clamp(0.0, (height - 1) as f64) as i64,
    ]
}
fn paint(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: i64,
    y: i64,
    colour: [u8; 4],
    work: &mut Work<'_>,
) -> ModelResult<()> {
    work.step()?;
    if x >= 0 && x < width as i64 && y >= 0 && y < height as i64 {
        let i = (y as usize * width as usize + x as usize) * 4;
        rgba[i..i + 4].copy_from_slice(&colour);
    }
    Ok(())
}
fn draw_line(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    a: [f64; 2],
    b: [f64; 2],
    colour: [u8; 4],
    work: &mut Work<'_>,
) -> ModelResult<()> {
    let [mut x, mut y] = pixel(a, width, height);
    let [end_x, end_y] = pixel(b, width, height);
    let dx = (end_x - x).abs();
    let dy = -(end_y - y).abs();
    let sx = if x < end_x { 1 } else { -1 };
    let sy = if y < end_y { 1 } else { -1 };
    let mut e = dx + dy;
    loop {
        paint(rgba, width, height, x, y, colour, work)?;
        if x == end_x && y == end_y {
            break;
        }
        let twice = 2 * e;
        if twice >= dy {
            e += dy;
            x += sx;
        }
        if twice <= dx {
            e += dx;
            y += sy;
        }
    }
    Ok(())
}
fn draw_glyph(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    p: [f64; 2],
    kind: SectionDiagnosticKind,
    work: &mut Work<'_>,
) -> ModelResult<()> {
    let [x, y] = pixel(p, width, height);
    for dy in -3i64..=3 {
        for dx in -3i64..=3 {
            let on = match kind {
                SectionDiagnosticKind::Coplanar => dx.abs() == 3 || dy.abs() == 3,
                SectionDiagnosticKind::WithinTolerance => dx.abs() + dy.abs() == 3,
                SectionDiagnosticKind::EdgeOnPlane => dx == 0 || dy == 0,
                SectionDiagnosticKind::TangentVertex => dx.abs() == dy.abs(),
                SectionDiagnosticKind::DegenerateTriangle => {
                    dx.abs() == 3 || dy.abs() == 3 || dx.abs() == dy.abs()
                }
                SectionDiagnosticKind::NumericalAmbiguity => {
                    dx.abs() + dy.abs() == 3 || dx == 0 || dy == 0
                }
            };
            if on || (dx == 0 && dy == 0) {
                paint(rgba, width, height, x + dx, y + dy, colour(kind), work)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::section::{SectionDiagnostic, SectionSegment};
    fn camera() -> Camera {
        Camera {
            eye_mm: [0.0, 0.0, 10.0],
            target_mm: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            projection: Projection::Orthographic { width_mm: 10.0 },
            near_mm: 1.0,
            far_mm: 20.0,
            width: 10,
            height: 10,
            clip_planes: Vec::new(),
        }
    }
    fn face(n: usize) -> FaceRef {
        FaceRef {
            object: 0,
            mesh: 0,
            face: n,
        }
    }
    fn report() -> SectionReport {
        SectionReport {
            plane: [0.0, 0.0, 1.0, 0.0],
            tolerance_mm: 1e-7,
            triangles_checked: 1,
            segments: vec![SectionSegment {
                face: face(0),
                endpoints_mm: [[-3.5, 2.5, 0.0], [3.5, 2.5, 0.0]],
            }],
            diagnostics: Vec::new(),
        }
    }
    fn rgba(image: &SectionImage, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * image.width + x) * 4) as usize;
        image.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn limits_allow_partial_defaults_but_reject_misspelled_budget_fields() {
        let limits: SectionViewLimits = serde_json::from_value(json!({"max_pixels": 100})).unwrap();
        assert_eq!(limits.max_pixels, 100);
        assert_eq!(
            limits.max_segments,
            SectionViewLimits::default().max_segments
        );
        for value in [
            json!({"max_pixel": 100}),
            json!({"max_raster_step": 7}),
            json!({"max_output_byte": 400}),
        ] {
            let error = serde_json::from_value::<SectionViewLimits>(value).unwrap_err();
            assert!(error.to_string().contains("unknown field"));
        }
    }

    #[test]
    fn analytic_pixels_top_left_origin_rotated_camera_and_source_unchanged() {
        let report = report();
        let original = serde_json::to_vec(&report).unwrap();
        let image = render_section(&report, &camera(), &SectionViewLimits::default()).unwrap();
        for y in 0..10 {
            for x in 0..10 {
                assert_eq!(
                    rgba(&image, x, y),
                    if y == 2 && (1..=8).contains(&x) {
                        SEGMENT
                    } else {
                        BACKGROUND
                    }
                );
            }
        }
        assert_eq!(image.metadata["segments"]["drawn"], 1);
        let mut rotated = camera();
        rotated.up = [1.0, 0.0, 0.0];
        let image = render_section(&report, &rotated, &SectionViewLimits::default()).unwrap();
        for y in 0..10 {
            for x in 0..10 {
                assert_eq!(
                    rgba(&image, x, y),
                    if x == 2 && (1..=8).contains(&y) {
                        SEGMENT
                    } else {
                        BACKGROUND
                    }
                );
            }
        }
        assert_eq!(serde_json::to_vec(&report).unwrap(), original);
    }
    #[test]
    fn viewport_halfspace_and_depth_clip_crossing_segments_not_just_endpoints() {
        let mut report = report();
        report.segments[0].endpoints_mm = [[-10.0, 0.5, 0.0], [10.0, 0.5, 0.0]];
        let mut camera = camera();
        camera.clip_planes = vec![[2.0, 0.0, 0.0, 0.0]];
        let image = render_section(&report, &camera, &SectionViewLimits::default()).unwrap();
        for x in 0..10 {
            assert_eq!(
                rgba(&image, x, 4),
                if x >= 5 { SEGMENT } else { BACKGROUND }
            );
        }
        assert_eq!(image.metadata["segments"]["shortened_by_clipping"], 1);
        camera.clip_planes.clear();
        camera.near_mm = 6.0;
        camera.far_mm = 14.0;
        let (a, b, shortened) = clip_segment(
            &camera.frame().unwrap(),
            &[],
            [[-4.0, 0.0, 8.0], [4.0, 0.0, -8.0]],
        )
        .unwrap()
        .unwrap();
        assert_eq!(a, [3.0, 5.0]);
        assert_eq!(b, [7.0, 5.0]);
        assert!(shortened);
        assert!(
            clip_segment(
                &camera.frame().unwrap(),
                &[],
                [[-1.0, 0.0, 9.0], [1.0, 0.0, 9.0]]
            )
            .unwrap()
            .is_none()
        );
        let mut t = [0.0, 1.0];
        assert!(halfspace(&mut t, -1e308, 1e308).unwrap());
        assert_eq!(t, [0.5, 1.0]);
    }
    #[test]
    fn located_diagnostic_glyphs_and_face_segments_are_distinct_unlocated_not_invented() {
        for kind in KINDS {
            let mut report = report();
            report.segments.clear();
            report.diagnostics = vec![SectionDiagnostic {
                face: face(0),
                kind,
                point_mm: Some([0.0; 3]),
            }];
            let image = render_section(&report, &camera(), &SectionViewLimits::default()).unwrap();
            assert_eq!(rgba(&image, 5, 5), colour(kind));
            assert_ne!(colour(kind), SEGMENT);
            assert_eq!(
                image.metadata["diagnostics"]["legend"][index(kind)]["point_markers"],
                1
            );
        }
        let mut report = report();
        report.diagnostics = vec![
            SectionDiagnostic {
                face: face(0),
                kind: SectionDiagnosticKind::EdgeOnPlane,
                point_mm: None,
            },
            SectionDiagnostic {
                face: face(99),
                kind: SectionDiagnosticKind::Coplanar,
                point_mm: None,
            },
        ];
        let image = render_section(&report, &camera(), &SectionViewLimits::default()).unwrap();
        assert_eq!(
            rgba(&image, 3, 2),
            colour(SectionDiagnosticKind::EdgeOnPlane)
        );
        assert_eq!(image.metadata["diagnostics"]["unlocated"], 1);
        assert_eq!(
            image.metadata["diagnostics"]["legend"][2]["located_by_face_segment"],
            1
        );
        assert_eq!(image.metadata["claims"]["closed_loops"], false);
        report.segments.clear();
        let image = render_section(&report, &camera(), &SectionViewLimits::default()).unwrap();
        assert!(image.rgba.chunks_exact(4).all(|p| p == BACKGROUND));
        assert_eq!(image.metadata["diagnostics"]["unlocated"], 2);
    }
    #[test]
    fn actionable_projection_refusal_and_all_budgets_prevent_partial_output() {
        let report = report();
        let mut perspective = camera();
        perspective.projection = Projection::Perspective {
            vertical_fov_degrees: 45.0,
        };
        let e = render_section(&report, &perspective, &SectionViewLimits::default()).unwrap_err();
        assert_eq!(e.code, "section_view_unsupported_projection");
        assert_eq!(e.field.as_deref(), Some("camera.projection"));
        assert!(e.hint.contains("width_mm"));
        for (field, limits) in [
            (
                "max_pixels",
                SectionViewLimits {
                    max_pixels: 99,
                    ..Default::default()
                },
            ),
            (
                "max_segments",
                SectionViewLimits {
                    max_segments: 0,
                    ..Default::default()
                },
            ),
            (
                "max_output_bytes",
                SectionViewLimits {
                    max_output_bytes: 400,
                    ..Default::default()
                },
            ),
            (
                "max_raster_steps",
                SectionViewLimits {
                    max_raster_steps: 7,
                    ..Default::default()
                },
            ),
            (
                "max_elapsed_ms",
                SectionViewLimits {
                    max_elapsed_ms: 0,
                    ..Default::default()
                },
            ),
        ] {
            let e = render_section(&report, &camera(), &limits).unwrap_err();
            assert_eq!(e.code, "section_view_budget_exceeded");
            assert_eq!(e.field.as_deref(), Some(field));
        }
        let mut clipped = camera();
        clipped.clip_planes.push([1.0, 0.0, 0.0, 0.0]);
        let e = render_section(
            &report,
            &clipped,
            &SectionViewLimits {
                max_clip_planes: 0,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("max_clip_planes"));
        let mut diagnostic = report.clone();
        diagnostic.diagnostics.push(SectionDiagnostic {
            face: face(0),
            kind: SectionDiagnosticKind::TangentVertex,
            point_mm: Some([0.0; 3]),
        });
        let e = render_section(
            &diagnostic,
            &camera(),
            &SectionViewLimits {
                max_diagnostics: 0,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("max_diagnostics"));
        assert!(render_section(&report, &camera(), &SectionViewLimits::default()).is_ok());
    }
    #[test]
    fn invalid_and_extreme_coordinates_refuse_and_offscreen_points_do_not_draw() {
        let mut bad = report();
        bad.segments[0].endpoints_mm[1][0] = f64::NAN;
        let e = render_section(&bad, &camera(), &SectionViewLimits::default()).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("segments[0].endpoints_mm"));
        bad = report();
        bad.segments[0].endpoints_mm[0] = [f64::MAX; 3];
        assert!(render_section(&bad, &camera(), &SectionViewLimits::default()).is_err());
        bad = report();
        bad.segments[0].endpoints_mm = [[-1e30, 0.0, 0.0], [1e30, 0.0, 0.0]];
        assert!(render_section(&bad, &camera(), &SectionViewLimits::default()).is_err());
        bad = report();
        bad.segments.clear();
        bad.diagnostics.push(SectionDiagnostic {
            face: face(0),
            kind: SectionDiagnosticKind::TangentVertex,
            point_mm: Some([0.0, 0.0, 100.0]),
        });
        let image = render_section(&bad, &camera(), &SectionViewLimits::default()).unwrap();
        assert!(image.rgba.chunks_exact(4).all(|p| p == BACKGROUND));
        assert_eq!(image.metadata["diagnostics"]["legend"][3]["clipped"], 1);
        bad.diagnostics[0].point_mm = Some([f64::INFINITY, 0.0, 0.0]);
        assert!(render_section(&bad, &camera(), &SectionViewLimits::default()).is_err());
    }
    #[test]
    fn actual_section_kernel_report_produces_the_analytic_open_segment() {
        use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
        use crate::modeller::section::{SectionOptions, section};
        use crate::modeller::spatial::{SpatialIndex, SpatialLimits};
        let asset = ModelAsset {
            meshes: vec![Mesh {
                id: "crossing".into(),
                positions: vec![[-2.0, 0.0, -1.0], [2.0, 0.0, 1.0], [0.0, 2.0, -1.0]],
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "object".into(),
                name: "open triangle".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: Vec::new(),
            textures: Vec::new(),
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: Vec::new(),
        };
        let spatial = SpatialIndex::build(&asset, &SpatialLimits::default()).unwrap();
        let report = section(&spatial, [0.0, 0.0, 1.0, 0.0], &SectionOptions::default()).unwrap();
        assert_eq!(report.segments.len(), 1);
        let points = report.segments[0].endpoints_mm;
        assert!(points.contains(&[0.0, 0.0, 0.0]));
        assert!(points.contains(&[1.0, 1.0, 0.0]));
        let image = render_section(&report, &camera(), &SectionViewLimits::default()).unwrap();
        assert_eq!(rgba(&image, 5, 5), SEGMENT);
        assert_eq!(rgba(&image, 6, 4), SEGMENT);
        assert_eq!(image.metadata["segments"]["drawn"], 1);
    }
}
