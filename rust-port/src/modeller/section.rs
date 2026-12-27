//! Bounded plane intersections of triangle soups; segments do not imply closed loops.
use super::camera::{cross, dot, finite, norm, normalized_plane, sub};
use super::mesh::{ModelError, ModelResult};
use super::spatial::{FaceRef, SpatialIndex, WorldTriangle};
use serde::{Deserialize, Serialize};
use std::{
    mem::size_of,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SectionOptions {
    pub tolerance_mm: f64,
    pub max_triangles: usize,
    pub max_segments: usize,
    pub max_diagnostics: usize,
    /// Typed report plus allocated segment/diagnostic capacities, excluding allocator overhead.
    pub max_output_bytes: u64,
    pub max_elapsed_ms: u64,
}
impl Default for SectionOptions {
    fn default() -> Self {
        Self {
            tolerance_mm: 1e-7,
            max_triangles: 5_000_000,
            max_segments: 1_000_000,
            max_diagnostics: 100_000,
            max_output_bytes: 256 * 1024 * 1024,
            max_elapsed_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionSegment {
    pub face: FaceRef,
    pub endpoints_mm: [[f64; 3]; 2],
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SectionDiagnosticKind {
    Coplanar,
    WithinTolerance,
    EdgeOnPlane,
    TangentVertex,
    DegenerateTriangle,
    NumericalAmbiguity,
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionDiagnostic {
    pub face: FaceRef,
    pub kind: SectionDiagnosticKind,
    pub point_mm: Option<[f64; 3]>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionReport {
    /// Unit-normal plane; the input coefficient scale has no geometric effect.
    pub plane: [f64; 4],
    pub tolerance_mm: f64,
    pub triangles_checked: usize,
    pub segments: Vec<SectionSegment>,
    pub diagnostics: Vec<SectionDiagnostic>,
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut error = ModelError::new("section_invalid_input", message, 2);
    error.field = Some(field.into());
    error.hint =
        "Supply a finite nonzero plane normal and explicit sufficient section limits.".into();
    error
}
fn budget(field: &str, face: Option<FaceRef>) -> ModelError {
    let mut error = invalid(
        field,
        format!(
            "Triangle-soup section exceeded {field} at {face:?}; no complete section was produced"
        ),
    );
    error.code = "section_budget_exceeded".into();
    error
}

struct Output<'a> {
    report: SectionReport,
    limits: &'a SectionOptions,
    bytes: u64,
}
impl Output<'_> {
    fn diagnostic(
        &mut self,
        face: FaceRef,
        kind: SectionDiagnosticKind,
        point_mm: Option<[f64; 3]>,
    ) -> ModelResult<()> {
        if self.report.diagnostics.len() >= self.limits.max_diagnostics {
            return Err(budget("max_diagnostics", Some(face)));
        }
        reserve_slot(
            &mut self.report.diagnostics,
            self.limits.max_diagnostics,
            &mut self.bytes,
            self.limits.max_output_bytes,
            face,
        )?;
        self.report.diagnostics.push(SectionDiagnostic {
            face,
            kind,
            point_mm,
        });
        Ok(())
    }
    fn segment(&mut self, face: FaceRef, endpoints_mm: [[f64; 3]; 2]) -> ModelResult<()> {
        if self.report.segments.len() >= self.limits.max_segments {
            return Err(budget("max_segments", Some(face)));
        }
        reserve_slot(
            &mut self.report.segments,
            self.limits.max_segments,
            &mut self.bytes,
            self.limits.max_output_bytes,
            face,
        )?;
        self.report
            .segments
            .push(SectionSegment { face, endpoints_mm });
        Ok(())
    }
}

fn reserve_slot<T>(
    values: &mut Vec<T>,
    max_count: usize,
    allocated_bytes: &mut u64,
    max_bytes: u64,
    face: FaceRef,
) -> ModelResult<()> {
    if values.len() < values.capacity() {
        return Ok(());
    }
    let available_bytes = max_bytes
        .checked_sub(*allocated_bytes)
        .ok_or_else(|| budget("max_output_bytes", Some(face)))?;
    let available_items =
        usize::try_from(available_bytes / size_of::<T>() as u64).unwrap_or(usize::MAX);
    let remaining_items = max_count
        .checked_sub(values.len())
        .ok_or_else(|| budget("output_count", Some(face)))?;
    // Grow geometrically instead of reallocating every record. Both spare capacity
    // and populated entries consume the explicit byte budget before allocation.
    let growth = values
        .capacity()
        .max(16)
        .min(remaining_items)
        .min(available_items);
    if growth == 0 {
        return Err(budget("max_output_bytes", Some(face)));
    }
    let bytes = growth
        .checked_mul(size_of::<T>())
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| budget("max_output_bytes", Some(face)))?;
    values
        .try_reserve_exact(growth)
        .map_err(|_| budget("allocation", Some(face)))?;
    *allocated_bytes = allocated_bytes
        .checked_add(bytes)
        .ok_or_else(|| budget("max_output_bytes", Some(face)))?;
    Ok(())
}

/// Plane equation dot(n,p)+d=0 in canonical world mm. The spatial index is shared;
/// this operation neither expands mesh instances again nor changes source geometry.
pub fn section(
    index: &SpatialIndex,
    plane: [f64; 4],
    options: &SectionOptions,
) -> ModelResult<SectionReport> {
    section_triangles(index.triangles(), plane, options)
}

fn section_triangles(
    triangles: &[WorldTriangle],
    plane: [f64; 4],
    options: &SectionOptions,
) -> ModelResult<SectionReport> {
    let start = Instant::now();
    if !options.tolerance_mm.is_finite() || options.tolerance_mm < 0.0 {
        return Err(invalid(
            "tolerance_mm",
            "Section tolerance must be finite and nonnegative",
        ));
    }
    let plane = normalized_plane(plane).map_err(|e| invalid("plane", e.message))?;
    if triangles.len() > options.max_triangles {
        return Err(budget(
            "max_triangles",
            triangles.get(options.max_triangles).map(|t| t.face),
        ));
    }
    if options.max_elapsed_ms == 0 {
        return Err(budget("max_elapsed_ms", None));
    }
    if size_of::<SectionReport>() as u64 > options.max_output_bytes {
        return Err(budget("max_output_bytes", None));
    }
    let mut out = Output {
        report: SectionReport {
            plane,
            tolerance_mm: options.tolerance_mm,
            triangles_checked: 0,
            segments: Vec::new(),
            diagnostics: Vec::new(),
        },
        limits: options,
        bytes: size_of::<SectionReport>() as u64,
    };
    for triangle in triangles {
        if out.report.triangles_checked & 255 == 0
            && start.elapsed() >= Duration::from_millis(options.max_elapsed_ms)
        {
            return Err(budget("max_elapsed_ms", Some(triangle.face)));
        }
        intersect(triangle, plane, &mut out)?;
        out.report.triangles_checked += 1;
    }
    if start.elapsed() >= Duration::from_millis(options.max_elapsed_ms) {
        return Err(budget("max_elapsed_ms", triangles.last().map(|t| t.face)));
    }
    Ok(out.report)
}

fn intersect(triangle: &WorldTriangle, plane: [f64; 4], out: &mut Output<'_>) -> ModelResult<()> {
    let points = triangle.positions;
    let face = triangle.face;
    if points.iter().any(|&p| !finite(p)) {
        return Err(invalid(
            "positions",
            format!("Nonfinite source point at {face:?}"),
        ));
    }
    let normal = [plane[0], plane[1], plane[2]];
    let mut distance = [0.0; 3];
    let mut roundoff = [0.0; 3];
    for i in 0..3 {
        distance[i] = dot(normal, points[i]) + plane[3];
        roundoff[i] = 8.0
            * f64::EPSILON
            * (dot(normal.map(f64::abs), points[i].map(f64::abs)) + plane[3].abs());
        if !distance[i].is_finite() || !roundoff[i].is_finite() {
            return out.diagnostic(face, SectionDiagnosticKind::NumericalAmbiguity, None);
        }
    }
    // Clearly separated triangles can be excluded despite an imprecise plane evaluation.
    if (0..3).all(|i| distance[i] > out.limits.tolerance_mm + roundoff[i])
        || (0..3).all(|i| distance[i] < -out.limits.tolerance_mm - roundoff[i])
    {
        return Ok(());
    }
    // Do not certify a near-plane feature when numerical uncertainty exceeds the
    // user's geometric tolerance. Retain the located face for another frame/query.
    if roundoff.iter().any(|&e| e > out.limits.tolerance_mm)
        || (0..3).any(|i| {
            roundoff[i] > 0.0 && (distance[i].abs() - out.limits.tolerance_mm).abs() <= roundoff[i]
        })
    {
        return out.diagnostic(face, SectionDiagnosticKind::NumericalAmbiguity, None);
    }
    let ab = sub(points[1], points[0]);
    let ac = sub(points[2], points[0]);
    let scale = ab
        .iter()
        .chain(ac.iter())
        .map(|x| x.abs())
        .fold(0.0, f64::max);
    if !scale.is_finite() {
        return out.diagnostic(face, SectionDiagnosticKind::NumericalAmbiguity, None);
    }
    if scale == 0.0 || norm(cross(ab.map(|x| x / scale), ac.map(|x| x / scale))) == 0.0 {
        return out.diagnostic(face, SectionDiagnosticKind::DegenerateTriangle, None);
    }
    let on: [bool; 3] = std::array::from_fn(|i| distance[i].abs() <= out.limits.tolerance_mm);
    let count = on.iter().filter(|&&v| v).count();
    if count == 3 {
        return out.diagnostic(
            face,
            if distance.iter().all(|&d| d == 0.0) {
                SectionDiagnosticKind::Coplanar
            } else {
                SectionDiagnosticKind::WithinTolerance
            },
            None,
        );
    }
    if (0..3).any(|i| on[i] && distance[i] != 0.0) {
        out.diagnostic(face, SectionDiagnosticKind::WithinTolerance, None)?;
    }
    let projected = |i: usize| -> [f64; 3] {
        std::array::from_fn(|axis| points[i][axis] - normal[axis] * distance[i])
    };
    let mut hits = [[0.0; 3]; 3];
    let mut hit_count = 0;
    for i in 0..3 {
        if on[i] {
            hits[hit_count] = projected(i);
            hit_count += 1;
        }
    }
    if count == 2 {
        out.diagnostic(face, SectionDiagnosticKind::EdgeOnPlane, None)?;
    }
    if count < 2 {
        for i in 0..3 {
            let j = (i + 1) % 3;
            if on[i] || on[j] || distance[i].is_sign_positive() == distance[j].is_sign_positive() {
                continue;
            }
            // Scale signed distances before division to avoid overflow in da-db.
            let scale = distance[i].abs().max(distance[j].abs());
            let a = distance[i] / scale;
            let b = distance[j] / scale;
            let t = a / (a - b);
            let p = std::array::from_fn(|axis| (1.0 - t) * points[i][axis] + t * points[j][axis]);
            if hit_count >= hits.len() || !finite(p) || !t.is_finite() || !(0.0..=1.0).contains(&t)
            {
                return out.diagnostic(face, SectionDiagnosticKind::NumericalAmbiguity, None);
            }
            hits[hit_count] = p;
            hit_count += 1;
        }
    }
    if hits[..hit_count].iter().any(|&p| !finite(p)) {
        return out.diagnostic(face, SectionDiagnosticKind::NumericalAmbiguity, None);
    }
    match hit_count {
        0 => Ok(()),
        1 => out.diagnostic(face, SectionDiagnosticKind::TangentVertex, Some(hits[0])),
        2 if hits[0] == hits[1] => {
            out.diagnostic(face, SectionDiagnosticKind::TangentVertex, Some(hits[0]))
        }
        2 => out.segment(face, [hits[0], hits[1]]),
        _ => out.diagnostic(face, SectionDiagnosticKind::NumericalAmbiguity, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn triangle(face: usize, positions: [[f64; 3]; 3]) -> WorldTriangle {
        WorldTriangle {
            face: FaceRef {
                object: 2,
                mesh: 1,
                face,
            },
            positions,
        }
    }
    fn run(triangles: &[WorldTriangle]) -> SectionReport {
        section_triangles(triangles, [0.0, 0.0, 1.0, 0.0], &SectionOptions::default()).unwrap()
    }
    fn endpoints(report: &SectionReport) -> Vec<[f64; 3]> {
        let mut points = report.segments[0].endpoints_mm.to_vec();
        points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        points
    }
    #[test]
    fn analytic_crossing_has_expected_endpoints_and_source_identity() {
        let triangle = triangle(7, [[0.0, 0.0, -1.0], [2.0, 0.0, 1.0], [0.0, 2.0, 1.0]]);
        let report = run(&[triangle]);
        assert_eq!(report.triangles_checked, 1);
        assert_eq!(report.segments.len(), 1);
        assert_eq!(report.segments[0].face, triangle.face);
        assert_eq!(endpoints(&report), [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
        assert!(report.diagnostics.is_empty());
    }
    #[test]
    fn open_disconnected_soup_keeps_individual_located_segments() {
        let input = [
            triangle(0, [[0.0, 0.0, -1.0], [2.0, 0.0, 1.0], [0.0, 2.0, 1.0]]),
            triangle(1, [[10.0, 0.0, -1.0], [12.0, 0.0, 1.0], [10.0, 2.0, 1.0]]),
        ];
        let retained = input;
        let report = run(&input);
        assert_eq!(report.segments.len(), 2);
        assert_eq!(input, retained);
        assert_eq!(report.segments[1].face.face, 1);
    }
    #[test]
    fn coplanar_edge_tangent_and_degenerate_cases_remain_explicit() {
        let report = run(&[
            triangle(0, [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]),
            triangle(1, [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 1.0]]),
            triangle(2, [[0.0, 0.0, 0.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]]),
            triangle(3, [[0.0; 3]; 3]),
        ]);
        assert_eq!(report.segments.len(), 1);
        for (face, kind) in [
            (0, SectionDiagnosticKind::Coplanar),
            (1, SectionDiagnosticKind::EdgeOnPlane),
            (2, SectionDiagnosticKind::TangentVertex),
            (3, SectionDiagnosticKind::DegenerateTriangle),
        ] {
            assert!(
                report
                    .diagnostics
                    .iter()
                    .any(|d| d.face.face == face && d.kind == kind)
            );
        }
    }
    #[test]
    fn tolerant_snapping_is_diagnosed_and_does_not_create_closed_loop_claims() {
        let report = run(&[triangle(
            0,
            [[0.0, 0.0, 1e-8], [1.0, 0.0, 1e-8], [0.0, 1.0, 1.0]],
        )]);
        assert_eq!(report.segments.len(), 1);
        assert_eq!(report.segments[0].endpoints_mm[0][2], 0.0);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.kind == SectionDiagnosticKind::WithinTolerance)
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.kind == SectionDiagnosticKind::EdgeOnPlane)
        );
    }
    #[test]
    fn plane_scale_and_winding_do_not_change_section_geometry() {
        let points = [[0.0, 0.0, 0.0], [2.0, 0.0, 2.0], [0.0, 2.0, 2.0]];
        let a = section_triangles(
            &[triangle(0, points)],
            [0.0, 0.0, 1.0, -1.0],
            &SectionOptions::default(),
        )
        .unwrap();
        let b = section_triangles(
            &[triangle(0, [points[2], points[1], points[0]])],
            [0.0, 0.0, -100.0, 100.0],
            &SectionOptions::default(),
        )
        .unwrap();
        assert_eq!(endpoints(&a), endpoints(&b));
    }
    #[test]
    fn huge_coordinate_roundoff_is_unresolved_not_a_clean_section() {
        let input = [triangle(
            0,
            [[1e15, 0.0, -1.0], [1e15 + 2.0, 0.0, 1.0], [1e15, 2.0, 1.0]],
        )];
        let report =
            section_triangles(&input, [1.0, 0.0, 1.0, -1e15], &SectionOptions::default()).unwrap();
        assert!(report.segments.is_empty());
        assert_eq!(
            report.diagnostics[0].kind,
            SectionDiagnosticKind::NumericalAmbiguity
        );
    }

    #[test]
    fn tolerance_boundary_roundoff_is_reported_as_ambiguous() {
        let input = [triangle(
            0,
            [[0.0, 0.0, 1e-7], [2.0, 0.0, -1.0], [0.0, 2.0, 1.0]],
        )];
        let report = run(&input);
        assert!(report.segments.is_empty());
        assert_eq!(
            report.diagnostics[0].kind,
            SectionDiagnosticKind::NumericalAmbiguity
        );
    }
    #[test]
    fn invalid_planes_values_and_each_resource_limit_fail_explicitly() {
        let crossing = [triangle(
            0,
            [[0.0, 0.0, -1.0], [2.0, 0.0, 1.0], [0.0, 2.0, 1.0]],
        )];
        for plane in [
            [0.0; 4],
            [0.0, 0.0, f64::NAN, 0.0],
            [1.0, 0.0, 0.0, f64::INFINITY],
        ] {
            assert_eq!(
                section_triangles(&crossing, plane, &SectionOptions::default())
                    .unwrap_err()
                    .code,
                "section_invalid_input"
            );
        }
        for which in 0..4 {
            let mut options = SectionOptions::default();
            match which {
                0 => options.max_triangles = 0,
                1 => options.max_segments = 0,
                2 => options.max_output_bytes = 0,
                _ => options.max_elapsed_ms = 0,
            }
            assert_eq!(
                section_triangles(&crossing, [0.0, 0.0, 1.0, 0.0], &options)
                    .unwrap_err()
                    .code,
                "section_budget_exceeded"
            );
        }
        let options = SectionOptions {
            max_diagnostics: 0,
            ..SectionOptions::default()
        };
        let coplanar = [triangle(
            0,
            [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        )];
        assert_eq!(
            section_triangles(&coplanar, [0.0, 0.0, 1.0, 0.0], &options)
                .unwrap_err()
                .code,
            "section_budget_exceeded"
        );
        let bad = [triangle(
            0,
            [[f64::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        )];
        assert_eq!(
            section_triangles(&bad, [0.0, 0.0, 1.0, 0.0], &SectionOptions::default())
                .unwrap_err()
                .code,
            "section_invalid_input"
        );
    }

    #[test]
    fn section_growth_keeps_allocated_capacity_within_explicit_output_budget() {
        let crossing = [[0.0, 0.0, -1.0], [2.0, 0.0, 1.0], [0.0, 2.0, 1.0]];
        let mut input: Vec<_> = (0..40).map(|face| triangle(face, crossing)).collect();
        let options = SectionOptions {
            max_output_bytes: (size_of::<SectionReport>() + 40 * size_of::<SectionSegment>())
                as u64,
            ..SectionOptions::default()
        };
        let report = section_triangles(&input, [0.0, 0.0, 1.0, 0.0], &options).unwrap();
        assert_eq!(report.segments.len(), 40);
        assert_eq!(report.segments[39].face.face, 39);
        let allocated = size_of::<SectionReport>()
            + report.segments.capacity() * size_of::<SectionSegment>()
            + report.diagnostics.capacity() * size_of::<SectionDiagnostic>();
        assert!(allocated as u64 <= options.max_output_bytes);
        input.push(triangle(40, crossing));
        let error = section_triangles(&input, [0.0, 0.0, 1.0, 0.0], &options).unwrap_err();
        assert_eq!(error.code, "section_budget_exceeded");
        assert_eq!(error.field.as_deref(), Some("max_output_bytes"));
        assert!(error.message.contains("face: 40"));
    }

    #[test]
    fn section_options_allow_partial_defaults_and_reject_unknown_fields() {
        let options: SectionOptions = serde_json::from_str(r#"{"max_segments":2}"#).unwrap();
        assert_eq!(options.max_segments, 2);
        assert_eq!(options.tolerance_mm, 1e-7);
        let defaults: SectionOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.max_segments, 1_000_000);
        let e = serde_json::from_str::<SectionOptions>(r#"{"tolerence_mm":1.0}"#).unwrap_err();
        assert!(e.to_string().contains("tolerence_mm"));
        assert!(e.to_string().contains("unknown field"));
    }
}
