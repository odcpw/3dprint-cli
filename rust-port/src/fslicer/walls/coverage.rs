use super::*;
use crate::planar::{Point, PolygonSet, Quantizer, Ring, WorkBudget};

#[derive(Clone, Copy)]
struct Segment {
    a: [f64; 2],
    b: [f64; 2],
}
struct Node {
    lo: [f64; 2],
    hi: [f64; 2],
    first: usize,
    end: usize,
    children: Option<(usize, usize)>,
}
struct DistanceIndex {
    segments: Vec<Segment>,
    nodes: Vec<Node>,
}
impl DistanceIndex {
    fn new(paths: &[Vec<[f64; 2]>], budget: &mut WorkBudget) -> WallResult<Self> {
        let n = paths
            .iter()
            .map(|p| p.len().saturating_sub(1))
            .sum::<usize>();
        budget.charge(
            (n as u64)
                .checked_mul(256)
                .ok_or_else(|| error("resource_budget", "Segment count overflow"))?,
            n as u64,
        )?;
        let segments = paths
            .iter()
            .flat_map(|p| p.windows(2).map(|e| Segment { a: e[0], b: e[1] }))
            .collect();
        let mut result = Self {
            segments,
            nodes: vec![],
        };
        if n > 0 {
            result.build(0, n, budget)?;
        }
        Ok(result)
    }
    fn build(&mut self, first: usize, end: usize, budget: &mut WorkBudget) -> WallResult<usize> {
        budget.charge(0, (end - first) as u64)?;
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for s in &self.segments[first..end] {
            for k in 0..2 {
                lo[k] = lo[k].min(s.a[k]).min(s.b[k]);
                hi[k] = hi[k].max(s.a[k]).max(s.b[k]);
            }
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            lo,
            hi,
            first,
            end,
            children: None,
        });
        if end - first > 8 {
            let axis = usize::from(hi[1] - lo[1] > hi[0] - lo[0]);
            let mid = (first + end) / 2;
            self.segments[first..end].select_nth_unstable_by(mid - first, |a, b| {
                (a.a[axis] + a.b[axis]).total_cmp(&(b.a[axis] + b.b[axis]))
            });
            let a = self.build(first, mid, budget)?;
            let b = self.build(mid, end, budget)?;
            self.nodes[id].children = Some((a, b));
        }
        Ok(id)
    }
    fn distance(&self, p: [f64; 2], budget: &mut WorkBudget) -> WallResult<f64> {
        let mut best = f64::INFINITY;
        if self.nodes.is_empty() {
            return Ok(best);
        }
        let mut stack = vec![0];
        while let Some(id) = stack.pop() {
            budget.charge(0, 1)?;
            let node = &self.nodes[id];
            let lower = (0..2)
                .map(|k| (node.lo[k] - p[k]).max(p[k] - node.hi[k]).max(0.).powi(2))
                .sum::<f64>();
            if lower > best {
                continue;
            }
            if let Some((a, b)) = node.children {
                stack.push(a);
                stack.push(b);
            } else {
                for s in &self.segments[node.first..node.end] {
                    let v = [s.b[0] - s.a[0], s.b[1] - s.a[1]];
                    let d = v[0] * v[0] + v[1] * v[1];
                    let t = if d == 0. {
                        0.
                    } else {
                        ((p[0] - s.a[0]) * v[0] + (p[1] - s.a[1]) * v[1]) / d
                    }
                    .clamp(0., 1.);
                    best = best.min(
                        (p[0] - s.a[0] - t * v[0]).powi(2) + (p[1] - s.a[1] - t * v[1]).powi(2),
                    );
                }
            }
        }
        Ok(best.sqrt())
    }
}

/// Measure every source boundary edge against independently evaluated round
/// segment sweeps. The upper bound includes the largest unsampled half-step.
pub fn measure_boundary(
    domain: &PolygonSet,
    paths: &[d::NativePath],
    step_mm: f64,
    numerical_error_mm: f64,
    budget: &mut WorkBudget,
) -> WallResult<BoundaryMeasure> {
    if !step_mm.is_finite()
        || step_mm <= 0.
        || !numerical_error_mm.is_finite()
        || numerical_error_mm < 0.
    {
        return Err(error(
            "invalid_policy",
            "Boundary sampling requires finite positive step and nonnegative uncertainty",
        ));
    }
    let width = paths.first().map(|p| p.bead.width_mm).unwrap_or(0.);
    if paths.iter().any(|p| {
        !p.bead.width_mm.is_finite()
            || p.bead.width_mm <= 0.
            || p.bead.width_mm != width
            || p.points.iter().any(|p| p.0.iter().any(|x| !x.is_finite()))
    }) {
        return Err(error(
            "invalid_path",
            "Boundary check requires finite constant-width paths",
        ));
    }
    let coordinates: Vec<_> = paths
        .iter()
        .map(|p| p.points.iter().map(|p| [p.0[0], p.0[1]]).collect())
        .collect();
    measure_edges(
        domain,
        &coordinates,
        width / 2.,
        step_mm,
        numerical_error_mm,
        budget,
    )
}

/// Nominal XY coverage of explicitly selected imported deposition events. This
/// keeps observed commands in FS02's observation type; no desired paths or
/// simulated volumes are invented from donor extrusion. Every event is checked.
pub fn measure_observed_boundary(
    domain: &PolygonSet,
    observation: &d::ObservedCommandPlan,
    event_ids: &[String],
    step_mm: f64,
    numerical_error_mm: f64,
    budget: &mut WorkBudget,
) -> WallResult<BoundaryMeasure> {
    observation.validate(&observation.options.limits)?;
    if event_ids.is_empty()
        || !step_mm.is_finite()
        || step_mm <= 0.
        || !numerical_error_mm.is_finite()
        || numerical_error_mm < 0.
    {
        return Err(error(
            "invalid_observation_selection",
            "Nonempty explicit selection and valid numerical bounds required",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut coordinates = Vec::new();
    let mut width = None;
    let mut z = None;
    for id in event_ids {
        if !seen.insert(id) {
            return Err(error(
                "invalid_observation_selection",
                "Duplicate event selection",
            ));
        }
        let event = observation
            .events
            .iter()
            .find(|e| &e.id == id)
            .ok_or_else(|| error("invalid_observation_selection", "Unknown event selection"))?;
        let w = event
            .profile
            .width
            .as_ref()
            .ok_or_else(|| {
                error(
                    "unknown_width",
                    "Selected donor event has no explicit local width",
                )
            })?
            .value_mm;
        if !w.is_finite() || w <= 0. || width.is_some_and(|old| old != w) || event.spans.is_empty()
        {
            return Err(error(
                "invalid_observation_selection",
                "Selected events need one explicit fixed width and positive deposition spans",
            ));
        }
        width = Some(w);
        for span in &event.spans {
            if !span.volumes.deposited_command_mm3.is_some_and(|v| v > 0.)
                || span.start.0[2] != span.end.0[2]
                || z.is_some_and(|old| old != span.end.0[2])
            {
                return Err(error(
                    "invalid_observation_selection",
                    "Selected events must deposit on one common XY plane",
                ));
            }
            z = Some(span.end.0[2]);
            budget.charge(64, 1)?;
            coordinates.push(vec![
                [span.start.0[0], span.start.0[1]],
                [span.end.0[0], span.end.0[1]],
            ]);
        }
    }
    measure_edges(
        domain,
        &coordinates,
        width.unwrap() / 2.,
        step_mm,
        numerical_error_mm,
        budget,
    )
}

pub(crate) fn measure_excess(
    excess: &PolygonSet,
    source: &PolygonSet,
    step_mm: f64,
    numerical_error_mm: f64,
    allowed_mm: f64,
    budget: &mut WorkBudget,
) -> WallResult<RegionMeasure> {
    let coordinates = source
        .rings()
        .map(|r| {
            let mut v: Vec<_> = r
                .points
                .iter()
                .map(|p| {
                    [
                        p.x as f64 * source.quantum_mm,
                        p.y as f64 * source.quantum_mm,
                    ]
                })
                .collect();
            if !v.is_empty() {
                v.push(v[0]);
            }
            v
        })
        .collect::<Vec<_>>();
    let boundary = measure_edges(
        excess,
        &coordinates,
        0.,
        step_mm,
        numerical_error_mm,
        budget,
    )?;
    let mut result = RegionMeasure {
        maximum_observed_distance_mm: boundary.maximum_observed_deficit_mm,
        maximum_distance_upper_bound_mm: boundary.maximum_deficit_upper_bound_mm,
        worst_point_mm: boundary.worst.as_ref().map(|w| w.point_mm),
        boundary,
        cells: 0,
    };
    if excess.regions.is_empty() {
        return Ok(result);
    }
    let source_index = DistanceIndex::new(&coordinates, budget)?;
    let excess_coordinates: Vec<_> = excess
        .rings()
        .map(|r| {
            let mut points: Vec<_> = r
                .points
                .iter()
                .map(|p| {
                    [
                        p.x as f64 * excess.quantum_mm,
                        p.y as f64 * excess.quantum_mm,
                    ]
                })
                .collect();
            points.push(points[0]);
            points
        })
        .collect();
    let excess_index = DistanceIndex::new(&excess_coordinates, budget)?;
    let vertices = excess.rings().map(|r| r.points.len() as u64).sum::<u64>();
    // Binary subdivision of an i64 rectangle needs at most 128 pending cells.
    // Bounds include four grid ticks for float evaluation of distances/corners;
    // no input coordinate is moved or thin region omitted.
    budget.charge(128 * 32, 1)?;
    let roundoff = 4. * excess.quantum_mm;
    for region in &excess.regions {
        let lo = Point {
            x: region.outer.points.iter().map(|p| p.x).min().unwrap(),
            y: region.outer.points.iter().map(|p| p.y).min().unwrap(),
        };
        let hi = Point {
            x: region.outer.points.iter().map(|p| p.x).max().unwrap(),
            y: region.outer.points.iter().map(|p| p.y).max().unwrap(),
        };
        let mut pending = vec![(lo, hi)];
        while let Some((lo, hi)) = pending.pop() {
            budget.charge(0, 1)?;
            result.cells += 1;
            let mid = Point {
                x: lo.x + (hi.x - lo.x) / 2,
                y: lo.y + (hi.y - lo.y) / 2,
            };
            let point = [
                mid.x as f64 * excess.quantum_mm,
                mid.y as f64 * excess.quantum_mm,
            ];
            let radius = ((hi.x - mid.x).max(mid.x - lo.x) as f64)
                .hypot((hi.y - mid.y).max(mid.y - lo.y) as f64)
                * excess.quantum_mm;
            let to_edge = excess_index.distance(point, budget)?;
            budget.charge(0, vertices)?;
            let inside = excess.contains_point(mid);
            if !inside && to_edge > radius + roundoff {
                // Connected cell cannot meet any excess boundary or interior.
                continue;
            }
            let distance = source_index.distance(point, budget)?;
            if !distance.is_finite() {
                return Err(error(
                    "missing_source_boundary",
                    "Nonempty excess has no source boundary",
                ));
            }
            if inside && distance > result.maximum_observed_distance_mm {
                result.maximum_observed_distance_mm = distance;
                result.worst_point_mm = Some(point);
            }
            let upper = distance + radius + roundoff + numerical_error_mm;
            if upper <= allowed_mm
                || (inside && distance > allowed_mm)
                || radius <= step_mm / 2.
                || (hi.x - lo.x <= 1 && hi.y - lo.y <= 1)
            {
                result.maximum_distance_upper_bound_mm =
                    result.maximum_distance_upper_bound_mm.max(upper);
                continue;
            }
            if hi.x - lo.x >= hi.y - lo.y {
                pending.push((lo, Point { x: mid.x, y: hi.y }));
                pending.push((Point { x: mid.x, y: lo.y }, hi));
            } else {
                pending.push((lo, Point { x: hi.x, y: mid.y }));
                pending.push((Point { x: lo.x, y: mid.y }, hi));
            }
        }
    }
    Ok(result)
}

fn measure_edges(
    domain: &PolygonSet,
    coordinates: &[Vec<[f64; 2]>],
    radius: f64,
    step_mm: f64,
    numerical_error_mm: f64,
    budget: &mut WorkBudget,
) -> WallResult<BoundaryMeasure> {
    let index = DistanceIndex::new(&coordinates, budget)?;
    let mut result = BoundaryMeasure {
        maximum_observed_deficit_mm: 0.,
        maximum_deficit_upper_bound_mm: 0.,
        samples: 0,
        worst: None,
    };
    for (ri, ring) in domain.rings().enumerate() {
        for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            let a = [
                a.x as f64 * domain.quantum_mm,
                a.y as f64 * domain.quantum_mm,
            ];
            let b = [
                b.x as f64 * domain.quantum_mm,
                b.y as f64 * domain.quantum_mm,
            ];
            let length = (a[0] - b[0]).hypot(a[1] - b[1]);
            let count = (length / step_mm).ceil().max(1.);
            if !count.is_finite() || count > 10_000_000. {
                return Err(error(
                    "resource_budget",
                    "Boundary edge sampling exceeds ten million points",
                ));
            }
            let count = count as u64;
            budget.charge(0, count)?;
            let mut local = 0f64;
            for i in 0..=count {
                let t = i as f64 / count as f64;
                let point = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
                let deficit = (index.distance(point, budget)? - radius).max(0.);
                if !deficit.is_finite() {
                    return Err(error(
                        "no_wall_paths",
                        "No path can witness a nonempty source boundary",
                    ));
                }
                local = local.max(deficit);
                result.samples += 1;
                if result.worst.is_none() || deficit > result.maximum_observed_deficit_mm {
                    result.maximum_observed_deficit_mm = deficit;
                    result.worst = Some(BoundaryWitness {
                        ring: ri,
                        point_mm: point,
                        deficit_mm: deficit,
                    });
                }
            }
            result.maximum_deficit_upper_bound_mm = result
                .maximum_deficit_upper_bound_mm
                .max(local + length / count as f64 / 2. + numerical_error_mm);
        }
    }
    Ok(result)
}

pub(crate) fn sweep(
    paths: &[d::NativePath],
    policy: &WallPolicy,
    inherited: f64,
    budget: &mut WorkBudget,
) -> WallResult<(PolygonSet, SweepTopology)> {
    budget
        .temporary(|budget| {
            let output = sweep_inner(paths, policy, inherited, budget).map_err(planar_failure)?;
            let retained = output
                .0
                .retained_bytes()?
                .checked_add(output.1.retained_bytes()?)
                .ok_or_else(|| {
                    planar_failure(error("resource_budget", "Sweep output capacity overflow"))
                })?;
            Ok((output, retained))
        })
        .map_err(Into::into)
}

fn planar_failure(e: WallError) -> p::PlanarError {
    p::PlanarError {
        code: e.code,
        message: e.message,
        object_id: None,
        faces: vec![],
    }
}

const SWEEP_LEAF_SEGMENTS: usize = 64;

#[derive(Debug, Clone, Copy)]
struct SweepEdge {
    a: Point,
    b: Point,
    ordinal: usize,
    path: usize,
}
#[derive(Debug)]
struct SweptBatch {
    polygons: PolygonSet,
    topology: SweepTopology,
}
/// An internal Boolean operand, never a qualified PolygonSet. A raw child may
/// have touching contours or negative winding; its complete NonZero domain is
/// evaluated separately from its sibling at the next actual union.
#[derive(Debug)]
struct RawSweptBatch {
    paths: clipper2_rust::Paths64,
    error_bound_mm: f64,
    bounds: Option<[Point; 2]>,
}
impl RawSweptBatch {
    fn retained_bytes(&self) -> WallResult<u64> {
        paths_capacity(&self.paths)
    }
}
impl SweptBatch {
    fn retained_bytes(&self) -> p::Result<u64> {
        self.polygons
            .retained_bytes()?
            .checked_add(self.topology.retained_bytes()?)
            .ok_or_else(|| {
                planar_failure(error("resource_budget", "Sweep batch capacity overflow"))
            })
    }
}

fn sweep_inner(
    paths: &[d::NativePath],
    policy: &WallPolicy,
    inherited: f64,
    budget: &mut WorkBudget,
) -> WallResult<(PolygonSet, SweepTopology)> {
    let q = Quantizer::new(&policy.accuracy)?;
    let radius = q.tick(policy.width_mm / 2.)?;
    if radius <= 0 {
        return Err(error(
            "invalid_policy",
            "Bead radius vanishes at the selected quantum",
        ));
    }
    let input_error_mm = inherited + (q.mm(radius) - policy.width_mm / 2.).abs();
    let initial_error = input_error_mm + policy.arc_tolerance_mm + q.rounding_bound_mm();
    checked_union_error(initial_error, &policy.accuracy)?;
    // The existing cardinal capsules remain the complete fallback for open
    // paths or unsupported Joined/Round numerics. The direct lane changes only
    // approximate coverage construction, never centerline/volume/feature data.
    // Each complete independent group qualifies before final layer validation.
    let half_steps = (std::f64::consts::PI
        / (2.
            * (1. - policy.arc_tolerance_mm / q.mm(radius))
                .clamp(-1., 1.)
                .acos()))
    .ceil()
    .max(2.);
    if !half_steps.is_finite() || half_steps > 32768. {
        return Err(error(
            "resource_budget",
            "Round sweep resolution is excessive",
        ));
    }
    let half_steps = (half_steps as usize).div_ceil(4) * 4;
    reserve_items::<Point>(2 * half_steps, budget)?;
    let kernel = circle_kernel(radius, half_steps, &q, budget)?;
    let count = paths.iter().try_fold(0usize, |sum, path| {
        sum.checked_add(path.points.len().saturating_sub(1))
            .ok_or_else(|| error("resource_budget", "Sweep segment count overflow"))
    })?;
    reserve_items::<SweepEdge>(count, budget)?;
    let mut edges = Vec::with_capacity(count);
    for (path_id, path) in paths.iter().enumerate() {
        for edge in path.points.windows(2) {
            budget.charge(0, 1)?;
            let a = q.point([edge[0].0[0], edge[0].0[1]])?;
            let b = q.point([edge[1].0[0], edge[1].0[1]])?;
            if a == b {
                return Err(error(
                    "collapsed_wall_segment",
                    "Quantization collapsed a wall segment",
                ));
            }
            edges.push(SweepEdge {
                a,
                b,
                ordinal: edges.len(),
                path: path_id,
            });
        }
    }
    let batch = sweep_tree(
        &mut edges,
        &kernel,
        &q,
        &policy.accuracy,
        initial_error,
        Some(&JoinedStroke {
            paths,
            radius_ticks: radius,
            arc_tolerance_ticks: policy.arc_tolerance_mm / policy.accuracy.quantum_mm,
            input_error_mm,
        }),
        budget,
    )?;
    Ok((batch.polygons, batch.topology))
}

fn reserve_items<T>(count: usize, budget: &mut WorkBudget) -> WallResult<()> {
    let bytes = (count as u64)
        .checked_mul(std::mem::size_of::<T>() as u64)
        .ok_or_else(|| error("resource_budget", "Sweep allocation overflow"))?;
    budget.charge(bytes, count as u64)?;
    Ok(())
}
fn paths_capacity(paths: &clipper2_rust::Paths64) -> WallResult<u64> {
    let base = (paths.capacity() as u64)
        .checked_mul(std::mem::size_of::<clipper2_rust::Path64>() as u64)
        .ok_or_else(|| error("resource_budget", "Sweep paths capacity overflow"))?;
    paths.iter().try_fold(base, |sum, p| {
        sum.checked_add(
            (p.capacity() as u64)
                .checked_mul(std::mem::size_of::<clipper2_rust::Point64>() as u64)
                .ok_or_else(|| error("resource_budget", "Sweep paths capacity overflow"))?,
        )
        .ok_or_else(|| error("resource_budget", "Sweep paths capacity overflow"))
    })
}
fn checked_union_error(inherited: f64, accuracy: &p::AccuracyPolicy) -> WallResult<f64> {
    let bound = inherited + 2. * accuracy.quantum_mm;
    if !inherited.is_finite()
        || inherited < 0.
        || !bound.is_finite()
        || bound > accuracy.max_boundary_error_mm
    {
        return Err(error(
            "numeric_uncertainty",
            "Batched sweep union exceeds the positional error allowance",
        ));
    }
    Ok(bound)
}

struct JoinedStroke<'a> {
    paths: &'a [d::NativePath],
    radius_ticks: i64,
    arc_tolerance_ticks: f64,
    /// Centerline uncertainty and nominal-to-quantized radius difference only.
    /// The shared stroke API supplies its own complete construction bound.
    input_error_mm: f64,
}

fn sweep_tree(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    joined: Option<&JoinedStroke<'_>>,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    budget
        .temporary(|budget| {
            let result = qualified_sweep_components(
                edges,
                kernel,
                q,
                accuracy,
                initial_error,
                joined,
                budget,
            )
            .map_err(planar_failure)?;
            let retained = result.retained_bytes()?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}

/// Complete groups are independent only when none of their segments' radius
/// plus full error-expanded boxes meet. This includes nested annular bands:
/// an enclosing path's whole bounding box is not its filled swept domain.
/// Qualification is never applied to spatial chunks or incomplete paths.
fn qualified_sweep_components(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    joined: Option<&JoinedStroke<'_>>,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    let radius = kernel
        .iter()
        .map(|p| p.x.abs().max(p.y.abs()))
        .max()
        .unwrap_or(0);
    let padding = (accuracy.max_boundary_error_mm / accuracy.quantum_mm).ceil();
    if !padding.is_finite() || padding < 0. || padding > i64::MAX as f64 {
        return Err(error(
            "numeric_uncertainty",
            "Invalid sweep separation bound",
        ));
    }
    let expansion = radius
        .checked_add(padding as i64)
        .ok_or_else(|| error("numeric_overflow", "Sweep envelope overflow"))?;
    let groups = group_sweep_edges(edges, expansion, budget)?;
    reserve_items::<SweptBatch>(groups.len(), budget)?;
    let mut batches = Vec::with_capacity(groups.len());
    for group in groups {
        let batch = if let Some(joined) = joined {
            qualify_complete_group(
                &mut edges[group],
                kernel,
                q,
                accuracy,
                initial_error,
                joined,
                budget,
            )?
        } else {
            // Internal capsule comparator uses exactly the same full-group
            // qualification, but has no public NativePath identities to claim.
            let (result, _) = run_group_candidate(
                &mut edges[group],
                kernel,
                q,
                accuracy,
                initial_error,
                None,
                budget,
            );
            result?
        };
        batches.push(batch);
    }
    finish_independent_groups(batches, accuracy, budget)
}

/// Only strict generated topology refusal can select another construction.
/// Numeric uncertainty, invalid/range inputs, backend, work, time and cancel
/// failures are never an admission decision for another candidate.
fn retryable_group_topology(code: &str) -> bool {
    matches!(
        code,
        "touching_contours" | "self_intersecting_contour" | "contour_orientation"
    )
}

/// Scope all dead candidate scratch, including its final qualification. The
/// second result identifies qualification-stage failures, not backend errors
/// whose strings happen to mention a topology problem. Work is never refunded.
fn run_group_candidate(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    joined: Option<&JoinedStroke<'_>>,
    budget: &mut WorkBudget,
) -> (WallResult<SweptBatch>, bool) {
    let mut qualifying = false;
    let result = budget
        .temporary(|budget| {
            let raw = if let Some(joined) = joined {
                raw_stroke_group(edges, kernel, q, accuracy, initial_error, joined, budget)
            } else {
                // An unsupported individual path in the primary may have used
                // spatial capsule partitioning. Restore the group's immutable
                // ordinal order before the complete alternative construction.
                let work = (edges.len() as u64)
                    .checked_mul(edges.len().max(1).ilog2() as u64 + 1)
                    .ok_or_else(|| {
                        planar_failure(error("resource_budget", "Sweep ordering overflow"))
                    })?;
                budget.charge(0, work)?;
                edges.sort_unstable_by_key(|edge| edge.ordinal);
                raw_sweep_tree(edges, kernel, q, accuracy, initial_error, budget)
            }
            .map_err(planar_failure)?;
            qualifying = true;
            let result = finish_raw_batch(raw, accuracy, budget).map_err(planar_failure)?;
            let retained = result.retained_bytes()?;
            Ok((result, retained))
        })
        .map_err(Into::into);
    (result, qualifying)
}

fn group_path_ids(
    edges: &[SweepEdge],
    paths: &[d::NativePath],
    budget: &mut WorkBudget,
) -> WallResult<Vec<String>> {
    // Grouping orders all original edges by ordinal. Gather identities before
    // a capsule candidate may reorder that group's edges spatially.
    budget.charge(0, edges.len() as u64)?;
    let count = edges
        .iter()
        .enumerate()
        .filter(|(i, e)| *i == 0 || edges[*i - 1].path != e.path)
        .count();
    reserve_items::<String>(count, budget)?;
    let mut ids = Vec::with_capacity(count);
    for (i, edge) in edges.iter().enumerate() {
        budget.charge(0, 1)?;
        if i == 0 || edges[i - 1].path != edge.path {
            let native = paths
                .get(edge.path)
                .ok_or_else(|| error("wall_path_identity", "Sweep path identity is missing"))?;
            budget.charge(native.id.len() as u64, 0)?;
            ids.push(native.id.clone());
        }
    }
    Ok(ids)
}

fn attempt_record(
    method: p::GeneratedCandidateMethod,
    ids: &[String],
    failure: Option<WallError>,
    normalization: Option<SweepTopology>,
    budget: &mut WorkBudget,
) -> WallResult<p::GeneratedCandidateAttempt> {
    let reservation = (|| -> WallResult<()> {
        budget.charge(
            (ids.len() as u64)
                .checked_mul(std::mem::size_of::<String>() as u64)
                .ok_or_else(|| error("resource_budget", "Candidate identity overflow"))?,
            0,
        )?;
        for id in ids {
            budget.charge(id.len() as u64, 0)?;
        }
        if let Some(failure) = &failure {
            // The failed temporary has released its geometry. The error strings
            // remain live throughout the alternative and must remain charged.
            budget.charge(
                (failure.code.capacity() as u64)
                    .checked_add(failure.message.capacity() as u64)
                    .ok_or_else(|| error("resource_budget", "Candidate diagnostic overflow"))?,
                0,
            )?;
        }
        if normalization.is_some() {
            budget.charge(std::mem::size_of::<SweepTopology>() as u64, 0)?;
        }
        Ok(())
    })();
    if let Err(record_failure) = reservation {
        if record_failure.code == "cancelled" {
            return Err(record_failure);
        }
        // The primary error is already allocated. Move it out unchanged when
        // optional record storage cannot fit; callers propagate this immediately
        // and must not enter another candidate after a failed record reservation.
        return Err(failure.unwrap_or(record_failure));
    }
    Ok(p::GeneratedCandidateAttempt {
        method,
        path_ids: ids.to_vec(),
        failure: failure.map(planar_failure),
        normalization: normalization.map(Box::new),
    })
}

fn candidate_failure(
    code: String,
    attempts: Vec<p::GeneratedCandidateAttempt>,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    // Failure records contain no geometry or normalization; JSON escaping is
    // at most six bytes per input byte. Bound the error allocation first.
    let reservation = (|| -> WallResult<()> {
        let storage = attempts.iter().try_fold(0u64, |n, a| {
            n.checked_add(a.retained_bytes().map_err(WallError::from)?)
                .ok_or_else(|| error("resource_budget", "Candidate diagnostic overflow"))
        })?;
        let bound = storage
            .checked_mul(12)
            .and_then(|n| n.checked_add(8192))
            .ok_or_else(|| error("resource_budget", "Candidate diagnostic overflow"))?;
        budget.charge(bound, 0)?;
        Ok(())
    })();
    if let Err(aggregation_failure) = reservation {
        if aggregation_failure.code == "cancelled" {
            return Err(aggregation_failure);
        }
        // Preserve the computed terminal code and last actual witness without
        // cloning either string or allocating JSON. With no concrete failure,
        // retain the reservation error rather than inventing a geometry refusal.
        return Err(match attempts.into_iter().rev().find_map(|a| a.failure) {
            Some(failure) => WallError {
                code,
                message: failure.message,
            },
            None => aggregation_failure,
        });
    }
    #[derive(serde::Serialize)]
    struct Failures<'a> {
        candidate_attempts: &'a [p::GeneratedCandidateAttempt],
    }
    let message = serde_json::to_string(&Failures {
        candidate_attempts: &attempts,
    })
    .map_err(|e| error("candidate_diagnostic", e.to_string()))?;
    Err(WallError { code, message })
}

fn qualify_complete_group(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    joined: &JoinedStroke<'_>,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    use p::GeneratedCandidateMethod::{CardinalCapsules, RoundStrokeWithCapsuleFallback};
    budget
        .temporary(|budget| {
            let ids = group_path_ids(edges, joined.paths, budget).map_err(planar_failure)?;
            reserve_items::<p::GeneratedCandidateAttempt>(2, budget).map_err(planar_failure)?;
            let mut attempts = Vec::with_capacity(2);
            let (first, qualifying) = run_group_candidate(
                edges,
                kernel,
                q,
                accuracy,
                initial_error,
                Some(joined),
                budget,
            );
            let mut result = match first {
                Ok(result) => result,
                Err(failure) => {
                    let retry = qualifying && retryable_group_topology(&failure.code);
                    let terminal_code = failure.code.clone();
                    attempts.push(
                        attempt_record(
                            RoundStrokeWithCapsuleFallback,
                            &ids,
                            Some(failure),
                            None,
                            budget,
                        )
                        .map_err(planar_failure)?,
                    );
                    if !retry {
                        return candidate_failure(terminal_code, attempts, budget)
                            .map(|r| (r, 0))
                            .map_err(planar_failure);
                    }
                    // This is the same complete group, with unchanged original
                    // edges, radius and kernel. No subset or width choice changes.
                    let (second, second_qualifying) = run_group_candidate(
                        edges,
                        kernel,
                        q,
                        accuracy,
                        initial_error,
                        None,
                        budget,
                    );
                    match second {
                        Ok(result) => result,
                        Err(failure) => {
                            let code =
                                if second_qualifying && retryable_group_topology(&failure.code) {
                                    "sweep_candidates_failed".to_owned()
                                } else {
                                    failure.code.clone()
                                };
                            attempts.push(
                                attempt_record(CardinalCapsules, &ids, Some(failure), None, budget)
                                    .map_err(planar_failure)?,
                            );
                            return candidate_failure(code, attempts, budget)
                                .map(|r| (r, 0))
                                .map_err(planar_failure);
                        }
                    }
                }
            };
            let method = if attempts.is_empty() {
                RoundStrokeWithCapsuleFallback
            } else {
                CardinalCapsules
            };
            let normalization = std::mem::take(&mut result.topology);
            result.topology.added_error_bound_mm = normalization.added_error_bound_mm;
            attempts.push(
                attempt_record(method, &ids, None, Some(normalization), budget)
                    .map_err(planar_failure)?,
            );
            result.topology.candidate_attempts = attempts;
            let retained = result.retained_bytes()?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}

fn finish_independent_groups(
    batches: Vec<SweptBatch>,
    accuracy: &p::AccuracyPolicy,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    let ring_count = batches
        .iter()
        .try_fold(0usize, |n, b| n.checked_add(b.polygons.rings().count()))
        .ok_or_else(|| error("resource_budget", "Sweep component count overflow"))?;
    reserve_items::<Ring>(ring_count, budget)?;
    let report_count = batches
        .len()
        .checked_add(1)
        .ok_or_else(|| error("resource_budget", "Sweep record count overflow"))?;
    reserve_items::<SweepTopology>(report_count, budget)?;
    let mut rings = Vec::with_capacity(ring_count);
    let mut reports = Vec::with_capacity(report_count);
    let mut inherited: f64 = 0.;
    let mut group_added: f64 = 0.;
    for batch in batches {
        budget.charge(0, batch.polygons.regions.len() as u64)?;
        inherited = inherited.max(batch.polygons.boundary_error_bound_mm);
        group_added = group_added.max(batch.topology.added_error_bound_mm);
        for region in batch.polygons.regions {
            rings.push(region.outer);
            rings.extend(region.holes);
        }
        reports.push(batch.topology);
    }
    // Every full group has qualified, and disjointness was proved using the
    // complete allowed error envelope. Still validate the entire layer strictly.
    let (polygons, mut topology) =
        p::normalize_generated_rings(rings, accuracy, inherited, budget)?;
    let total_added = group_added + topology.added_error_bound_mm;
    // Move report vectors once with exact precharged capacity, avoiding repeated
    // pairwise joins whose dead headers would otherwise accumulate here.
    reports.push(topology);
    macro_rules! collect_records {
        ($field:ident, $ty:ty) => {{
            let count = reports
                .iter()
                .try_fold(0usize, |n, r| n.checked_add(r.$field.len()))
                .ok_or_else(|| error("resource_budget", "Sweep record count overflow"))?;
            reserve_items::<$ty>(count, budget)?;
            let mut out = Vec::with_capacity(count);
            for report in &mut reports {
                out.append(&mut report.$field);
            }
            out
        }};
    }
    topology = SweepTopology {
        added_error_bound_mm: total_added,
        split_contacts: collect_records!(split_contacts, Point),
        vertex_on_segment_contacts: collect_records!(vertex_on_segment_contacts, Point),
        zero_area_cycles: collect_records!(zero_area_cycles, Ring),
        recomposed_walks: collect_records!(recomposed_walks, Vec<Ring>),
        snapped_contacts: collect_records!(snapped_contacts, p::GeneratedSnap),
        orientation_corrections: collect_records!(
            orientation_corrections,
            p::GeneratedOrientationCorrection
        ),
        exact_hole_contact_walks: collect_records!(exact_hole_contact_walks, Ring),
        candidate_attempts: collect_records!(candidate_attempts, p::GeneratedCandidateAttempt),
    };
    Ok(SweptBatch { polygons, topology })
}

/// A complete-path operand tree. Partition descriptors by spatial center, not
/// NativePath identity or wall level: nearby bands then compose before distant
/// fragments accumulate in one large backend operand. The descriptors retain
/// exact slices of the original edges; partitioning never splits/reorders a
/// path or changes its direct/fallback construction.
/// Cleanup-qualified Joined results and capsule NonZero results describe
/// independent filled sets; merge_batches uses binary union, never a raw
/// Positive construction interpreted with NonZero winding.
fn raw_stroke_group(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    capsule_error: f64,
    joined: &JoinedStroke<'_>,
    budget: &mut WorkBudget,
) -> WallResult<RawSweptBatch> {
    budget
        .temporary(|budget| {
            let result = if edges.is_empty() {
                raw_sweep_tree(edges, kernel, q, accuracy, capsule_error, budget)
                    .map_err(planar_failure)?
            } else {
                let mut operands = stroke_path_operands(edges, budget).map_err(planar_failure)?;
                raw_stroke_operand_tree(
                    edges,
                    &mut operands,
                    kernel,
                    q,
                    accuracy,
                    capsule_error,
                    joined,
                    budget,
                )
                .map_err(planar_failure)?
            };
            let retained = result.retained_bytes().map_err(planar_failure)?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}

#[derive(Clone, Copy, Debug)]
struct StrokePathOperand {
    first: usize,
    end: usize,
    bounds: [Point; 2],
    ordinal: usize,
}
impl StrokePathOperand {
    fn center_twice(&self, axis: usize) -> i128 {
        if axis == 0 {
            self.bounds[0].x as i128 + self.bounds[1].x as i128
        } else {
            self.bounds[0].y as i128 + self.bounds[1].y as i128
        }
    }
}

fn stroke_path_operands(
    edges: &[SweepEdge],
    budget: &mut WorkBudget,
) -> WallResult<Vec<StrokePathOperand>> {
    budget.charge(0, edges.len() as u64)?;
    let count = edges
        .iter()
        .enumerate()
        .filter(|(i, edge)| *i == 0 || edges[*i - 1].path != edge.path)
        .count();
    reserve_items::<StrokePathOperand>(count, budget)?;
    let mut operands: Vec<StrokePathOperand> = Vec::with_capacity(count);
    for (i, edge) in edges.iter().enumerate() {
        budget.charge(0, 1)?;
        let bounds = [
            Point {
                x: edge.a.x.min(edge.b.x),
                y: edge.a.y.min(edge.b.y),
            },
            Point {
                x: edge.a.x.max(edge.b.x),
                y: edge.a.y.max(edge.b.y),
            },
        ];
        if i == 0 || edges[i - 1].path != edge.path {
            operands.push(StrokePathOperand {
                first: i,
                end: i + 1,
                bounds,
                ordinal: edge.ordinal,
            });
        } else {
            let operand = operands.last_mut().unwrap();
            operand.end = i + 1;
            operand.bounds = joined_bounds(Some(operand.bounds), Some(bounds)).unwrap();
        }
    }
    Ok(operands)
}

fn partition_stroke_operands(
    operands: &mut [StrokePathOperand],
    budget: &mut WorkBudget,
) -> WallResult<usize> {
    budget.charge(0, operands.len() as u64)?;
    let mut lo = [i128::MAX; 2];
    let mut hi = [i128::MIN; 2];
    for operand in operands.iter() {
        for axis in 0..2 {
            let center = operand.center_twice(axis);
            lo[axis] = lo[axis].min(center);
            hi[axis] = hi[axis].max(center);
        }
    }
    let axis = usize::from(hi[1] - lo[1] > hi[0] - lo[0]);
    let work = (operands.len() as u64)
        .checked_mul((operands.len().max(1).ilog2() as u64 + 1) * 4)
        .ok_or_else(|| error("resource_budget", "Stroke partition work overflow"))?;
    budget.charge(0, work)?;
    let middle = operands.len() / 2;
    // The center is solely a scheduling key, not a geometry or separation
    // predicate. Exact i128 sums avoid rounding; original ordinal breaks ties.
    // A median by complete path count bounds depth by ceil(log2(path_count)).
    operands.select_nth_unstable_by_key(middle, |operand| {
        (
            operand.center_twice(axis),
            operand.center_twice(1 - axis),
            operand.ordinal,
        )
    });
    budget.checkpoint()?;
    Ok(middle)
}

fn raw_stroke_operand_tree(
    edges: &mut [SweepEdge],
    operands: &mut [StrokePathOperand],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    capsule_error: f64,
    joined: &JoinedStroke<'_>,
    budget: &mut WorkBudget,
) -> WallResult<RawSweptBatch> {
    budget
        .temporary(|budget| {
            let result = if operands.len() == 1 {
                let operand = operands[0];
                let edges = &mut edges[operand.first..operand.end];
                match raw_joined_path(edges, joined, accuracy, budget).map_err(planar_failure)? {
                    Some(stroke) => stroke,
                    // None means no numerically certified round construction was
                    // available. This includes an inadmissible closed arena whose
                    // bounded open-chain alternative cannot certify its error.
                    // Actual resource, cancel and backend failures use `?` above.
                    None => raw_sweep_tree(edges, kernel, q, accuracy, capsule_error, budget)
                        .map_err(planar_failure)?,
                }
            } else {
                let middle = partition_stroke_operands(operands, budget).map_err(planar_failure)?;
                let (left, right) = operands.split_at_mut(middle);
                let left = raw_stroke_operand_tree(
                    edges,
                    left,
                    kernel,
                    q,
                    accuracy,
                    capsule_error,
                    joined,
                    budget,
                )
                .map_err(planar_failure)?;
                let right = raw_stroke_operand_tree(
                    edges,
                    right,
                    kernel,
                    q,
                    accuracy,
                    capsule_error,
                    joined,
                    budget,
                )
                .map_err(planar_failure)?;
                merge_batches(left, right, accuracy, budget).map_err(planar_failure)?
            };
            let retained = result.retained_bytes().map_err(planar_failure)?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}

fn raw_joined_path(
    edges: &[SweepEdge],
    joined: &JoinedStroke<'_>,
    accuracy: &p::AccuracyPolicy,
    budget: &mut WorkBudget,
) -> WallResult<Option<RawSweptBatch>> {
    budget
        .temporary(|budget| {
            let Some(first) = edges.first() else {
                return Ok((None, 0));
            };
            let native = joined.paths.get(first.path).ok_or_else(|| {
                planar_failure(error(
                    "wall_path_identity",
                    "Sweep path identity is missing",
                ))
            })?;
            // Check the accepted path's explicit closure before quantization can
            // make two distinct open endpoints coincide. No new closing edge.
            if native.points.len() < 4 || native.points.first() != native.points.last() {
                return Ok((None, 0));
            }
            if edges.len() + 1 != native.points.len() {
                return Err(planar_failure(error(
                    "wall_path_identity",
                    "Direct stroke requires every segment of its path",
                )));
            }
            for (i, edge) in edges.iter().enumerate() {
                budget.charge(0, 1)?;
                if edge.path != first.path || edge.b != edges[(i + 1) % edges.len()].a {
                    return Err(planar_failure(error(
                        "wall_path_order",
                        "Direct stroke lost closed centerline ordering",
                    )));
                }
            }
            let mut remaining = accuracy.clone();
            remaining.max_boundary_error_mm -= joined.input_error_mm;
            if !remaining.max_boundary_error_mm.is_finite()
                || remaining.max_boundary_error_mm < accuracy.quantum_mm / 2f64.sqrt()
            {
                return Ok((None, 0));
            }
            reserve_items::<clipper2_rust::Path64>(1, budget).map_err(planar_failure)?;
            reserve_items::<clipper2_rust::Point64>(edges.len(), budget).map_err(planar_failure)?;
            let input = vec![
                edges
                    .iter()
                    .map(|e| clipper2_rust::Point64::new(e.a.x, e.a.y))
                    .collect(),
            ];
            let Some((paths, construction_error)) = PolygonSet::stroke_joined_round_paths(
                &input,
                joined.radius_ticks,
                joined.arc_tolerance_ticks,
                &remaining,
                budget,
            )?
            else {
                return Ok((None, 0));
            };
            let error_bound_mm = joined.input_error_mm + construction_error;
            if !construction_error.is_finite()
                || construction_error < 0.
                || !error_bound_mm.is_finite()
                || error_bound_mm > accuracy.max_boundary_error_mm
            {
                return Err(planar_failure(error(
                    "numeric_uncertainty",
                    "Joined stroke exceeds its inherited positional allowance",
                )));
            }
            if paths.is_empty() {
                return Err(planar_failure(error(
                    "collapsed_wall_sweep",
                    "Positive-radius closed stroke lost its complete centerline",
                )));
            }
            let bounds = raw_bounds(&paths, budget).map_err(planar_failure)?;
            let result = RawSweptBatch {
                paths,
                error_bound_mm,
                bounds,
            };
            let retained = result.retained_bytes().map_err(planar_failure)?;
            Ok((Some(result), retained))
        })
        .map_err(Into::into)
}

#[derive(Clone, Copy)]
struct SweepGroupingNode {
    bounds: [Point; 2],
    first: usize,
    end: usize,
    children: Option<[usize; 2]>,
}
struct SweepGroupingIndex {
    envelopes: Vec<[Point; 2]>,
    order: Vec<usize>,
    nodes: Vec<SweepGroupingNode>,
}
impl SweepGroupingIndex {
    fn build(&mut self, first: usize, end: usize, budget: &mut WorkBudget) -> WallResult<usize> {
        budget.charge(0, (end - first) as u64)?;
        let mut bounds = self.envelopes[self.order[first]];
        for &edge in &self.order[first + 1..end] {
            bounds = joined_bounds(Some(bounds), Some(self.envelopes[edge])).unwrap();
        }
        if self.nodes.len() == self.nodes.capacity() {
            return Err(error(
                "resource_budget",
                "Sweep grouping tree exceeded reserved capacity",
            ));
        }
        let id = self.nodes.len();
        self.nodes.push(SweepGroupingNode {
            bounds,
            first,
            end,
            children: None,
        });
        if end - first > 16 {
            let axis_y = bounds[1].y as i128 - bounds[0].y as i128
                > bounds[1].x as i128 - bounds[0].x as i128;
            budget.charge(0, (end - first) as u64 * ((end - first).ilog2() as u64 + 1))?;
            let middle = first + (end - first) / 2;
            let envelopes = &self.envelopes;
            self.order[first..end].select_nth_unstable_by_key(middle - first, |&i| {
                let b = envelopes[i];
                (
                    if axis_y {
                        b[0].y as i128 + b[1].y as i128
                    } else {
                        b[0].x as i128 + b[1].x as i128
                    },
                    i,
                )
            });
            let left = self.build(first, middle, budget)?;
            let right = self.build(middle, end, budget)?;
            self.nodes[id].children = Some([left, right]);
        }
        Ok(id)
    }
    fn can_meet(&self, left: usize, right: usize, budget: &mut WorkBudget) -> WallResult<bool> {
        budget.charge(0, 1)?;
        let (a, b) = (self.nodes[left], self.nodes[right]);
        if bounds_separated(Some(a.bounds), Some(b.bounds), 0., 1.) {
            return Ok(false);
        }
        match (a.children, b.children) {
            (None, None) => {
                for &i in &self.order[a.first..a.end] {
                    for &j in &self.order[b.first..b.end] {
                        budget.charge(0, 1)?;
                        if !bounds_separated(
                            Some(self.envelopes[i]),
                            Some(self.envelopes[j]),
                            0.,
                            1.,
                        ) {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
            (Some(children), _) if b.children.is_none() || a.end - a.first >= b.end - b.first => {
                Ok(self.can_meet(children[0], right, budget)?
                    || self.can_meet(children[1], right, budget)?)
            }
            (_, Some(children)) => Ok(self.can_meet(left, children[0], budget)?
                || self.can_meet(left, children[1], budget)?),
            _ => Err(error("sweep_grouping", "Invalid sweep grouping node")),
        }
    }
}
fn sweep_group_root(
    parents: &mut [usize],
    mut i: usize,
    budget: &mut WorkBudget,
) -> WallResult<usize> {
    while parents[i] != i {
        budget.charge(0, 1)?;
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    Ok(i)
}
fn group_sweep_edges(
    edges: &mut [SweepEdge],
    expansion: i64,
    budget: &mut WorkBudget,
) -> WallResult<Vec<std::ops::Range<usize>>> {
    budget
        .temporary(|budget| {
            let result =
                group_sweep_edges_inner(edges, expansion, budget).map_err(planar_failure)?;
            let retained = (result.capacity() as u64)
                .checked_mul(std::mem::size_of::<std::ops::Range<usize>>() as u64)
                .ok_or_else(|| {
                    planar_failure(error("resource_budget", "Sweep group capacity overflow"))
                })?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}
fn group_sweep_edges_inner(
    edges: &mut [SweepEdge],
    expansion: i64,
    budget: &mut WorkBudget,
) -> WallResult<Vec<std::ops::Range<usize>>> {
    use std::ops::Range;
    budget.charge(0, edges.len() as u64)?;
    if expansion < 0 {
        return Err(error(
            "numeric_uncertainty",
            "Negative sweep envelope expansion",
        ));
    }
    let path_count = edges
        .iter()
        .map(|e| e.path)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| error("resource_budget", "Sweep path count overflow"))?;
    if path_count == 1 {
        reserve_items::<Range<usize>>(1, budget)?;
        return Ok(vec![0..edges.len()]);
    }
    if edges.windows(2).any(|e| e[0].path > e[1].path) {
        budget.charge(0, edges.len() as u64 * (edges.len().ilog2() as u64 + 1))?;
        edges.sort_unstable_by_key(|e| (e.path, e.ordinal));
    }
    reserve_items::<Range<usize>>(path_count, budget)?;
    let mut ranges = vec![0..0; path_count];
    for (i, edge) in edges.iter().enumerate() {
        if i == 0 || edges[i - 1].path != edge.path {
            ranges[edge.path].start = i;
        }
        ranges[edge.path].end = i + 1;
    }
    reserve_items::<[Point; 2]>(edges.len(), budget)?;
    reserve_items::<usize>(edges.len(), budget)?;
    // Median splits stop at 16 edges: nontrivial leaves have at least 8.
    // A full binary tree has 2*leaves-1 nodes, including tiny one-leaf paths.
    let node_capacity = ranges
        .iter()
        .try_fold(0usize, |n, r| {
            r.len()
                .div_ceil(8)
                .checked_mul(2)
                .and_then(|m| n.checked_add(m))
        })
        .ok_or_else(|| error("resource_budget", "Sweep tree size overflow"))?;
    reserve_items::<SweepGroupingNode>(node_capacity, budget)?;
    let mut index = SweepGroupingIndex {
        envelopes: Vec::with_capacity(edges.len()),
        order: (0..edges.len()).collect(),
        nodes: Vec::with_capacity(node_capacity),
    };
    for edge in edges.iter() {
        let lo = Point {
            x: edge
                .a
                .x
                .min(edge.b.x)
                .checked_sub(expansion)
                .ok_or_else(|| error("numeric_overflow", "Sweep bounds overflow"))?,
            y: edge
                .a
                .y
                .min(edge.b.y)
                .checked_sub(expansion)
                .ok_or_else(|| error("numeric_overflow", "Sweep bounds overflow"))?,
        };
        let hi = Point {
            x: edge
                .a
                .x
                .max(edge.b.x)
                .checked_add(expansion)
                .ok_or_else(|| error("numeric_overflow", "Sweep bounds overflow"))?,
            y: edge
                .a
                .y
                .max(edge.b.y)
                .checked_add(expansion)
                .ok_or_else(|| error("numeric_overflow", "Sweep bounds overflow"))?,
        };
        index.envelopes.push([lo, hi]);
    }
    reserve_items::<Option<usize>>(path_count, budget)?;
    reserve_items::<usize>(path_count, budget)?;
    let mut roots = vec![None; path_count];
    let mut parents: Vec<_> = (0..path_count).collect();
    for (i, range) in ranges.iter().enumerate() {
        if !range.is_empty() {
            roots[i] = Some(index.build(range.start, range.end, budget)?);
        }
    }
    for i in 0..path_count {
        for j in i + 1..path_count {
            budget.charge(0, 1)?;
            let (Some(a), Some(b)) = (roots[i], roots[j]) else {
                continue;
            };
            let ra = sweep_group_root(&mut parents, i, budget)?;
            let rb = sweep_group_root(&mut parents, j, budget)?;
            if ra != rb && index.can_meet(a, b, budget)? {
                parents[ra.max(rb)] = ra.min(rb);
            }
        }
    }
    for i in 0..path_count {
        parents[i] = sweep_group_root(&mut parents, i, budget)?;
    }
    budget.charge(
        0,
        edges.len() as u64 * (edges.len().max(1).ilog2() as u64 + 1),
    )?;
    edges.sort_unstable_by_key(|e| (parents[e.path], e.ordinal));
    reserve_items::<Range<usize>>(path_count, budget)?;
    let mut output = Vec::with_capacity(path_count);
    for (i, edge) in edges.iter().enumerate() {
        if i == 0 || parents[edges[i - 1].path] != parents[edge.path] {
            output.push(i..i + 1);
        } else {
            output.last_mut().unwrap().end = i + 1;
        }
    }
    Ok(output)
}
fn raw_sweep_tree(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    budget: &mut WorkBudget,
) -> WallResult<RawSweptBatch> {
    budget
        .temporary(|budget| {
            let result = raw_sweep_tree_inner(edges, kernel, q, accuracy, initial_error, budget)
                .map_err(planar_failure)?;
            let retained = result.retained_bytes().map_err(planar_failure)?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}
fn raw_sweep_tree_inner(
    edges: &mut [SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    budget: &mut WorkBudget,
) -> WallResult<RawSweptBatch> {
    if edges.len() <= SWEEP_LEAF_SEGMENTS {
        return raw_sweep_leaf(edges, kernel, q, accuracy, initial_error, budget);
    }
    // Median partition gives bounded tree depth. Ordinals resolve coincident
    // centers deterministically without discarding duplicate source segments.
    let mut lo = [i64::MAX; 2];
    let mut hi = [i64::MIN; 2];
    for e in edges.iter() {
        budget.charge(0, 1)?;
        for (axis, (a, b)) in [(e.a.x, e.b.x), (e.a.y, e.b.y)].into_iter().enumerate() {
            lo[axis] = lo[axis].min(a.min(b));
            hi[axis] = hi[axis].max(a.max(b));
        }
    }
    let axis = usize::from(hi[1] - lo[1] > hi[0] - lo[0]);
    let work = (edges.len() as u64)
        .checked_mul((edges.len().ilog2() as u64 + 1) * 4)
        .ok_or_else(|| error("resource_budget", "Sweep partition work overflow"))?;
    budget.charge(0, work)?;
    let middle = edges.len() / 2;
    let key = |e: &SweepEdge| {
        if axis == 0 {
            (e.a.x + e.b.x, e.ordinal)
        } else {
            (e.a.y + e.b.y, e.ordinal)
        }
    };
    edges.select_nth_unstable_by_key(middle, key);
    budget.checkpoint()?;
    let (left_edges, right_edges) = edges.split_at_mut(middle);
    // Depth first: the node scope keeps both children charged until its
    // actual operand union finishes, then only parent paths survive.
    let left = raw_sweep_tree(left_edges, kernel, q, accuracy, initial_error, budget)?;
    let right = raw_sweep_tree(right_edges, kernel, q, accuracy, initial_error, budget)?;
    merge_batches(left, right, accuracy, budget)
}

fn raw_sweep_leaf(
    edges: &[SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    budget: &mut WorkBudget,
) -> WallResult<RawSweptBatch> {
    let error_bound = checked_union_error(initial_error, accuracy)?;
    let paths = budget.temporary(|budget| {
        reserve_items::<clipper2_rust::Path64>(edges.len(), budget).map_err(planar_failure)?;
        let mut inputs = Vec::with_capacity(edges.len());
        for edge in edges {
            inputs.push(kernel_capsule(edge.a, edge.b, kernel, q, budget).map_err(planar_failure)?);
        }
        let paths = PolygonSet::union_generated_paths(&inputs, accuracy, budget)?;
        let retained = paths_capacity(&paths).map_err(planar_failure)?;
        Ok((paths, retained))
    })?;
    let bounds = raw_bounds(&paths, budget)?;
    Ok(RawSweptBatch {
        paths,
        error_bound_mm: error_bound,
        bounds,
    })
}

// The comparison route keeps one-shot union available to focused tests with
// exactly the production capsule builder and the same final qualification.
#[cfg(test)]
fn sweep_leaf(
    edges: &[SweepEdge],
    kernel: &[Point],
    q: &Quantizer,
    accuracy: &p::AccuracyPolicy,
    initial_error: f64,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    let raw = raw_sweep_leaf(edges, kernel, q, accuracy, initial_error, budget)?;
    finish_raw_batch(raw, accuracy, budget)
}
fn finish_raw_batch(
    raw: RawSweptBatch,
    accuracy: &p::AccuracyPolicy,
    budget: &mut WorkBudget,
) -> WallResult<SweptBatch> {
    let (polygons, topology) = finish_sweep_paths(raw.paths, accuracy, raw.error_bound_mm, budget)?;
    Ok(SweptBatch { polygons, topology })
}
fn merge_batches(
    left: RawSweptBatch,
    right: RawSweptBatch,
    accuracy: &p::AccuracyPolicy,
    budget: &mut WorkBudget,
) -> WallResult<RawSweptBatch> {
    let error_bound = left.error_bound_mm.max(right.error_bound_mm);
    if bounds_separated(left.bounds, right.bounds, error_bound, accuracy.quantum_mm) {
        // Separated complete envelopes cannot overlap or nest: concatenation
        // preserves their independent NonZero domains even with negative cycles.
        let paths = join_vectors(left.paths, right.paths, budget)?;
        let bounds = joined_bounds(left.bounds, right.bounds);
        return Ok(RawSweptBatch {
            paths,
            error_bound_mm: error_bound,
            bounds,
        });
    }
    let error_bound_mm = checked_union_error(error_bound, accuracy)?;
    // IMPORTANT: separate subject and clip winding. Concatenating raw children
    // under one NonZero winding sum could cancel a negative island against a
    // positive sibling. Binary UNION computes inside(left) OR inside(right).
    let paths =
        PolygonSet::union_generated_pair_paths(&left.paths, &right.paths, accuracy, budget)?;
    let bounds = raw_bounds(&paths, budget)?;
    Ok(RawSweptBatch {
        paths,
        error_bound_mm,
        bounds,
    })
}
fn joined_bounds(a: Option<[Point; 2]>, b: Option<[Point; 2]>) -> Option<[Point; 2]> {
    match (a, b) {
        (Some(a), Some(b)) => Some([
            Point {
                x: a[0].x.min(b[0].x),
                y: a[0].y.min(b[0].y),
            },
            Point {
                x: a[1].x.max(b[1].x),
                y: a[1].y.max(b[1].y),
            },
        ]),
        (a, None) | (None, a) => a,
    }
}
fn raw_bounds(
    paths: &clipper2_rust::Paths64,
    budget: &mut WorkBudget,
) -> WallResult<Option<[Point; 2]>> {
    let mut bounds: Option<[Point; 2]> = None;
    for p in paths.iter().flatten() {
        budget.charge(0, 1)?;
        if let Some(b) = &mut bounds {
            b[0].x = b[0].x.min(p.x);
            b[0].y = b[0].y.min(p.y);
            b[1].x = b[1].x.max(p.x);
            b[1].y = b[1].y.max(p.y);
        } else {
            bounds = Some([Point { x: p.x, y: p.y }; 2]);
        }
    }
    Ok(bounds)
}

fn bounds_separated(
    a: Option<[Point; 2]>,
    b: Option<[Point; 2]>,
    error: f64,
    quantum: f64,
) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return true;
    };
    // Separate the complete uncertainty envelopes, not just nominal vertices.
    let padding = (error / quantum).ceil();
    if !padding.is_finite() || padding > 2_000_000_000. {
        return false; // No separation proof; perform the actual union instead.
    }
    let padding = padding as i128;
    a[1].x as i128 + padding < b[0].x as i128 - padding
        || b[1].x as i128 + padding < a[0].x as i128 - padding
        || a[1].y as i128 + padding < b[0].y as i128 - padding
        || b[1].y as i128 + padding < a[0].y as i128 - padding
}
fn finish_sweep_paths(
    paths: clipper2_rust::Paths64,
    accuracy: &p::AccuracyPolicy,
    error_bound: f64,
    budget: &mut WorkBudget,
) -> WallResult<(PolygonSet, SweepTopology)> {
    reserve_items::<Ring>(paths.len(), budget)?;
    let mut rings = Vec::with_capacity(paths.len());
    for path in paths {
        reserve_items::<Point>(path.len(), budget)?;
        rings.push(Ring {
            points: path.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
        });
    }
    p::normalize_generated_rings(rings, accuracy, error_bound, budget).map_err(Into::into)
}

fn join_vectors<T>(left: Vec<T>, right: Vec<T>, budget: &mut WorkBudget) -> WallResult<Vec<T>> {
    if left.is_empty() {
        return Ok(right);
    }
    if right.is_empty() {
        return Ok(left);
    }
    let count = left
        .len()
        .checked_add(right.len())
        .ok_or_else(|| error("resource_budget", "Sweep record count overflow"))?;
    reserve_items::<T>(count, budget)?;
    let mut result = Vec::with_capacity(count);
    result.extend(left);
    result.extend(right);
    Ok(result)
}
fn circle_kernel(
    radius: i64,
    half_steps: usize,
    q: &Quantizer,
    budget: &mut WorkBudget,
) -> WallResult<Vec<Point>> {
    let mut points = Vec::with_capacity(2 * half_steps);
    for i in 0..2 * half_steps {
        budget.charge(0, 1)?;
        let angle = std::f64::consts::PI * i as f64 / half_steps as f64;
        let point = q.point([q.mm(radius) * angle.cos(), q.mm(radius) * angle.sin()])?;
        if points.last() != Some(&point) {
            points.push(point);
        }
    }
    if points.first() == points.last() {
        points.pop();
    }
    if points.len() < 3 {
        return Err(error(
            "collapsed_wall_sweep",
            "Circular kernel cannot be resolved on this grid",
        ));
    }
    Ok(points)
}

fn kernel_capsule(
    a: Point,
    b: Point,
    kernel: &[Point],
    q: &Quantizer,
    budget: &mut WorkBudget,
) -> WallResult<clipper2_rust::Path64> {
    budget
        .temporary(|budget| {
            let result = kernel_capsule_inner(a, b, kernel, q, budget).map_err(planar_failure)?;
            let retained = (result.capacity() as u64)
                .checked_mul(std::mem::size_of::<clipper2_rust::Point64>() as u64)
                .ok_or_else(|| {
                    planar_failure(error("resource_budget", "Capsule output overflow"))
                })?;
            Ok((result, retained))
        })
        .map_err(Into::into)
}

fn kernel_capsule_inner(
    a: Point,
    b: Point,
    kernel: &[Point],
    q: &Quantizer,
    budget: &mut WorkBudget,
) -> WallResult<clipper2_rust::Path64> {
    if a == b {
        return Err(error(
            "collapsed_wall_segment",
            "Quantization collapsed a wall segment",
        ));
    }
    // Convex hull of two exact translations is the Minkowski sum of a segment
    // and this one kernel. Integer predicates and translations invent no
    // extra intersection rounding; no source feature is repaired or deleted.
    let count = kernel.len() as u64 * 2;
    budget.charge(count * 64, count * (count + 1).ilog2() as u64)?;
    let mut points = Vec::with_capacity(kernel.len() * 2);
    for center in [a, b] {
        for offset in kernel {
            budget.charge(0, 1)?;
            let p = Point {
                x: center.x + offset.x,
                y: center.y + offset.y,
            };
            q.check_point(p)?;
            points.push(p);
        }
    }
    points.sort_unstable();
    points.dedup();
    let cross = |a: Point, b: Point, c: Point| {
        (b.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
            - (b.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
    };
    let mut hull: Vec<Point> = Vec::with_capacity(points.len() * 2);
    for point in &points {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], *point) <= 0 {
            hull.pop();
        }
        hull.push(*point);
    }
    let lower = hull.len();
    for point in points.iter().rev().skip(1) {
        while hull.len() > lower && cross(hull[hull.len() - 2], hull[hull.len() - 1], *point) <= 0 {
            hull.pop();
        }
        hull.push(*point);
    }
    hull.pop();
    if hull.len() < 3 {
        return Err(error(
            "collapsed_wall_sweep",
            "Capsule cannot be resolved on this grid",
        ));
    }
    Ok(hull
        .into_iter()
        .map(|p| clipper2_rust::Point64::new(p.x, p.y))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn b() -> WorkBudget {
        WorkBudget::new(&crate::manufacturing::ResourceBudget {
            memory_bytes: 1024 * 1024,
            wall_time_seconds: 5,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap()
    }
    fn rect_mm(x: f64, y: f64, w: f64, h: f64) -> Ring {
        let q = Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        Ring {
            points: [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
                .into_iter()
                .map(|p| q.point(p).unwrap())
                .collect(),
        }
    }
    fn batch_budget(memory_bytes: u64) -> WorkBudget {
        WorkBudget::new(&crate::manufacturing::ResourceBudget {
            memory_bytes,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }
    fn sweep_policy() -> WallPolicy {
        WallPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            count: 1,
            spacing_mm: 0.42,
            order: WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        }
    }
    fn software_path(xy: Vec<[f64; 2]>) -> d::NativePath {
        let length: f64 = xy
            .windows(2)
            .map(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1]))
            .sum();
        d::NativePath {
            id: "explicit-software-sweep".into(),
            object_id: "fixture".into(),
            material_id: "fixture".into(),
            tool: 0,
            role: d::ExtrusionRole::Model,
            stratum: d::Stratum {
                id: "layer:0".into(),
                top_z_mm: 0.2,
                height_mm: 0.2,
            },
            memberships: vec![],
            points: xy
                .into_iter()
                .map(|p| d::PointMm([p[0], p[1], 0.2]))
                .collect(),
            bead: d::DesiredBead {
                width_mm: 0.42,
                height_mm: 0.2,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: length * (0.2 * 0.22 + std::f64::consts::PI * 0.04 / 4.),
        }
    }
    fn segmented_rectangle(width: f64, height: f64, per_side: usize) -> d::NativePath {
        let corners = [
            [0., 0.],
            [width, 0.],
            [width, height],
            [0., height],
            [0., 0.],
        ];
        let mut points = Vec::new();
        for side in corners.windows(2) {
            for i in 0..per_side {
                let t = i as f64 / per_side as f64;
                points.push([
                    side[0][0] + t * (side[1][0] - side[0][0]),
                    side[0][1] + t * (side[1][1] - side[0][1]),
                ]);
            }
        }
        points.push([0., 0.]);
        software_path(points)
    }
    fn software_edges(path: &d::NativePath, q: &Quantizer) -> Vec<SweepEdge> {
        path.points
            .windows(2)
            .enumerate()
            .map(|(ordinal, e)| SweepEdge {
                a: q.point([e[0].0[0], e[0].0[1]]).unwrap(),
                b: q.point([e[1].0[0], e[1].0[1]]).unwrap(),
                ordinal,
                path: 0,
            })
            .collect()
    }

    fn software_path_edges(paths: &[d::NativePath], q: &Quantizer) -> Vec<SweepEdge> {
        let mut result = Vec::new();
        for (path, native) in paths.iter().enumerate() {
            for mut edge in software_edges(native, q) {
                edge.path = path;
                edge.ordinal = result.len();
                result.push(edge);
            }
        }
        result
    }

    fn capsule_fixture_sweep(
        paths: &[d::NativePath],
        policy: &WallPolicy,
        budget: &mut WorkBudget,
    ) -> WallResult<SweptBatch> {
        let q = Quantizer::new(&policy.accuracy)?;
        let mut edges = software_path_edges(paths, &q);
        // All these fixed fixtures use radius .21 / arc tolerance .001: the
        // retained cardinal comparator has exactly 40 integer kernel points.
        let kernel = circle_kernel(q.tick(0.21)?, 20, &q, budget)?;
        sweep_tree(
            &mut edges,
            &kernel,
            &q,
            &policy.accuracy,
            policy.arc_tolerance_mm + q.rounding_bound_mm(),
            None,
            budget,
        )
    }

    // Analytic distance to the *original complete centerlines*, independent of
    // both Clipper coverage constructions. Verify boundaries and interior/void
    // membership outside the declared numerical transition, not merely area.
    fn assert_round_stroke_geometry(
        result: &PolygonSet,
        paths: &[d::NativePath],
        policy: &WallPolicy,
    ) {
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let radius = policy.width_mm / 2.;
        let error = result.boundary_error_bound_mm + 2. * q.rounding_bound_mm() + 1e-9;
        let distance = |xy: [f64; 2]| {
            paths
                .iter()
                .flat_map(|p| p.points.windows(2))
                .map(|edge| {
                    let a = [edge[0].0[0], edge[0].0[1]];
                    let v = [edge[1].0[0] - a[0], edge[1].0[1] - a[1]];
                    let t = (((xy[0] - a[0]) * v[0] + (xy[1] - a[1]) * v[1])
                        / (v[0] * v[0] + v[1] * v[1]))
                        .clamp(0., 1.);
                    (xy[0] - a[0] - t * v[0]).hypot(xy[1] - a[1] - t * v[1])
                })
                .fold(f64::INFINITY, f64::min)
        };
        assert!(!result.regions.is_empty());
        for ring in result.rings() {
            for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                for t in [0., 0.25, 0.5, 0.75] {
                    let xy = [
                        q.mm(a.x) + t * q.mm(b.x - a.x),
                        q.mm(a.y) + t * q.mm(b.y - a.y),
                    ];
                    assert!(
                        (distance(xy) - radius).abs() <= error,
                        "boundary {xy:?}, distance {}, radius {radius}, bound {error}",
                        distance(xy)
                    );
                }
            }
        }
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for point in paths.iter().flat_map(|p| &p.points) {
            for axis in 0..2 {
                lo[axis] = lo[axis].min(point.0[axis] - radius - 0.1);
                hi[axis] = hi[axis].max(point.0[axis] + radius + 0.1);
            }
        }
        for x in 0..=64 {
            for y in 0..=64 {
                let xy = [
                    lo[0] + (hi[0] - lo[0]) * x as f64 / 64.,
                    lo[1] + (hi[1] - lo[1]) * y as f64 / 64.,
                ];
                let d = distance(xy);
                if (d - radius).abs() > error {
                    assert_eq!(
                        result.contains_point(q.point(xy).unwrap()),
                        d < radius,
                        "interior/void {xy:?}, distance {d}, radius {radius}, bound {error}"
                    );
                }
            }
        }
    }

    #[test]
    fn joined_closed_stroke_preserves_nominal_coverage_winding_and_path_identity() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        for reversed in [false, true] {
            let mut path = segmented_rectangle(10., 8., 16);
            for point in &mut path.points {
                point.0[0] += 13.;
                point.0[1] += 7.;
            }
            if reversed {
                path.points.reverse();
            }
            let paths = vec![path];
            let before = serde_json::to_value(&paths).unwrap();
            let joined = JoinedStroke {
                paths: &paths,
                radius_ticks: q.tick(0.21).unwrap(),
                arc_tolerance_ticks: 100.,
                input_error_mm: 0.00002,
            };
            let edges = software_path_edges(&paths, &q);
            let direct = raw_joined_path(
                &edges,
                &joined,
                &policy.accuracy,
                &mut batch_budget(16 * 1024 * 1024),
            )
            .unwrap()
            .expect("ordinary closed rectangle must use Joined/Round");
            assert!(direct.error_bound_mm > joined.input_error_mm);
            let result = sweep(
                &paths,
                &policy,
                joined.input_error_mm,
                &mut batch_budget(16 * 1024 * 1024),
            )
            .unwrap();
            assert_eq!(result.0.regions.len(), 1);
            assert_eq!(result.0.regions[0].holes.len(), 1);
            assert!(result.0.boundary_error_bound_mm <= policy.accuracy.max_boundary_error_mm);
            assert_round_stroke_geometry(&result.0, &paths, &policy);
            let expected_area = 36. * 0.42 + (std::f64::consts::PI - 4.) * 0.21_f64.powi(2);
            assert!((result.0.area_mm2(&policy.accuracy).unwrap() - expected_area).abs() < 0.01);
            let capsules =
                capsule_fixture_sweep(&paths, &policy, &mut batch_budget(128 * 1024 * 1024))
                    .unwrap();
            assert_round_stroke_geometry(&capsules.polygons, &paths, &policy);
            assert_eq!(capsules.polygons.regions.len(), result.0.regions.len());
            assert_eq!(
                capsules.polygons.regions[0].holes.len(),
                result.0.regions[0].holes.len()
            );
            assert_eq!(serde_json::to_value(&paths).unwrap(), before);
        }
    }

    #[test]
    fn joined_and_open_or_near_reversal_fallback_union_complete_filled_paths() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let paths = vec![
            segmented_rectangle(4., 4., 4),
            software_path(vec![[10., 0.], [14., 0.], [10., 0.02], [10., 0.]]),
            software_path(vec![[3.9, 2.], [6., 2.], [6., 5.]]),
        ];
        let before = serde_json::to_value(&paths).unwrap();
        let joined = JoinedStroke {
            paths: &paths,
            radius_ticks: q.tick(0.21).unwrap(),
            arc_tolerance_ticks: 100.,
            input_error_mm: 0.,
        };
        for (id, path) in paths.iter().enumerate() {
            let mut edges = software_edges(path, &q);
            for edge in &mut edges {
                edge.path = id;
            }
            let direct = raw_joined_path(
                &edges,
                &joined,
                &policy.accuracy,
                &mut batch_budget(16 * 1024 * 1024),
            )
            .unwrap();
            assert_eq!(
                direct.is_some(),
                id == 0,
                "path {id}: closed/direct, near reversal/fallback, open/fallback"
            );
        }
        let result = sweep(&paths, &policy, 0., &mut batch_budget(128 * 1024 * 1024)).unwrap();
        assert_round_stroke_geometry(&result.0, &paths, &policy);
        assert!(result.0.contains_point(q.point([4., 2.]).unwrap()));
        assert!(result.0.contains_point(q.point([12., 0.01]).unwrap()));
        assert!(!result.0.contains_point(q.point([2., 2.]).unwrap()));
        // Joined on the open L would add exactly this unwanted diagonal.
        assert!(!result.0.contains_point(q.point([4.95, 3.5]).unwrap()));
        assert_eq!(serde_json::to_value(&paths).unwrap(), before);
    }

    #[test]
    fn joined_tangent_closed_bands_keep_apertures_and_thin_loop_fill_is_explicit_coverage() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let first = segmented_rectangle(4., 4., 4);
        let mut second = first.clone();
        for point in &mut second.points {
            point.0[0] += 4.;
            point.0[1] += 4.;
        }
        second.points.reverse();
        let paths = vec![first, second];
        let before = serde_json::to_value(&paths).unwrap();
        let result = sweep(&paths, &policy, 0., &mut batch_budget(32 * 1024 * 1024)).unwrap();
        assert_eq!(result.0.regions.len(), 1);
        assert_eq!(result.0.regions[0].holes.len(), 2);
        assert_round_stroke_geometry(&result.0, &paths, &policy);
        assert!(!result.0.contains_point(q.point([2., 2.]).unwrap()));
        assert!(!result.0.contains_point(q.point([6., 6.]).unwrap()));
        assert!(result.0.contains_point(q.point([4., 4.]).unwrap()));
        assert_eq!(serde_json::to_value(&paths).unwrap(), before);

        // A loop narrower than one bead has no uncovered center. Positive
        // cleanup must remove its inverted construction cycle, not turn that
        // cycle into an artificial hole. This is nominal footprint only; a
        // protected source opening still faces the existing downstream gates.
        let thin = vec![segmented_rectangle(0.30, 4., 4)];
        let before = serde_json::to_value(&thin).unwrap();
        let result = sweep(&thin, &policy, 0., &mut batch_budget(32 * 1024 * 1024)).unwrap();
        assert_eq!(result.0.regions.len(), 1);
        assert!(result.0.regions[0].holes.is_empty());
        assert_round_stroke_geometry(&result.0, &thin, &policy);
        assert!(result.0.contains_point(q.point([0.15, 2.]).unwrap()));
        assert_eq!(serde_json::to_value(&thin).unwrap(), before);
    }

    #[test]
    fn joined_candidate_failure_is_not_converted_to_capsule_success() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let paths = vec![segmented_rectangle(4., 4., 1)];
        let joined = JoinedStroke {
            paths: &paths,
            radius_ticks: q.tick(0.21).unwrap(),
            arc_tolerance_ticks: 100.,
            input_error_mm: 0.,
        };
        let edges = software_path_edges(&paths, &q);
        let mut cancelled = batch_budget(16 * 1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            raw_joined_path(&edges, &joined, &policy.accuracy, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert_eq!(
            raw_joined_path(
                &edges[..edges.len() - 1],
                &joined,
                &policy.accuracy,
                &mut batch_budget(16 * 1024 * 1024)
            )
            .unwrap_err()
            .code,
            "wall_path_identity"
        );
        assert_eq!(
            sweep(
                &paths,
                &policy,
                policy.accuracy.max_boundary_error_mm,
                &mut batch_budget(16 * 1024 * 1024)
            )
            .unwrap_err()
            .code,
            "numeric_uncertainty"
        );
    }

    #[test]
    fn complete_group_candidates_keep_exact_ids_and_separate_group_records() {
        use p::GeneratedCandidateMethod::RoundStrokeWithCapsuleFallback;
        let policy = sweep_policy();
        let mut outer = segmented_rectangle(20., 20., 2);
        outer.id = "outer-frame".into();
        let mut nested = segmented_rectangle(4., 4., 2);
        nested.id = "inner-independent-band".into();
        for point in &mut nested.points {
            point.0[0] += 8.;
            point.0[1] += 8.;
        }
        let mut neighbour = segmented_rectangle(20.42, 20.42, 2);
        neighbour.id = "interacting-outer-band".into();
        for point in &mut neighbour.points {
            point.0[0] -= 0.21;
            point.0[1] -= 0.21;
        }
        let paths = vec![outer, nested, neighbour];
        let before = serde_json::to_value(&paths).unwrap();
        let (polygons, report) =
            sweep(&paths, &policy, 0., &mut batch_budget(128 * 1024 * 1024)).unwrap();
        assert_round_stroke_geometry(&polygons, &paths, &policy);
        assert_eq!(report.candidate_attempts.len(), 2);
        assert_eq!(
            report.candidate_attempts[0].path_ids,
            ["outer-frame", "interacting-outer-band"]
        );
        assert_eq!(
            report.candidate_attempts[1].path_ids,
            ["inner-independent-band"]
        );
        for attempt in &report.candidate_attempts {
            assert_eq!(attempt.method, RoundStrokeWithCapsuleFallback);
            assert!(attempt.failure.is_none());
            assert!(attempt.normalization.is_some());
            assert!(
                attempt
                    .normalization
                    .as_ref()
                    .unwrap()
                    .candidate_attempts
                    .is_empty()
            );
        }
        let child_max = report
            .candidate_attempts
            .iter()
            .map(|a| a.normalization.as_ref().unwrap().added_error_bound_mm)
            .fold(0., f64::max);
        // The final layer is already strict and introduces no new corrections.
        assert_eq!(report.added_error_bound_mm, child_max);
        assert_eq!(serde_json::to_value(&paths).unwrap(), before);
        assert!(
            report.retained_bytes().unwrap()
                > report
                    .candidate_attempts
                    .iter()
                    .map(|a| a.retained_bytes().unwrap())
                    .sum::<u64>()
        );
    }

    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/fslicer/walls/coverage-regression.rs"));

    #[test]
    fn complete_group_candidates_refuse_a_real_pinched_aperture_twice() {
        // An open almost-rectangular loop: its two round endpoint caps are
        // exactly tangent at (0,0). The enclosed empty region touches exterior
        // there. A connected closed square gives the primary a real round-stroke
        // operand as well; neither construction may fill or discard the pinch.
        let policy = sweep_policy();
        let mut open = software_path(vec![
            [-0.21, 0.],
            [-4., 0.],
            [-4., -4.],
            [4., -4.],
            [4., 0.],
            [0.21, 0.],
        ]);
        open.id = "pinched-open-loop".into();
        let mut closed = software_path(vec![
            [-5., -1.],
            [-3., -1.],
            [-3., 1.],
            [-5., 1.],
            [-5., -1.],
        ]);
        closed.id = "connected-closed-loop".into();
        let paths = vec![open, closed];
        let before = serde_json::to_value(&paths).unwrap();
        let failure = sweep(&paths, &policy, 0., &mut batch_budget(128 * 1024 * 1024)).unwrap_err();
        assert_eq!(failure.code, "sweep_candidates_failed", "{failure:?}");
        let report: serde_json::Value = serde_json::from_str(&failure.message).unwrap();
        let attempts = report["candidate_attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0]["method"], "round_stroke_with_capsule_fallback");
        assert_eq!(attempts[1]["method"], "cardinal_capsules");
        for attempt in attempts {
            assert_eq!(
                attempt["path_ids"],
                serde_json::json!(["pinched-open-loop", "connected-closed-loop",])
            );
            assert!(retryable_group_topology(
                attempt["failure"]["code"].as_str().unwrap()
            ));
            assert!(!attempt["failure"]["message"].as_str().unwrap().is_empty());
            assert!(attempt["normalization"].is_null());
        }
        assert_eq!(serde_json::to_value(&paths).unwrap(), before);
    }

    #[test]
    fn complete_group_resource_and_cancellation_never_enter_an_alternative() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let mut path = segmented_rectangle(4., 4., 1);
        path.id = "bounded-square".into();
        let paths = vec![path];
        let joined = JoinedStroke {
            paths: &paths,
            radius_ticks: q.tick(0.21).unwrap(),
            arc_tolerance_ticks: 100.,
            input_error_mm: 0.,
        };
        let initial = policy.arc_tolerance_mm + q.rounding_bound_mm();
        let kernel = circle_kernel(
            q.tick(0.21).unwrap(),
            20,
            &q,
            &mut batch_budget(1024 * 1024),
        )
        .unwrap();
        let mut cancelled = batch_budget(16 * 1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            qualify_complete_group(
                &mut software_path_edges(&paths, &q),
                &kernel,
                &q,
                &policy.accuracy,
                initial,
                &joined,
                &mut cancelled,
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
        for code in [
            "resource_budget",
            "cancelled",
            "numeric_uncertainty",
            "coordinate_range",
            "polygon_backend",
            "wall_path_identity",
            "collapsed_wall_sweep",
        ] {
            assert!(!retryable_group_topology(code), "{code}");
        }
    }

    #[test]
    fn complete_path_grouping_matches_exhaustive_boxes_with_nesting_contacts_and_long_edges() {
        let pt = |x, y| Point { x, y };
        let paths = [
            vec![pt(0, 0), pt(100, 0), pt(100, 100), pt(0, 100), pt(0, 0)],
            vec![pt(40, 40), pt(60, 40), pt(60, 60), pt(40, 60), pt(40, 40)],
            vec![pt(-10, -10), pt(0, -10), pt(0, 0), pt(-10, 0), pt(-10, -10)],
            vec![pt(1000, -10), pt(1000, 110)],
            vec![pt(1004, 20), pt(1010, 20)],
            vec![pt(-30, 50), pt(10, 50)],
        ];
        let mut original = Vec::new();
        for (path, points) in paths.iter().enumerate() {
            for e in points.windows(2) {
                original.push(SweepEdge {
                    a: e[0],
                    b: e[1],
                    path,
                    ordinal: original.len(),
                });
            }
        }
        for expansion in [0, 2] {
            let mut edges = original.clone();
            edges.reverse(); // Grouping must preserve arbitrary input ordering.
            let groups =
                group_sweep_edges(&mut edges, expansion, &mut batch_budget(1024 * 1024)).unwrap();
            let mut actual = vec![usize::MAX; paths.len()];
            for (group, range) in groups.iter().enumerate() {
                for edge in &edges[range.clone()] {
                    actual[edge.path] = group;
                }
            }
            // Independent exhaustive rectangle test and transitive closure;
            // checks that the hierarchy cannot miss a possible capsule contact.
            let mut connected = vec![vec![false; paths.len()]; paths.len()];
            for i in 0..paths.len() {
                connected[i][i] = true;
                for j in i + 1..paths.len() {
                    let meets = paths[i].windows(2).any(|a| {
                        paths[j].windows(2).any(|b| {
                            a[0].x.min(a[1].x) - expansion <= b[0].x.max(b[1].x) + expansion
                                && b[0].x.min(b[1].x) - expansion <= a[0].x.max(a[1].x) + expansion
                                && a[0].y.min(a[1].y) - expansion <= b[0].y.max(b[1].y) + expansion
                                && b[0].y.min(b[1].y) - expansion <= a[0].y.max(a[1].y) + expansion
                        })
                    });
                    connected[i][j] = meets;
                    connected[j][i] = meets;
                }
            }
            for k in 0..paths.len() {
                for i in 0..paths.len() {
                    for j in 0..paths.len() {
                        let via = connected[i][k] && connected[k][j];
                        connected[i][j] |= via;
                    }
                }
            }
            for i in 0..paths.len() {
                for j in 0..paths.len() {
                    assert_eq!(
                        actual[i] == actual[j],
                        connected[i][j],
                        "paths {i}/{j}, expansion {expansion}"
                    );
                }
            }
            assert_ne!(
                actual[0], actual[1],
                "Nested boxes do not imply intersecting bands"
            );
            assert_eq!(actual[0], actual[2], "Endpoint contact must join groups");
            assert_eq!(
                actual[0], actual[5],
                "Long crossing segment must join groups"
            );
            assert_eq!(
                actual[3] == actual[4],
                expansion == 2,
                "Uncertainty closes the nominal gap"
            );
            edges.sort_by_key(|e| e.ordinal);
            assert_eq!(
                edges
                    .iter()
                    .map(|e| (e.a, e.b, e.path, e.ordinal))
                    .collect::<Vec<_>>(),
                original
                    .iter()
                    .map(|e| (e.a, e.b, e.path, e.ordinal))
                    .collect::<Vec<_>>()
            );
        }
        let mut cancelled = batch_budget(1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            group_sweep_edges(&mut original.clone(), 2, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn independent_nested_bands_match_one_shot_without_losing_holes_or_winding() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let outer = segmented_rectangle(20., 20., 16);
        let shifted = |width, height, dx, dy| {
            let mut p = segmented_rectangle(width, height, 16);
            for point in &mut p.points {
                point.0[0] += dx;
                point.0[1] += dy;
            }
            p
        };
        let paths = vec![outer, shifted(4., 4., 8., 8.), shifted(2., 2., 3., 3.)];
        let original = serde_json::to_value(&paths).unwrap();
        let result = sweep(&paths, &policy, 0., &mut batch_budget(128 * 1024 * 1024)).unwrap();
        let edges = software_path_edges(&paths, &q);
        let mut work = batch_budget(512 * 1024 * 1024);
        let kernel = circle_kernel(q.tick(0.21).unwrap(), 20, &q, &mut work).unwrap();
        let initial = policy.arc_tolerance_mm + q.rounding_bound_mm();
        let one_shot =
            sweep_leaf(&edges, &kernel, &q, &policy.accuracy, initial, &mut work).unwrap();
        let capsules =
            capsule_fixture_sweep(&paths, &policy, &mut batch_budget(128 * 1024 * 1024)).unwrap();
        assert_eq!(capsules.polygons.regions, one_shot.polygons.regions);
        assert_round_stroke_geometry(&result.0, &paths, &policy);
        assert_round_stroke_geometry(&one_shot.polygons, &paths, &policy);
        assert_eq!(result.0.regions.len(), 3);
        assert_eq!(
            result
                .0
                .regions
                .iter()
                .map(|r| r.holes.len())
                .sum::<usize>(),
            3
        );
        for p in [[10., 10.], [4., 4.], [15., 15.]] {
            assert!(!result.0.contains_point(q.point(p).unwrap()));
        }
        for p in [[0., 10.], [8., 10.], [3., 4.]] {
            assert!(result.0.contains_point(q.point(p).unwrap()));
        }
        assert_eq!(serde_json::to_value(&paths).unwrap(), original);
        assert!(result.0.boundary_error_bound_mm <= policy.accuracy.max_boundary_error_mm);
    }

    #[test]
    fn dense_independent_aperture_bands_fit_fixed_128_mib_with_every_opening_retained() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let mut paths = vec![segmented_rectangle(40., 40., 256)];
        let mut centers = Vec::new();
        for row in 0..4 {
            for col in 0..4 {
                let (cx, cy) = (5. + col as f64 * 10., 5. + row as f64 * 10.);
                centers.push((cx, cy));
                let mut points = (0..512)
                    .map(|i| {
                        let angle = std::f64::consts::TAU * i as f64 / 512.;
                        [cx + 2. * angle.cos(), cy + 2. * angle.sin()]
                    })
                    .collect::<Vec<_>>();
                points.push(points[0]);
                paths.push(software_path(points));
            }
        }
        let before = serde_json::to_value(&paths).unwrap();
        let result = sweep(&paths, &policy, 0., &mut batch_budget(128 * 1024 * 1024)).unwrap();
        assert_eq!(result.0.regions.len(), 17);
        assert_eq!(
            result
                .0
                .regions
                .iter()
                .map(|r| r.holes.len())
                .sum::<usize>(),
            17
        );
        let bound = result.0.boundary_error_bound_mm
            + 2. * (1. - (std::f64::consts::PI / 512.).cos())
            + q.rounding_bound_mm();
        assert!(bound < 0.005);
        for (cx, cy) in centers {
            assert!(!result.0.contains_point(q.point([cx, cy]).unwrap()));
            for i in 0..128 {
                let a = std::f64::consts::TAU * i as f64 / 128.;
                let at = |r: f64| q.point([cx + r * a.cos(), cy + r * a.sin()]).unwrap();
                assert!(result.0.contains_point(at(2.)));
                assert!(!result.0.contains_point(at(2. - 0.21 - 2. * bound)));
                assert!(!result.0.contains_point(at(2. + 0.21 + 2. * bound)));
            }
        }
        assert_eq!(serde_json::to_value(&paths).unwrap(), before);
    }

    #[test]
    fn spatial_batches_match_one_shot_integer_loop_and_preserve_every_segment() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let path = segmented_rectangle(16., 8., 32);
        let original = serde_json::to_value(&path).unwrap();
        let edges = software_edges(&path, &q);
        assert_eq!(edges.len(), 128);
        let mut work = batch_budget(512 * 1024 * 1024);
        let kernel = circle_kernel(q.tick(0.21).unwrap(), 20, &q, &mut work).unwrap();
        let initial = policy.arc_tolerance_mm + q.rounding_bound_mm();
        // A single union of the exact same integer capsules is the comparator,
        // not captured slicer output or a substituted implementation.
        let one_shot =
            sweep_leaf(&edges, &kernel, &q, &policy.accuracy, initial, &mut work).unwrap();
        let mut reordered = edges.clone();
        let batched = sweep_tree(
            &mut reordered,
            &kernel,
            &q,
            &policy.accuracy,
            initial,
            None,
            &mut work,
        )
        .unwrap();
        reordered.sort_by_key(|e| e.ordinal);
        assert_eq!(
            reordered
                .iter()
                .map(|e| (e.a, e.b, e.ordinal))
                .collect::<Vec<_>>(),
            edges
                .iter()
                .map(|e| (e.a, e.b, e.ordinal))
                .collect::<Vec<_>>()
        );
        assert_eq!(batched.polygons.regions, one_shot.polygons.regions);
        assert_eq!(batched.polygons.regions.len(), 1);
        assert_eq!(batched.polygons.regions[0].holes.len(), 1);
        let expected_area = 48. * 0.42 + (std::f64::consts::PI - 4.) * 0.21_f64.powi(2);
        assert!(
            (batched.polygons.area_mm2(&policy.accuracy).unwrap() - expected_area).abs() < 0.01
        );
        assert!(
            batched.polygons.boundary_error_bound_mm >= initial + 4. * policy.accuracy.quantum_mm
        );
        assert!(batched.polygons.boundary_error_bound_mm <= policy.accuracy.max_boundary_error_mm);
        let public = sweep(
            std::slice::from_ref(&path),
            &policy,
            0.,
            &mut batch_budget(512 * 1024 * 1024),
        )
        .unwrap();
        assert_round_stroke_geometry(&public.0, std::slice::from_ref(&path), &policy);
        assert_round_stroke_geometry(&one_shot.polygons, std::slice::from_ref(&path), &policy);
        assert_eq!(public.0.regions.len(), 1);
        assert_eq!(public.0.regions[0].holes.len(), 1);
        assert_eq!(serde_json::to_value(&path).unwrap(), original);
    }

    #[test]
    fn dense_segmented_ring_sweeps_keep_independent_radial_bounds() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let n = 2048;
        let radius = 10.;
        let mut points: Vec<_> = (0..n)
            .map(|i| {
                let a = std::f64::consts::TAU * i as f64 / n as f64;
                [radius * a.cos(), radius * a.sin()]
            })
            .collect();
        points.push(points[0]);
        let path = software_path(points);
        let original_points = path.points.clone();
        let output = sweep(
            std::slice::from_ref(&path),
            &policy,
            0.,
            &mut batch_budget(128 * 1024 * 1024),
        )
        .unwrap();
        assert_eq!(path.points, original_points);
        assert_eq!(output.0.regions.len(), 1);
        assert_eq!(output.0.regions[0].holes.len(), 1);
        assert!(!output.0.contains_point(q.point([0., 0.]).unwrap()));
        let centerline_error =
            radius * (1. - (std::f64::consts::PI / n as f64).cos()) + q.rounding_bound_mm();
        let bound = output.0.boundary_error_bound_mm + centerline_error;
        assert!(bound < 0.005);
        for (ring, expected_radius) in [
            (&output.0.regions[0].outer, radius + 0.21),
            (&output.0.regions[0].holes[0], radius - 0.21),
        ] {
            for p in &ring.points {
                let actual = q.mm(p.x).hypot(q.mm(p.y));
                assert!(
                    (actual - expected_radius).abs() <= bound,
                    "{actual} versus {expected_radius}, bound {bound}"
                );
            }
        }
        // Check the whole aperture around the ring, not just its area or box.
        for i in 0..1024 {
            let a = std::f64::consts::TAU * i as f64 / 1024.;
            let at = |r: f64| q.point([r * a.cos(), r * a.sin()]).unwrap();
            assert!(output.0.contains_point(at(radius)));
            assert!(!output.0.contains_point(at(radius - 0.21 - 2. * bound)));
            assert!(!output.0.contains_point(at(radius + 0.21 + 2. * bound)));
        }
        let expected = 4. * std::f64::consts::PI * radius * 0.21;
        let area_bound =
            4. * std::f64::consts::PI * radius * bound + 2. * std::f64::consts::PI * bound.powi(2);
        assert!((output.0.area_mm2(&policy.accuracy).unwrap() - expected).abs() <= area_bound);
    }

    #[test]
    fn batched_narrow_opening_stays_empty_and_failures_never_return_partial_coverage() {
        let mut policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let path = segmented_rectangle(0.52, 10., 32);
        let result = sweep(
            std::slice::from_ref(&path),
            &policy,
            0.,
            &mut batch_budget(512 * 1024 * 1024),
        )
        .unwrap();
        assert_eq!(result.0.regions[0].holes.len(), 1);
        for i in 1..10 {
            for x in [0.22, 0.26, 0.30] {
                assert!(!result.0.contains_point(q.point([x, i as f64]).unwrap()));
            }
            assert!(result.0.contains_point(q.point([0.1, i as f64]).unwrap()));
            assert!(result.0.contains_point(q.point([0.42, i as f64]).unwrap()));
        }
        let mut cancelled = batch_budget(128 * 1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            sweep(std::slice::from_ref(&path), &policy, 0., &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        let rectangle = segmented_rectangle(16., 8., 32);
        policy.accuracy.max_boundary_error_mm =
            policy.arc_tolerance_mm + q.rounding_bound_mm() + 2.5 * policy.accuracy.quantum_mm;
        assert_eq!(
            // This allowance permits one union but not the capsule tree's
            // accumulated unions. Keep that exact fallback refusal proof; the
            // direct lane has its own inherited-error exhaustion test above.
            capsule_fixture_sweep(&[rectangle], &policy, &mut batch_budget(512 * 1024 * 1024))
                .unwrap_err()
                .code,
            "numeric_uncertainty"
        );
        policy.accuracy = p::AccuracyPolicy::default();
        let mut degenerate = path;
        degenerate.points[60] = degenerate.points[59];
        assert_eq!(
            sweep(
                &[degenerate],
                &policy,
                0.,
                &mut batch_budget(512 * 1024 * 1024)
            )
            .unwrap_err()
            .code,
            "collapsed_wall_segment"
        );
    }

    #[test]
    fn disjoint_raw_batches_preserve_bounds_max_error_and_root_correction() {
        let accuracy = p::AccuracyPolicy::default();
        let mut work = batch_budget(16 * 1024 * 1024);
        let mut negative = rect_mm(1., 0., 0.01, 0.01);
        negative.points.reverse();
        let original_negative = negative.clone();
        let left = software_raw_batch(vec![rect_mm(0., 0., 0.01, 0.01)], 0.001, &mut work);
        let right = software_raw_batch(vec![negative], 0.002, &mut work);
        let expected_bounds = joined_bounds(left.bounds, right.bounds);
        let expected = left.error_bound_mm.max(right.error_bound_mm);
        let mut expected_paths = left.paths.clone();
        expected_paths.extend(right.paths.clone());
        let merged = merge_batches(left, right, &accuracy, &mut work).unwrap();
        assert_eq!(
            merged.paths, expected_paths,
            "Disjoint raw walks stay exact"
        );
        assert_eq!(merged.bounds, expected_bounds);
        assert_eq!(
            merged.error_bound_mm, expected,
            "Separated envelopes need no extra Boolean"
        );
        let merged = finish_raw_batch(merged, &accuracy, &mut work).unwrap();
        assert_eq!(merged.polygons.boundary_error_bound_mm, expected);
        assert_eq!(merged.topology.added_error_bound_mm, 0.);
        // Only the final normalization corrects this isolated CW filled set;
        // its real record and original walk escape with the polygon product.
        assert_eq!(merged.topology.orientation_corrections.len(), 1);
        let correction = &merged.topology.orientation_corrections[0];
        assert_eq!(correction.original, original_negative);
        assert_eq!(correction.boundary_displacement_mm, 0.);
        assert_eq!(correction.nonzero_filled_area_change_mm2, 0.);
        assert_eq!(merged.polygons.regions.len(), 2);
        assert!(merged.polygons.contains_point(Point { x: 500, y: 500 }));
        assert!(merged.polygons.contains_point(Point { x: 100500, y: 500 }));
        assert!(!merged.polygons.contains_point(Point { x: 50000, y: 500 }));
    }

    fn software_raw_batch(
        rings: Vec<Ring>,
        error_bound_mm: f64,
        budget: &mut WorkBudget,
    ) -> RawSweptBatch {
        reserve_items::<clipper2_rust::Path64>(rings.len(), budget).unwrap();
        let mut paths = Vec::with_capacity(rings.len());
        for ring in rings {
            reserve_items::<clipper2_rust::Point64>(ring.points.len(), budget).unwrap();
            paths.push(
                ring.points
                    .into_iter()
                    .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                    .collect(),
            );
        }
        let bounds = raw_bounds(&paths, budget).unwrap();
        RawSweptBatch {
            paths,
            error_bound_mm,
            bounds,
        }
    }

    #[test]
    fn raw_batch_touching_hole_can_be_filled_by_sibling_before_final_qualification() {
        let accuracy = p::AccuracyPolicy::default();
        let q = Quantizer::new(&accuracy).unwrap();
        let mut touching_hole = rect_mm(0., 0.4, 0.4, 0.2);
        touching_hole.points.reverse();
        let intermediate = vec![rect_mm(0., 0., 1., 1.), touching_hole];
        // This is an explicit software intermediate, not accepted source
        // topology. Both source validation and final normalization still refuse
        // its shared edge when no later union fills the contact.
        assert_eq!(
            PolygonSet::from_rings(intermediate.clone(), &accuracy, &mut b())
                .unwrap_err()
                .code,
            "touching_contours"
        );
        let mut unresolved_work = batch_budget(16 * 1024 * 1024);
        let unresolved = software_raw_batch(intermediate.clone(), 0.001, &mut unresolved_work);
        assert_eq!(
            finish_raw_batch(unresolved, &accuracy, &mut unresolved_work)
                .unwrap_err()
                .code,
            "touching_contours"
        );

        let mut work = batch_budget(16 * 1024 * 1024);
        let left = software_raw_batch(intermediate, 0.001, &mut work);
        let right = software_raw_batch(vec![rect_mm(-0.1, 0.3, 0.6, 0.4)], 0.002, &mut work);
        let merged = merge_batches(left, right, &accuracy, &mut work).unwrap();
        let expected_error = 0.002 + 2. * accuracy.quantum_mm;
        assert_eq!(merged.error_bound_mm, expected_error);
        let result = finish_raw_batch(merged, &accuracy, &mut work).unwrap();
        assert_eq!(result.polygons.regions.len(), 1);
        assert!(result.polygons.regions[0].holes.is_empty());
        assert!((result.polygons.area_mm2(&accuracy).unwrap() - 1.04).abs() < 1e-12);
        for xy in [[0.2, 0.5], [-0.05, 0.5], [0.9, 0.9]] {
            assert!(result.polygons.contains_point(q.point(xy).unwrap()));
        }
        assert!(
            !result
                .polygons
                .contains_point(q.point([-0.11, 0.5]).unwrap())
        );
        assert_eq!(result.polygons.boundary_error_bound_mm, expected_error);
        assert_eq!(result.topology.added_error_bound_mm, 0.);
    }

    #[test]
    fn raw_batch_binary_union_keeps_opposite_winding_fill_and_real_child_holes() {
        let accuracy = p::AccuracyPolicy::default();
        let q = Quantizer::new(&accuracy).unwrap();
        let mut work = batch_budget(16 * 1024 * 1024);
        let square = rect_mm(0., 0., 1., 1.);
        let mut negative = square.clone();
        negative.points.reverse();
        let left = software_raw_batch(vec![negative], 0.001, &mut work);
        let right = software_raw_batch(vec![square], 0.002, &mut work);
        // Same software operands under a single winding sum cancel. The
        // production merge must instead retain their independently filled sets.
        let mut concatenated = left.paths.clone();
        concatenated.extend(right.paths.clone());
        assert!(
            PolygonSet::union_generated_paths(&concatenated, &accuracy, &mut b())
                .unwrap()
                .is_empty()
        );
        let merged = merge_batches(left, right, &accuracy, &mut work).unwrap();
        let result = finish_raw_batch(merged, &accuracy, &mut work).unwrap();
        assert_eq!(result.polygons.regions.len(), 1);
        assert!(result.polygons.regions[0].holes.is_empty());
        assert!((result.polygons.area_mm2(&accuracy).unwrap() - 1.).abs() < 1e-12);
        assert!(result.polygons.contains_point(q.point([0.5, 0.5]).unwrap()));
        assert_eq!(
            result.polygons.boundary_error_bound_mm,
            0.002 + 2. * accuracy.quantum_mm
        );

        let mut hole = rect_mm(0.3, 0.3, 0.4, 0.4);
        hole.points.reverse();
        let left = software_raw_batch(vec![rect_mm(0., 0., 1., 1.), hole], 0.001, &mut work);
        let right = software_raw_batch(vec![rect_mm(0.45, 0., 0.1, 1.)], 0.002, &mut work);
        let merged = merge_batches(left, right, &accuracy, &mut work).unwrap();
        let result = finish_raw_batch(merged, &accuracy, &mut work).unwrap();
        assert_eq!(result.polygons.regions.len(), 1);
        assert_eq!(result.polygons.regions[0].holes.len(), 2);
        assert!((result.polygons.area_mm2(&accuracy).unwrap() - 0.88).abs() < 1e-12);
        assert!(result.polygons.contains_point(q.point([0.5, 0.5]).unwrap()));
        assert!(
            !result
                .polygons
                .contains_point(q.point([0.35, 0.5]).unwrap())
        );
        assert!(
            !result
                .polygons
                .contains_point(q.point([0.65, 0.5]).unwrap())
        );
        assert_eq!(
            result.polygons.boundary_error_bound_mm,
            0.002 + 2. * accuracy.quantum_mm
        );
    }

    #[test]
    fn repeated_sweeps_keep_outputs_but_release_capsule_and_conversion_scratch() {
        let policy = WallPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            count: 1,
            spacing_mm: 0.42,
            order: WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        };
        let path = d::NativePath {
            id: "software-sweep".into(),
            object_id: "fixture".into(),
            material_id: "fixture".into(),
            tool: 0,
            role: d::ExtrusionRole::Model,
            stratum: d::Stratum {
                id: "layer:0".into(),
                top_z_mm: 0.2,
                height_mm: 0.2,
            },
            memberships: vec![],
            points: vec![
                d::PointMm([0., 0., 0.2]),
                d::PointMm([10., 0., 0.2]),
                d::PointMm([10., 10., 0.2]),
                d::PointMm([0., 10., 0.2]),
                d::PointMm([0., 0., 0.2]),
            ],
            bead: d::DesiredBead {
                width_mm: 0.42,
                height_mm: 0.2,
                cross_section: d::CrossSection::RoundedRectangle,
            },
            desired_volume_mm3: 40. * (0.2 * 0.22 + std::f64::consts::PI * 0.04 / 4.),
        };
        let mut work = WorkBudget::new(&crate::manufacturing::ResourceBudget {
            memory_bytes: 8 * 1024 * 1024,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap();
        let mut retained = Vec::new();
        for _ in 0..128 {
            let output = sweep(std::slice::from_ref(&path), &policy, 0., &mut work).unwrap();
            assert!(output.0.contains_point(Point { x: 0, y: 500000 }));
            assert!(!output.0.contains_point(Point {
                x: 500000,
                y: 500000
            }));
            let expected = 40. * 0.42 + (std::f64::consts::PI - 4.) * 0.21_f64.powi(2);
            assert!((output.0.area_mm2(&policy.accuracy).unwrap() - expected).abs() < 0.05);
            retained.push(output);
        }
        // All 128 real output polygons remain live. More than half the original
        // allowance remains available, rather than accumulating dead capsules.
        work.charge(4 * 1024 * 1024, 0).unwrap();
        assert_eq!(retained.len(), 128);
    }
    #[test]
    fn excess_region_checks_interior_of_a_filled_hole_and_accepts_a_thin_strip() {
        let policy = p::AccuracyPolicy::default();
        let mut hole = rect_mm(5., 5., 10., 10.);
        hole.points.reverse();
        let source =
            PolygonSet::from_rings(vec![rect_mm(0., 0., 20., 20.), hole], &policy, &mut b())
                .unwrap();
        let filled_hole =
            PolygonSet::from_rings(vec![rect_mm(5., 5., 10., 10.)], &policy, &mut b()).unwrap();
        let result = measure_excess(&filled_hole, &source, 0.1, 0.001, 0.1, &mut b()).unwrap();
        assert!(result.boundary.maximum_deficit_upper_bound_mm < 0.06);
        assert_eq!(result.worst_point_mm, Some([10., 10.]));
        assert!((result.maximum_observed_distance_mm - 5.).abs() < 1e-12);
        assert!(result.maximum_distance_upper_bound_mm >= 5.);
        assert!(result.cells > 0);
        let strip =
            PolygonSet::from_rings(vec![rect_mm(20., 1., 0.02, 18.)], &policy, &mut b()).unwrap();
        let result = measure_excess(&strip, &source, 0.01, 0.001, 0.1, &mut b()).unwrap();
        assert!(result.maximum_distance_upper_bound_mm < 0.1);
        assert!(result.maximum_distance_upper_bound_mm >= 0.02);
        assert!(result.cells > 1);
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(
            measure_excess(&filled_hole, &source, 0.1, 0.001, 0.1, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn generated_capsules_bound_round_area_and_rotation_without_offset_backend() {
        let policy = p::AccuracyPolicy::default();
        let q = Quantizer::new(&policy).unwrap();
        let radius = q.tick(0.21).unwrap();
        let analytic = 2. * 0.21 * 5. + std::f64::consts::PI * 0.21_f64.powi(2);
        let kernel = circle_kernel(radius, 32, &q, &mut b()).unwrap();
        let sagitta = 0.21 * (1. - (std::f64::consts::PI / 64.).cos());
        for end in [[5., 0.], [3., 4.]] {
            let points = kernel_capsule(
                q.point([0., 0.]).unwrap(),
                q.point(end).unwrap(),
                &kernel,
                &q,
                &mut b(),
            )
            .unwrap();
            let ring = Ring {
                points: points
                    .into_iter()
                    .map(|p| Point { x: p.x, y: p.y })
                    .collect(),
            };
            let area = ring
                .points
                .iter()
                .zip(ring.points.iter().cycle().skip(1))
                .map(|(a, b)| a.x as i128 * b.y as i128 - a.y as i128 * b.x as i128)
                .sum::<i128>() as f64
                * policy.quantum_mm.powi(2)
                / 2.;
            // Independent Minkowski area: regular kernel area plus segment
            // length times its width normal to the segment. Rotation changes
            // that polygonal width within the fixed sagitta bound.
            let normal = [-end[1] / 5., end[0] / 5.];
            let support = (0..64)
                .map(|i| {
                    let angle = std::f64::consts::TAU * i as f64 / 64.;
                    0.21 * (normal[0] * angle.cos() + normal[1] * angle.sin())
                })
                .fold(f64::NEG_INFINITY, f64::max);
            let expected =
                32. * 0.21_f64.powi(2) * (std::f64::consts::TAU / 64.).sin() + 10. * support;
            let rounding_area_bound = (10. + std::f64::consts::TAU * 0.21) * q.rounding_bound_mm()
                + std::f64::consts::PI * q.rounding_bound_mm().powi(2);
            assert!(
                (area - expected).abs() <= rounding_area_bound,
                "{area} versus {expected}"
            );
            assert!(
                (area - analytic).abs()
                    <= (10. + std::f64::consts::TAU * 0.21) * (sagitta + q.rounding_bound_mm())
            );
            for p in &ring.points {
                let xy = [q.mm(p.x), q.mm(p.y)];
                let t = ((xy[0] * end[0] + xy[1] * end[1]) / 25.).clamp(0., 1.);
                let distance = (xy[0] - t * end[0]).hypot(xy[1] - t * end[1]);
                assert!(distance <= 0.21 + q.rounding_bound_mm() + 1e-12);
                assert!(distance >= 0.21 - sagitta - q.rounding_bound_mm() - 1e-12);
            }
            let polygon = PolygonSet::from_rings(vec![ring], &policy, &mut b()).unwrap();
            assert!(polygon.contains_point(q.point([end[0] / 2., end[1] / 2.]).unwrap()));
        }
    }
    #[test]
    fn spatial_complete_path_partition_keeps_every_ordered_segment_and_balanced_depth() {
        let q = Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        let mut paths = Vec::new();
        // Unequal segmentation must not let one wall level dominate the tree.
        // Each concentric pair has exactly the same spatial center.
        for level in 0..2 {
            for cell in 0..16 {
                let size = 2. + level as f64 * 0.2;
                let mut path = segmented_rectangle(size, size, if level == 0 { 1 } else { 33 });
                for point in &mut path.points {
                    point.0[0] += cell as f64 * 10. - size / 2.;
                    point.0[1] -= size / 2.;
                }
                paths.push(path);
            }
        }
        let edges = software_path_edges(&paths, &q);
        let original: Vec<_> = edges
            .iter()
            .map(|e| (e.a, e.b, e.path, e.ordinal))
            .collect();
        let mut work = batch_budget(1024 * 1024);
        let mut operands = stroke_path_operands(&edges, &mut work).unwrap();
        assert_eq!(operands.len(), 32);
        fn leaves(
            operands: &mut [StrokePathOperand],
            depth: usize,
            result: &mut Vec<(StrokePathOperand, usize)>,
            budget: &mut WorkBudget,
        ) {
            if operands.len() == 1 {
                result.push((operands[0], depth));
            } else {
                let middle = partition_stroke_operands(operands, budget).unwrap();
                let (left, right) = operands.split_at_mut(middle);
                leaves(left, depth + 1, result, budget);
                leaves(right, depth + 1, result, budget);
            }
        }
        let mut ordered = Vec::new();
        leaves(&mut operands, 0, &mut ordered, &mut work);
        assert!(ordered.iter().all(|(_, depth)| *depth == 5));
        let mut seen = vec![false; edges.len()];
        for pair in ordered.chunks_exact(2) {
            let ids: Vec<_> = pair.iter().map(|(o, _)| edges[o.first].path).collect();
            assert_eq!(
                ids[0] % 16,
                ids[1] % 16,
                "concentric walls should compose locally"
            );
            assert_ne!(ids[0] / 16, ids[1] / 16);
            for (operand, _) in pair {
                let part = &edges[operand.first..operand.end];
                assert!(part.iter().all(|e| e.path == part[0].path));
                assert_eq!(part.len() + 1, paths[part[0].path].points.len());
                assert!(part.windows(2).all(|e| e[0].b == e[1].a));
                for i in operand.first..operand.end {
                    assert!(!seen[i], "a source segment cannot appear in two operands");
                    seen[i] = true;
                }
            }
        }
        assert!(seen.iter().all(|seen| *seen));
        assert_eq!(
            edges
                .iter()
                .map(|e| (e.a, e.b, e.path, e.ordinal))
                .collect::<Vec<_>>(),
            original
        );
    }

    #[test]
    fn spatial_complete_path_grid_retains_all_apertures_with_fixed_128_mib() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        const SIDES: usize = 512;
        let centers: Vec<_> = (0..4)
            .flat_map(|row| (0..4).map(move |col| [4.6 * col as f64, 4.6 * row as f64]))
            .collect();
        let mut paths = Vec::new();
        // Match the observed level-major ordering. Neighbouring outer bands
        // overlap: this is one connected group, not independent islands.
        for (level, radius) in [2.0, 2.2].into_iter().enumerate() {
            for (cell, &[cx, cy]) in centers.iter().enumerate() {
                let mut points: Vec<_> = (0..SIDES)
                    .map(|i| {
                        let angle = std::f64::consts::TAU * i as f64 / SIDES as f64;
                        [cx + radius * angle.cos(), cy + radius * angle.sin()]
                    })
                    .collect();
                points.push(points[0]);
                if level == 1 {
                    points.reverse();
                }
                let mut path = software_path(points);
                path.id = format!("grid:wall:{level}:{cell}");
                paths.push(path);
            }
        }
        let original = serde_json::to_value(&paths).unwrap();
        let (polygons, report) =
            sweep(&paths, &policy, 0., &mut batch_budget(128 * 1024 * 1024)).unwrap();
        assert_eq!(polygons.regions.len(), 1);
        // Sixteen central apertures plus nine cycles between adjacent cells.
        assert_eq!(polygons.regions[0].holes.len(), 25);
        assert!(polygons.boundary_error_bound_mm <= policy.accuracy.max_boundary_error_mm);
        assert_eq!(report.candidate_attempts.len(), 1);
        assert_eq!(
            report.candidate_attempts[0].method,
            p::GeneratedCandidateMethod::RoundStrokeWithCapsuleFallback
        );
        assert!(report.candidate_attempts[0].failure.is_none());
        assert!(report.candidate_attempts[0].normalization.is_some());
        assert_eq!(
            report.candidate_attempts[0].path_ids,
            paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>()
        );
        for &[cx, cy] in &centers {
            assert!(!polygons.contains_point(q.point([cx, cy]).unwrap()));
            assert!(polygons.contains_point(q.point([cx + 2.1, cy]).unwrap()));
        }
        for row in 0..3 {
            for col in 0..3 {
                assert!(
                    !polygons.contains_point(
                        q.point([4.6 * col as f64 + 2.3, 4.6 * row as f64 + 2.3,])
                            .unwrap()
                    )
                );
            }
        }
        // Independent circle formulas. A regular polygon differs from its
        // circle by at most the sagitta, in addition to quantization.
        let bound = polygons.boundary_error_bound_mm
            + 2.2 * (1. - (std::f64::consts::PI / SIDES as f64).cos())
            + q.rounding_bound_mm()
            + 1e-9;
        let distance = |xy: [f64; 2]| {
            centers
                .iter()
                .flat_map(|&[cx, cy]| {
                    [2.0, 2.2].map(|radius| ((xy[0] - cx).hypot(xy[1] - cy) - radius).abs())
                })
                .fold(f64::INFINITY, f64::min)
        };
        for ring in polygons.rings() {
            for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                for t in [0., 0.5] {
                    let xy = [
                        q.mm(a.x) + t * q.mm(b.x - a.x),
                        q.mm(a.y) + t * q.mm(b.y - a.y),
                    ];
                    assert!(
                        (distance(xy) - 0.21).abs() <= bound,
                        "boundary {xy:?}, distance {}, bound {bound}",
                        distance(xy)
                    );
                }
            }
        }
        for row in 0..25 {
            for col in 0..25 {
                let xy = [-3. + 20. * col as f64 / 24., -3. + 20. * row as f64 / 24.];
                let d = distance(xy);
                if (d - 0.21).abs() > bound {
                    assert_eq!(
                        polygons.contains_point(q.point(xy).unwrap()),
                        d < 0.21,
                        "filled/empty point {xy:?}, distance {d}, bound {bound}"
                    );
                }
            }
        }
        // Adjacent outer disks overlap in 24 lenses; diagonal disks do not.
        // Every inner disk is disjoint from neighbouring outer disks. Bounds
        // follow by expanding/shrinking this analytic domain, not by reading
        // the wall implementation's coverage result as an expected answer.
        let area = |outer: f64, inner: f64| {
            let d = 4.6;
            let lens = 2. * outer * outer * (d / (2. * outer)).acos()
                - d / 2. * (4. * outer * outer - d * d).sqrt();
            16. * std::f64::consts::PI * (outer * outer - inner * inner) - 24. * lens
        };
        let observed = polygons.area_mm2(&policy.accuracy).unwrap();
        assert!(observed >= area(2.41 - bound, 1.79 + bound));
        assert!(observed <= area(2.41 + bound, 1.79 - bound));
        assert_eq!(serde_json::to_value(&paths).unwrap(), original);
    }

    #[test]
    fn spatial_complete_path_scratch_releases_descriptors_and_preserves_resource_stops() {
        let policy = sweep_policy();
        let q = Quantizer::new(&policy.accuracy).unwrap();
        let first = segmented_rectangle(4., 4., 4);
        let mut second = segmented_rectangle(4., 4., 4);
        for point in &mut second.points {
            point.0[0] += 10.;
        }
        let paths = vec![first, second];
        let before = serde_json::to_value(&paths).unwrap();
        let joined = JoinedStroke {
            paths: &paths,
            radius_ticks: q.tick(0.21).unwrap(),
            arc_tolerance_ticks: 100.,
            input_error_mm: 0.,
        };
        let kernel =
            circle_kernel(joined.radius_ticks, 20, &q, &mut batch_budget(1024 * 1024)).unwrap();
        let initial = policy.arc_tolerance_mm + q.rounding_bound_mm();
        let limit = 8 * 1024 * 1024;
        let mut work = batch_budget(limit);
        let output = raw_stroke_group(
            &mut software_path_edges(&paths, &q),
            &kernel,
            &q,
            &policy.accuracy,
            initial,
            &joined,
            &mut work,
        )
        .unwrap();
        assert!(output.retained_bytes().unwrap() > 0);
        let qualified =
            finish_raw_batch(output, &policy.accuracy, &mut batch_budget(8 * 1024 * 1024)).unwrap();
        assert_eq!(qualified.polygons.regions.len(), 2);
        assert_eq!(
            qualified
                .polygons
                .regions
                .iter()
                .map(|r| r.holes.len())
                .sum::<usize>(),
            2
        );
        assert_round_stroke_geometry(&qualified.polygons, &paths, &policy);
        let mut cancelled = batch_budget(limit);
        cancelled.cancel();
        let failure = raw_stroke_group(
            &mut software_path_edges(&paths, &q),
            &kernel,
            &q,
            &policy.accuracy,
            initial,
            &joined,
            &mut cancelled,
        )
        .unwrap_err();
        assert_eq!(failure.code, "cancelled");
        assert_eq!(serde_json::to_value(&paths).unwrap(), before);
    }

    // Real production refusal, not a synthetic error or success callback. Keep
    // geometry execution separate from the exact diagnostic-allocation boundary.
    fn diagnostic_crossing_refusal() -> WallError {
        let ring = Ring {
            points: [(0, 0), (1000, 1000), (0, 1000), (1000, 0)]
                .map(|(x, y)| Point { x, y })
                .to_vec(),
        };
        let failure = PolygonSet::from_rings(
            vec![ring],
            &p::AccuracyPolicy::default(),
            &mut batch_budget(1024 * 1024),
        )
        .unwrap_err();
        assert_eq!(failure.code, "self_intersecting_contour");
        assert!(!failure.message.is_empty());
        failure.into()
    }
    fn diagnostic_failure_record(failure: WallError) -> p::GeneratedCandidateAttempt {
        attempt_record(
            p::GeneratedCandidateMethod::RoundStrokeWithCapsuleFallback,
            &["actual-crossing-ring".to_owned()],
            Some(failure),
            None,
            &mut batch_budget(1024 * 1024),
        )
        .unwrap()
    }
    fn diagnostic_aggregation_bound(attempts: &[p::GeneratedCandidateAttempt]) -> u64 {
        attempts
            .iter()
            .map(|a| a.retained_bytes().unwrap())
            .sum::<u64>()
            * 12
            + 8192
    }

    #[test]
    fn diagnostic_reservations_keep_cancellation_and_resource_failure_as_errors() {
        let mut cancelled = batch_budget(1);
        cancelled.cancel();
        let failure = diagnostic_crossing_refusal();
        assert_eq!(
            attempt_record(
                p::GeneratedCandidateMethod::RoundStrokeWithCapsuleFallback,
                &["actual-crossing-ring".into()],
                Some(failure),
                None,
                &mut cancelled,
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
        let attempts = vec![diagnostic_failure_record(diagnostic_crossing_refusal())];
        assert_eq!(
            candidate_failure("sweep_candidates_failed".into(), attempts, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn diagnostic_normal_records_and_funded_json_remain_unchanged() {
        let ids = vec!["actual-crossing-ring".to_owned()];
        let failure = diagnostic_crossing_refusal();
        let expected_code = failure.code.clone();
        let expected_message = failure.message.clone();
        let total = std::mem::size_of::<String>() as u64
            + ids[0].len() as u64
            + failure.code.capacity() as u64
            + failure.message.capacity() as u64;
        let record = attempt_record(
            p::GeneratedCandidateMethod::RoundStrokeWithCapsuleFallback,
            &ids,
            Some(failure),
            None,
            &mut batch_budget(total),
        )
        .unwrap();
        assert_eq!(record.path_ids, ids);
        assert_eq!(record.failure.as_ref().unwrap().code, expected_code);
        assert_eq!(record.failure.as_ref().unwrap().message, expected_message);
        assert!(record.normalization.is_none());
        let attempts = vec![record];
        let expected_json = serde_json::json!({"candidate_attempts": &attempts});
        let bound = diagnostic_aggregation_bound(&attempts);
        let failure = candidate_failure(
            "self_intersecting_contour".into(),
            attempts,
            &mut batch_budget(bound),
        )
        .unwrap_err();
        assert_eq!(failure.code, "self_intersecting_contour");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&failure.message).unwrap(),
            expected_json
        );
        // The success path retains the actual production normalization report.
        let policy = p::AccuracyPolicy::default();
        let (_, normalization) = finish_sweep_paths(
            vec![
                rect_mm(0., 0., 1., 1.)
                    .points
                    .into_iter()
                    .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                    .collect(),
            ],
            &policy,
            0.,
            &mut batch_budget(1024 * 1024),
        )
        .unwrap();
        let original = serde_json::to_value(&normalization).unwrap();
        let record = attempt_record(
            p::GeneratedCandidateMethod::CardinalCapsules,
            &ids,
            None,
            Some(normalization.clone()),
            &mut batch_budget(1024 * 1024),
        )
        .unwrap();
        assert!(record.failure.is_none());
        assert_eq!(record.path_ids, ids);
        assert_eq!(
            serde_json::to_value(record.normalization.unwrap()).unwrap(),
            original
        );
    }

}
