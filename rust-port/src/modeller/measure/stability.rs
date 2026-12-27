//! FM09 nominal uniform-solid volume, mass, centre of mass and base contact margin.
//!
//! Frame: world millimetres. Each object's transform is applied once to its mesh-local
//! positions; import normalisation is already part of the stored asset and is never
//! reapplied. Method: divergence-theorem signed tetrahedra over the STORED winding,
//! relative to the world bounding-box centre, with compensated summation. Cavities
//! subtract through their inward winding and mirrored instances through their world vertex
//! order; nothing is re-oriented here. Mass is certified only when the native FM04 check
//! (world scope, intersections requested) is clear and the integral agrees with that
//! checker's per-shell signed volumes. Contact: triangle corners within an explicit
//! tolerance of an explicit support plane; the support polygon is their convex hull in
//! that plane. Balance: the centre of mass projected along gravity (-up) and its signed
//! distance to the hull boundary (inside positive).
//!
//! This is nominal balance of a uniform solid. It is not physical stability of an infilled
//! or sparse print and does not model adhesion, friction, dynamics, supports, deformation
//! or material variation.
use super::{Work, budget, invalid};
use crate::modeller::check::{
    self, CheckLimits, CheckName, CheckOptions, CheckStatus, ShellScope, Verdict,
};
use crate::modeller::intersection::{IntersectionOptions, IntersectionScope};
use crate::modeller::mesh::{Matrix4, ModelAsset, ModelResult};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

pub const STABILITY_SCHEMA: &str = "3dp/measure-stability/1";
const CHUNK: u64 = 4096;
const MAX_REASON_BYTES: usize = 512;
/// Relative agreement required between this integral and the checker's shell volumes. It is
/// a numerical-consistency guard between two estimators, not a printing threshold.
const ESTIMATOR_AGREEMENT: f64 = 1e-9;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportPlane {
    /// A point on the support plane, world mm.
    pub point_mm: [f64; 3],
    /// Plane normal pointing away from the support (into the body). Gravity is `-up`.
    pub up: [f64; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StabilityOptions {
    /// Uniform density of the nominal solid, g/cm³. Required; the request layer binds the
    /// declared material/profile it came from.
    pub density_g_per_cm3: f64,
    pub support: SupportPlane,
    /// Corners whose height above the plane is within ±tolerance are contact points.
    /// Required and explicit; no printing default is assumed.
    pub contact_tolerance_mm: f64,
    /// Optional explicit requirement; only reported (conservatively, margin − uncertainty).
    #[serde(default)]
    pub required_margin_mm: Option<f64>,
    /// When false, more than one solid shell (outer shells and islands inside cavities)
    /// leaves the balance uncertified, since rigid joining is not established.
    #[serde(default)]
    pub assume_rigid_union: bool,
    /// Native check limits; bytes, time and cancellation are clamped to the shared Work.
    #[serde(default)]
    pub check: CheckLimits,
    /// Native intersection child; its scope is forced to all objects.
    #[serde(default)]
    pub intersections: IntersectionOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilityStatus {
    NominallyStable,
    Marginal,
    NominallyUnstable,
    Uncertified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HullKind {
    Point,
    Segment,
    Polygon,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShellCheckSummary {
    pub scope: &'static str,
    pub verdict: Verdict,
    pub all_clear: bool,
    pub failed_checks: Vec<CheckName>,
    pub unchecked_checks: Vec<CheckName>,
    pub triangles: u64,
    pub components: u64,
    pub closed_shells: u64,
    /// Shells at even nesting depth (outer shells and islands inside cavities).
    pub solid_shells: Option<u64>,
    /// Shells at odd nesting depth.
    pub cavity_shells: Option<u64>,
    pub shells_truncated: bool,
    /// The checker returned more sections than this summary reads; never all-clear.
    pub sections_truncated: bool,
    pub shell_signed_volume_sum_mm3: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NominalMass {
    pub volume_mm3: f64,
    pub density_g_per_cm3: f64,
    pub mass_g: f64,
    pub centre_of_mass_mm: [f64; 3],
    /// Floating-point estimates (not rigorous bounds) from the summed |tetra| magnitudes.
    pub volume_rounding_estimate_mm3: f64,
    pub com_rounding_estimate_mm: f64,
    pub absolute_tetra_volume_sum_mm3: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Contact {
    /// Triangle corners (with repeats) within tolerance of the plane.
    pub contact_corners: u64,
    pub unique_points: u64,
    pub hull_kind: HullKind,
    pub hull_vertex_count: u64,
    /// Counter-clockwise about `up`, projected onto the plane, world mm; at most max_samples.
    pub hull_vertices_mm: Vec<[f64; 3]>,
    pub hull_truncated: bool,
    pub hull_area_mm2: f64,
    /// Lowest corner height above the plane (all instanced corners).
    pub lowest_height_mm: f64,
    /// Highest height among the accepted contact corners (≤ tolerance).
    pub highest_contact_height_mm: f64,
    /// highest_contact_height − lowest_height: the slab the declared tolerance treats as
    /// one touching plane (≤ 2 × tolerance).
    pub contact_height_spread_mm: f64,
    /// Minimum width of a polygon hull (rotating calipers); None for a point or segment.
    pub hull_min_width_mm: Option<f64>,
    pub plane_u: [f64; 3],
    pub plane_v: [f64; 3],
}

#[derive(Clone, Debug, Serialize)]
pub struct Balance {
    pub projected_com_mm: [f64; 3],
    pub com_height_mm: f64,
    /// Signed distance from the projected centre to the hull boundary; inside positive.
    pub margin_mm: f64,
    /// rounding_uncertainty_mm + contact_approximation_mm; used for status and requirement.
    pub margin_uncertainty_mm: f64,
    /// Floating-point estimate for the projected centre and hull coordinates.
    pub rounding_uncertainty_mm: f64,
    /// Declared geometric approximation: contact corners spanning `contact_height_spread_mm`
    /// are treated as one plane. To first order the resting tilt may differ by
    /// spread / hull_min_width, moving the projected centre by com_height × that. Zero for an
    /// exactly flat contact; an estimate, not a rigorous bound.
    pub contact_approximation_mm: f64,
    pub nearest_hull_edge_mm: [[f64; 3]; 2],
    /// Tilt about the nearest hull edge at which the centre passes over it (polygon only,
    /// positive margin only): atan(margin / height).
    pub tip_angle_deg: Option<f64>,
    pub required_margin_mm: Option<f64>,
    /// margin − uncertainty ≥ required.
    pub meets_required_margin: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StabilityWork {
    pub steps: u64,
    pub peak_bytes: u64,
    /// Nested native-check byte cap, reserved in Work for the duration of that call.
    pub check_reserved_bytes: u64,
    /// Native check work observed by `check_asset_observed` and debited to Work once.
    pub check_observed_steps: u64,
    /// Bytes this report keeps charged in the caller's Work.
    pub retained_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct StabilityReport {
    pub schema: &'static str,
    pub frame: &'static str,
    pub method: &'static str,
    pub status: StabilityStatus,
    /// The nominal solid (volume, mass, centre of mass) is established.
    pub certified_solid: bool,
    /// Balance was evaluated under the stated assumptions: certified solid, one rigid body
    /// (or declared union) and valid contact. Its verdict is `status`; this does not mean
    /// "stable".
    pub certified_balance: bool,
    pub reasons: Vec<String>,
    pub reasons_total: u64,
    pub shell_check: ShellCheckSummary,
    pub nominal: Option<NominalMass>,
    pub contact: Option<Contact>,
    pub balance: Option<Balance>,
    pub assumptions: Vec<&'static str>,
    pub does_not_establish: Vec<&'static str>,
    pub work: StabilityWork,
}

const ASSUMPTIONS: [&str; 9] = [
    "uniform density throughout the closed solid (nominal; no infill, perimeters or voids beyond modelled cavities)",
    "one rigid body; separate solid shells only when assume_rigid_union is set",
    "rigid, flat, infinite support plane; gravity along -up",
    "contact = triangle corners within ±contact_tolerance_mm of the plane, treated as one touching plane; support polygon = their convex hull",
    "declared contact approximation: corners up to the reported height spread above the lowest are counted as touching; the resulting resting-tilt ambiguity is estimated to first order as com_height × spread / hull_min_width and included in margin uncertainty",
    "contact is corner-based: a surface touching only mid-edge or mid-face contributes no contact point, and corners just beyond the tolerance are excluded",
    "static balance only; no adhesion, friction, sliding, dynamics or deformation",
    "world millimetres; each object transform applied once to stored positions",
    "rounding estimates are floating-point estimates, not rigorous bounds",
];
const DOES_NOT_ESTABLISH: [&str; 4] = [
    "physical stability of an infilled or sparse print",
    "print-bed adhesion, warping or support removal",
    "strength or safe handling",
    "mass of a printed part (infill, walls and material density variation are unmodelled)",
];

struct Plane {
    /// Declared plane point; heights are measured from it.
    point: [f64; 3],
    up: [f64; 3],
    u: [f64; 3],
    v: [f64; 3],
    /// In-plane coordinate origin: the world bounding-box centre projected onto the plane.
    /// In-plane (u, v) coordinates are relative to it, so hull, margin, width and area work
    /// on small, exactly subtracted numbers even far from the world origin.
    anchor: [f64; 3],
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn finite3(a: [f64; 3]) -> bool {
    a.iter().all(|x| x.is_finite())
}
fn apply(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}
/// Unit vector, scaled first by its largest component so tiny/huge finite inputs normalise.
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let m = a.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
    if !(m.is_finite() && m > 0.0) {
        return None;
    }
    let s = a.map(|x| x / m);
    let n = norm(s);
    Some(s.map(|x| x / n))
}

fn validate(options: &StabilityOptions) -> ModelResult<Plane> {
    if !(options.density_g_per_cm3.is_finite() && options.density_g_per_cm3 > 0.0) {
        return Err(invalid(
            "density_g_per_cm3",
            "Density must be finite and positive",
        ));
    }
    if !(options.contact_tolerance_mm.is_finite() && options.contact_tolerance_mm >= 0.0) {
        return Err(invalid(
            "contact_tolerance_mm",
            "Contact tolerance must be finite and nonnegative",
        ));
    }
    if options.required_margin_mm.is_some_and(|m| !m.is_finite()) {
        return Err(invalid(
            "required_margin_mm",
            "Required margin must be finite",
        ));
    }
    if !finite3(options.support.point_mm) {
        return Err(invalid("support.point_mm", "Support point must be finite"));
    }
    let up = unit(options.support.up)
        .ok_or_else(|| invalid("support.up", "Support normal must be finite and nonzero"))?;
    // In-plane axis from the world axis least aligned with `up`.
    let k = (0..3)
        .min_by(|&a, &b| up[a].abs().total_cmp(&up[b].abs()))
        .expect("three axes");
    let mut e = [0.0; 3];
    e[k] = 1.0;
    let d = dot(e, up);
    let u = unit(sub(e, up.map(|x| x * d))).expect("an axis least aligned with a unit normal");
    let v = cross(up, u);
    Ok(Plane {
        point: options.support.point_mm,
        up,
        u,
        v,
        anchor: options.support.point_mm, // replaced once the world bounds are known
    })
}

/// Bounded retained reasons: all are counted, at most `max_examples` kept, each charged.
struct Reasons {
    items: Vec<String>,
    total: u64,
    max: usize,
    bytes: u64,
}
impl Reasons {
    fn new(work: &mut Work) -> ModelResult<Self> {
        let max = work.limits().max_examples;
        let items = work.vec::<String>(max)?;
        let bytes = (items.capacity() * size_of::<String>()) as u64;
        Ok(Self {
            items,
            total: 0,
            max,
            bytes,
        })
    }
    /// Formats into a buffer admitted and reserved BEFORE any text is produced; output beyond
    /// MAX_REASON_BYTES is cut at a character boundary and marked, never reallocated.
    fn push(&mut self, work: &mut Work, args: std::fmt::Arguments) -> ModelResult<()> {
        self.total += 1;
        if self.items.len() >= self.max {
            return Ok(());
        }
        let cap = MAX_REASON_BYTES + '…'.len_utf8();
        work.admit(cap as u64)?;
        let mut text = String::new();
        if text.try_reserve_exact(cap).is_err() {
            work.release(cap as u64);
            return Err(budget("limits.max_bytes", "Reason allocation failed"));
        }
        let actual = text.capacity();
        if actual > cap {
            if let Err(error) = work.admit((actual - cap) as u64) {
                work.release(cap as u64);
                return Err(error);
            }
        }
        let mut writer = BoundedText {
            text: &mut text,
            limit: MAX_REASON_BYTES,
            truncated: false,
        };
        // BoundedText never fails; a Debug/Display error would only shorten the text.
        let _ = std::fmt::write(&mut writer, args);
        if writer.truncated {
            text.push('…'); // within the reserved capacity
        }
        self.bytes += actual as u64;
        self.items.push(text); // within the vector's reserved capacity
        Ok(())
    }
}

struct BoundedText<'a> {
    text: &'a mut String,
    limit: usize,
    truncated: bool,
}
impl std::fmt::Write for BoundedText<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.truncated {
            return Ok(());
        }
        let room = self.limit - self.text.len();
        if s.len() <= room {
            self.text.push_str(s);
        } else {
            let mut cut = room;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            self.text.push_str(&s[..cut]);
            self.truncated = true;
        }
        Ok(())
    }
}

/// Neumaier-compensated sum.
#[derive(Default, Clone, Copy)]
struct Sum {
    s: f64,
    c: f64,
}
impl Sum {
    fn add(&mut self, x: f64) {
        let t = self.s + x;
        if self.s.abs() >= x.abs() {
            self.c += (self.s - t) + x;
        } else {
            self.c += (x - t) + self.s;
        }
        self.s = t;
    }
    fn value(self) -> f64 {
        self.s + self.c
    }
}

/// Counts triangles into Work steps in chunks.
struct Meter {
    pending: u64,
}
impl Meter {
    fn tick(&mut self, work: &mut Work) -> ModelResult<()> {
        self.pending += 1;
        if self.pending == CHUNK {
            work.step(CHUNK)?;
            self.pending = 0;
        }
        Ok(())
    }
    fn finish(&mut self, work: &mut Work) -> ModelResult<()> {
        let n = std::mem::take(&mut self.pending);
        work.step(n)
    }
}

fn release_vec<T>(work: &mut Work, v: Vec<T>) {
    let bytes = (v.capacity() * size_of::<T>()) as u64;
    drop(v);
    work.release(bytes);
}

/// Run the native FM04 checker at world scope with intersections. Its report is reduced to
/// a compact summary and dropped; only the summary's small vectors stay charged.
fn run_check(
    asset: &ModelAsset,
    options: &StabilityOptions,
    work: &mut Work,
    retained: &mut u64,
    check_steps: &mut u64,
) -> ModelResult<(ShellCheckSummary, u64)> {
    let triangles: u64 = asset
        .objects
        .iter()
        .filter_map(|o| asset.meshes.get(o.mesh))
        .map(|m| m.triangles.len() as u64)
        .sum();
    let reserve = options.check.max_bytes.min(work.bytes_left());
    let mut limits = options.check.clone();
    limits.max_bytes = reserve;
    limits.max_elapsed_ms = limits.max_elapsed_ms.min(work.remaining_ms()?);
    if let Some(flag) = &work.limits().cancellation {
        limits.cancellation = Some(flag.clone());
    }
    let mut intersections = options.intersections.clone();
    intersections.scope = IntersectionScope::AllObjects;

    // Shared steps: Sol3's observed hook (CHECK-API.md) enforces one aggregate cap across
    // topology, shells, containment, index build and intersection traversal. It receives what
    // remains after reserving this kernel's own worst-case later passes, so a check can never
    // starve them; submitted triangles are NOT precharged separately.
    let left = work.limits().max_work_steps.saturating_sub(work.steps());
    let step_cap = left.saturating_sub(own_step_estimate(triangles));
    if step_cap == 0 {
        return Err(budget(
            "limits.max_work_steps",
            format!(
                "{left} shared steps remain; after reserving this kernel's own passes none remain for the native source check"
            ),
        ));
    }
    // Copy values only; text is formatted solely on the error path, where it leaves in the error.
    let (elapsed_cap, triangle_cap, containment_cap) = (
        limits.max_elapsed_ms,
        limits.max_triangles,
        limits.max_containment_visits,
    );
    let (candidate_cap, node_cap) = (
        intersections.limits.max_candidate_tests,
        intersections.limits.max_node_visits,
    );
    let check_options = CheckOptions {
        scope: ShellScope::World,
        limits,
        intersections: Some(intersections),
    };
    // The byte reservation covers the checker's working set AND its report; the report is
    // reduced to stack values and dropped before the reservation is released.
    work.admit(reserve)?;
    let (result, observed) = check::check_asset_observed(asset, &check_options, step_cap);
    let reduced = result.map(|report| reduce(&report));
    work.release(reserve);
    // Debit the observed work exactly once, before any result is inspected, refusal or not.
    // (Work::step refuses without debiting only when cancellation/deadline already hold, and
    // then that error is returned.)
    *check_steps = observed.total_steps();
    work.step(observed.total_steps())?;
    if observed.aggregate_exhausted {
        return Err(budget(
            "limits.max_work_steps",
            format!(
                "The native source check exhausted its shared step allowance {step_cap} ({} observed); mass and balance need the complete check.",
                observed.total_steps()
            ),
        ));
    }
    let mut reduced = reduced?;
    if reduced.too_many_sections {
        // An unexpected checker shape is never read as all-clear.
        reduced.all_clear = false;
    }
    // A cancel or deadline inside the checker is reported there as unchecked; surface it
    // here as the measurement's own cancellation/budget error.
    work.check()?;
    // Any other resource stop (bytes, triangles, containment cap, candidate/node caps, the
    // checker's own deadline) left the REQUIRED source check incomplete: a budget error, not
    // an uncertain shell. A located geometric defect remains data even when coverage is partial.
    if reduced.resource_stopped && reduced.failed_len == 0 {
        return Err(budget(
            "check",
            format!(
                "The native source check stopped on a resource limit before completing ({:?} incomplete); effective limits: max_bytes {reserve}, max_elapsed_ms {elapsed_cap}, max_triangles {triangle_cap}, max_containment_visits {containment_cap}, max_candidate_tests {candidate_cap}, max_node_visits {node_cap}, shared steps {step_cap}. Mass and balance need the complete check; raise the measurement or check budget.",
                reduced.stop_section
            ),
        ));
    }

    let mut failed = work.vec::<CheckName>(reduced.failed_len)?;
    let mut unchecked = work.vec::<CheckName>(reduced.unchecked_len)?;
    *retained += ((failed.capacity() + unchecked.capacity()) * size_of::<CheckName>()) as u64;
    failed.extend_from_slice(&reduced.failed[..reduced.failed_len]);
    unchecked.extend_from_slice(&reduced.unchecked[..reduced.unchecked_len]);
    Ok((
        ShellCheckSummary {
            scope: "world",
            verdict: reduced.verdict,
            all_clear: reduced.all_clear,
            failed_checks: failed,
            unchecked_checks: unchecked,
            triangles: reduced.triangles,
            components: reduced.components,
            closed_shells: reduced.closed_shells,
            solid_shells: reduced.solid,
            cavity_shells: reduced.cavity,
            shells_truncated: reduced.shells_truncated,
            sections_truncated: reduced.too_many_sections,
            shell_signed_volume_sum_mm3: reduced.volume_sum,
        },
        reserve,
    ))
}

/// Upper bound of this kernel's own steps after the check: two triangle passes, then for
/// n ≤ 3·triangles contact points the sort (n·bits), dedup, two hull passes (4n), calipers
/// (≤ 3n), area, reported vertices, margin and scale.
fn own_step_estimate(triangles: u64) -> u64 {
    let n = triangles.saturating_mul(3);
    let bits = u64::from(64 - n.leading_zeros());
    triangles
        .saturating_mul(2)
        .saturating_add(n.saturating_mul(bits.saturating_add(12)))
}

/// The native check has a fixed, small set of sections; more than this is refused below as
/// an unexpected checker shape rather than silently dropped.
const MAX_SECTIONS: usize = 16;

/// Allocation-free reduction of a check report.
struct Reduced {
    verdict: Verdict,
    all_clear: bool,
    failed: [CheckName; MAX_SECTIONS],
    failed_len: usize,
    unchecked: [CheckName; MAX_SECTIONS],
    unchecked_len: usize,
    too_many_sections: bool,
    triangles: u64,
    components: u64,
    closed_shells: u64,
    solid: Option<u64>,
    cavity: Option<u64>,
    shells_truncated: bool,
    volume_sum: Option<f64>,
    /// Typed from inventory/coverage counts, not text: instanced triangles exist but a stop
    /// left units unfinished, or the intersection kernel did not cover every triangle.
    resource_stopped: bool,
    stop_section: Option<CheckName>,
}

fn reduce(report: &check::CheckReport) -> Reduced {
    let mut out = Reduced {
        verdict: report.verdict,
        all_clear: report.all_clear,
        failed: [CheckName::DegenerateFaces; MAX_SECTIONS],
        failed_len: 0,
        unchecked: [CheckName::DegenerateFaces; MAX_SECTIONS],
        unchecked_len: 0,
        too_many_sections: report.checks.len() > MAX_SECTIONS,
        triangles: report.inventory.triangles,
        components: report.inventory.components,
        closed_shells: report.inventory.closed_shells,
        solid: None,
        cavity: None,
        shells_truncated: report.shells_truncated,
        volume_sum: None,
        resource_stopped: false,
        stop_section: None,
    };
    let inventory = &report.inventory;
    let topology_stopped = inventory.units == 0 || inventory.units_completed < inventory.units;
    let intersections_incomplete = report
        .section(CheckName::Intersections)
        .is_none_or(|s| s.covered < s.total);
    out.resource_stopped =
        inventory.triangles > 0 && (topology_stopped || intersections_incomplete);
    if out.resource_stopped {
        out.stop_section = Some(if topology_stopped {
            CheckName::ShellOrientation
        } else {
            CheckName::Intersections
        });
    }
    for section in report.checks.iter().take(MAX_SECTIONS) {
        match section.status {
            CheckStatus::Failed => {
                out.failed[out.failed_len] = section.check;
                out.failed_len += 1;
            }
            CheckStatus::Unchecked => {
                out.unchecked[out.unchecked_len] = section.check;
                out.unchecked_len += 1;
            }
            CheckStatus::Completed => {}
        }
    }
    let determinate = !report.shells_truncated
        && report
            .shells
            .iter()
            .all(|s| s.nesting_depth.is_some() && s.signed_volume_mm3.is_some());
    if determinate {
        let depth = |s: &check::ShellRecord| s.nesting_depth.unwrap_or(0);
        out.solid = Some(report.shells.iter().filter(|s| depth(s) % 2 == 0).count() as u64);
        out.cavity = Some(report.shells.iter().filter(|s| depth(s) % 2 == 1).count() as u64);
        out.volume_sum = Some(
            report
                .shells
                .iter()
                .map(|s| s.signed_volume_mm3.unwrap_or(0.0))
                .sum(),
        );
    }
    out
}

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}
fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}
fn segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let e = [b[0] - a[0], b[1] - a[1]];
    let len2 = e[0] * e[0] + e[1] * e[1];
    if len2 == 0.0 {
        return dist2(p, a);
    }
    let t = (((p[0] - a[0]) * e[0] + (p[1] - a[1]) * e[1]) / len2).clamp(0.0, 1.0);
    dist2(p, [a[0] + t * e[0], a[1] + t * e[1]])
}

/// Signed distance to the hull boundary (inside positive) and the nearest edge indices.
fn hull_margin(hull: &[[f64; 2]], p: [f64; 2]) -> (f64, (usize, usize)) {
    match hull.len() {
        1 => (-dist2(p, hull[0]), (0, 0)),
        2 => (-segment_distance(p, hull[0], hull[1]), (0, 1)),
        n => {
            let mut inside = true;
            let (mut best_in, mut edge_in) = (f64::INFINITY, (0, 1));
            let (mut best_out, mut edge_out) = (f64::INFINITY, (0, 1));
            for i in 0..n {
                let (a, b) = (hull[i], hull[(i + 1) % n]);
                let d = orient(a, b, p) / dist2(a, b);
                if d < 0.0 {
                    inside = false;
                }
                if d < best_in {
                    (best_in, edge_in) = (d, (i, (i + 1) % n));
                }
                let s = segment_distance(p, a, b);
                if s < best_out {
                    (best_out, edge_out) = (s, (i, (i + 1) % n));
                }
            }
            if inside {
                (best_in, edge_in)
            } else {
                (-best_out, edge_out)
            }
        }
    }
}

/// Minimum width of a counter-clockwise convex polygon with at least three vertices, by
/// rotating calipers: for each edge the farthest vertex from its line, with one forward-only
/// antipodal pointer (at most 2n advances).
fn min_width(hull: &[[f64; 2]], work: &mut Work) -> ModelResult<f64> {
    let n = hull.len();
    let height = |i: usize, j: usize| {
        let (a, b) = (hull[i], hull[(i + 1) % n]);
        orient(a, b, hull[j]) / dist2(a, b)
    };
    // Precharged upper bound: n edges plus at most 2n pointer advances.
    work.step((n as u64).saturating_mul(3))?;
    let (mut j, mut advances, mut best) = (1 % n, 0_usize, f64::INFINITY);
    for i in 0..n {
        if i as u64 % CHUNK == 0 {
            work.check()?;
        }
        while advances < 2 * n && height(i, (j + 1) % n) > height(i, j) {
            j = (j + 1) % n;
            advances += 1;
        }
        best = best.min(height(i, j));
    }
    Ok(best)
}

/// Andrew's monotone chain over sorted unique points; counter-clockwise, collinear removed.
fn convex_hull(points: &[[f64; 2]], work: &mut Work) -> ModelResult<Vec<[f64; 2]>> {
    let mut hull = work.vec::<[f64; 2]>(points.len().saturating_mul(2).max(1))?;
    if points.len() <= 1 {
        hull.extend_from_slice(points);
        return Ok(hull);
    }
    // Each pass pushes every point once and pops at most once per push: 2n per pass.
    work.step((points.len() as u64).saturating_mul(4))?;
    for (i, &p) in points.iter().enumerate() {
        if i as u64 % CHUNK == 0 {
            work.check()?;
        }
        while hull.len() >= 2 && orient(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    let lower = hull.len() + 1;
    for (i, &p) in points.iter().rev().skip(1).enumerate() {
        if i as u64 % CHUNK == 0 {
            work.check()?;
        }
        while hull.len() >= lower && orient(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop(); // the first point closes the chain
    Ok(hull)
}

/// Compute nominal volume/mass/centre of mass, support contact and balance margin.
/// Invalid, open, intersecting or unverified shells yield `uncertified` data, never an error;
/// errors are invalid options, budget exhaustion and cancellation only.
pub fn nominal_stability(
    asset: &ModelAsset,
    options: &StabilityOptions,
    work: &mut Work,
) -> ModelResult<StabilityReport> {
    let before = work.resident_bytes();
    let result = stability_inner(asset, options, work);
    if result.is_err() {
        // Every buffer this call admitted was dropped with the error; the caller's own
        // charges (below `before`) are untouched.
        let admitted = work.resident_bytes() - before;
        work.release(admitted);
    }
    result
}

fn stability_inner(
    asset: &ModelAsset,
    options: &StabilityOptions,
    work: &mut Work,
) -> ModelResult<StabilityReport> {
    let mut plane = validate(options)?;
    work.check()?;
    let resident_before = work.resident_bytes();
    let mut retained = 0_u64;
    let mut reasons = Reasons::new(work)?;
    let mut check_steps = 0_u64;
    let (shell_check, check_reserved) =
        run_check(asset, options, work, &mut retained, &mut check_steps)?;

    let multiple_bodies = shell_check.solid_shells.is_none_or(|n| n != 1);
    // `certified`: the nominal solid (volume, mass, centre) is established.
    // `rigid`: it may be treated as one rigid body for balance.
    let mut certified = shell_check.all_clear;
    let mut rigid = true;
    if !shell_check.all_clear {
        reasons.push(
            work,
            format_args!(
                "native check verdict {:?}: failed {:?}, unchecked {:?}; mass and balance are not certified",
                shell_check.verdict, shell_check.failed_checks, shell_check.unchecked_checks
            ),
        )?;
    } else if shell_check.shells_truncated {
        certified = false;
        reasons.push(
            work,
            format_args!("shell records truncated; solid/cavity nesting cannot be counted"),
        )?;
    } else if multiple_bodies && !options.assume_rigid_union {
        rigid = false;
        reasons.push(
            work,
            format_args!(
                "{} solid shells; rigid joining is not established, so balance is not evaluated (set assume_rigid_union to treat them as one body)",
                shell_check.solid_shells.unwrap_or(0)
            ),
        )?;
    }

    // Pass A: world bounds, lowest height and contact-corner count.
    let tol = options.contact_tolerance_mm;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut lowest = f64::INFINITY;
    let mut highest_contact = f64::NEG_INFINITY;
    let mut contact_corners = 0_u64;
    let mut finite = true;
    let mut meter = Meter { pending: 0 };
    for object in &asset.objects {
        let mesh = &asset.meshes[object.mesh];
        for triangle in &mesh.triangles {
            meter.tick(work)?;
            for &index in triangle {
                let w = apply(&object.transform, mesh.positions[index as usize]);
                if !finite3(w) {
                    finite = false;
                    continue;
                }
                for k in 0..3 {
                    lo[k] = lo[k].min(w[k]);
                    hi[k] = hi[k].max(w[k]);
                }
                let h = dot(sub(w, plane.point), plane.up);
                lowest = lowest.min(h);
                if h.abs() <= tol {
                    contact_corners += 1;
                    highest_contact = highest_contact.max(h);
                }
            }
        }
    }
    meter.finish(work)?;
    if !finite {
        certified = false;
        reasons.push(work, format_args!("a world corner is not finite"))?;
    }
    let penetrates = lowest < -tol;
    let floating = contact_corners == 0;
    if penetrates {
        reasons.push(
            work,
            format_args!(
                "a corner lies {:.6} mm below the support plane (tolerance {tol}); the body penetrates the support",
                -lowest
            ),
        )?;
    } else if floating && finite {
        reasons.push(
            work,
            format_args!(
                "no corner within {tol} mm of the support plane; lowest height {lowest:.6} mm"
            ),
        )?;
    }
    let collect = finite && !penetrates && !floating;

    // Pass B: signed-volume integral (only when certifiable) and contact points.
    let origin: [f64; 3] = std::array::from_fn(|k| lo[k] + (hi[k] - lo[k]) / 2.0);
    let lift = dot(sub(origin, plane.point), plane.up);
    plane.anchor = std::array::from_fn(|k| origin[k] - lift * plane.up[k]);
    let mut points = if collect {
        let n = usize::try_from(contact_corners)
            .map_err(|_| budget("limits.max_bytes", "Contact count is not addressable"))?;
        Some(work.vec::<[f64; 2]>(n)?)
    } else {
        None
    };
    let mut v6 = Sum::default();
    let mut m6 = [Sum::default(); 3];
    let (mut abs_v6, mut abs_m6) = (Sum::default(), Sum::default());
    if certified || points.is_some() {
        for object in &asset.objects {
            let mesh = &asset.meshes[object.mesh];
            for triangle in &mesh.triangles {
                meter.tick(work)?;
                let w = triangle.map(|i| apply(&object.transform, mesh.positions[i as usize]));
                if let Some(points) = points.as_mut() {
                    for &c in &w {
                        // Same height test as pass A, so the count matches the reservation.
                        if dot(sub(c, plane.point), plane.up).abs() <= tol {
                            // (c − origin)·u equals (c − anchor)·u: anchor − origin ∥ up.
                            let e = sub(c, origin);
                            points.push([dot(e, plane.u), dot(e, plane.v)]);
                        }
                    }
                }
                if certified {
                    let [a, b, c] = w.map(|p| sub(p, origin));
                    let t = dot(a, cross(b, c));
                    let s = [a[0] + b[0] + c[0], a[1] + b[1] + c[1], a[2] + b[2] + c[2]];
                    v6.add(t);
                    abs_v6.add(t.abs());
                    abs_m6.add(t.abs() * norm(s));
                    for k in 0..3 {
                        m6[k].add(t * s[k]);
                    }
                }
            }
        }
        meter.finish(work)?;
    }

    let eps = f64::EPSILON;
    let mut nominal = None;
    // COM relative to `origin`, kept unrounded by the world coordinate for projection.
    let mut com_offset = [0.0; 3];
    if certified {
        let (v6, abs_v6, abs_m6) = (v6.value(), abs_v6.value(), abs_m6.value());
        let volume = v6 / 6.0;
        let offset = m6.map(|m| m.value() / (4.0 * v6));
        let com: [f64; 3] = std::array::from_fn(|k| origin[k] + offset[k]);
        let volume_err = 16.0 * eps * abs_v6 / 6.0;
        let com_err = (16.0 * eps * abs_m6) / (4.0 * v6.abs())
            + norm(offset) * 16.0 * eps * abs_v6 / v6.abs();
        let agree = shell_check.shell_signed_volume_sum_mm3.is_some_and(|s| {
            (volume - s).abs() <= ESTIMATOR_AGREEMENT * (abs_v6 / 6.0).max(s.abs())
        });
        // Every derived value below is required finite; `nominal` stays None otherwise, which
        // is what `certified_solid` reports.
        if !(volume.is_finite()
            && volume > 0.0
            && finite3(com)
            && volume_err.is_finite()
            && com_err.is_finite())
        {
            reasons.push(
                work,
                format_args!(
                    "signed-volume integral {volume} mm³ or its centre/rounding estimate is not finite and positive"
                ),
            )?;
        } else if !agree {
            reasons.push(
                work,
                format_args!(
                    "estimator disagreement: integral {volume} mm³ vs checker shell sum {:?} mm³",
                    shell_check.shell_signed_volume_sum_mm3
                ),
            )?;
        } else if let Some(mass_g) =
            Some(volume * options.density_g_per_cm3 / 1000.0).filter(|m| m.is_finite() && *m > 0.0)
        {
            com_offset = offset;
            nominal = Some(NominalMass {
                volume_mm3: volume,
                density_g_per_cm3: options.density_g_per_cm3,
                // 1 cm³ = 1000 mm³.
                mass_g,
                centre_of_mass_mm: com,
                volume_rounding_estimate_mm3: volume_err,
                com_rounding_estimate_mm: com_err,
                absolute_tetra_volume_sum_mm3: abs_v6 / 6.0,
            });
        } else {
            reasons.push(
                work,
                format_args!(
                    "derived mass {volume} mm³ × {} g/cm³ is not a finite positive number; the solid is not certified",
                    options.density_g_per_cm3
                ),
            )?;
        }
    }

    // Contact hull.
    let mut contact = None;
    let mut hull_for_balance = None;
    if let Some(mut pts) = points {
        work.step(
            (pts.len() as u64).saturating_mul(u64::from(usize::BITS - pts.len().leading_zeros())),
        )?;
        pts.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        work.step(pts.len() as u64)?; // dedup
        pts.dedup();
        let unique = pts.len() as u64;
        let hull = convex_hull(&pts, work)?;
        release_vec(work, pts);
        let kind = match hull.len() {
            1 => HullKind::Point,
            2 => HullKind::Segment,
            _ => HullKind::Polygon,
        };
        work.step(hull.len() as u64)?; // area
        let area = polygon_area(&hull);
        // lowest is itself a contact corner here (no penetration, at least one contact).
        let spread = (highest_contact - lowest).max(0.0);
        let width = if hull.len() >= 3 {
            Some(min_width(&hull, work)?)
        } else {
            None
        };
        let keep = hull.len().min(work.limits().max_samples);
        work.step(keep as u64)?; // reported vertices
        let mut vertices = work.vec::<[f64; 3]>(keep)?;
        retained += (vertices.capacity() * size_of::<[f64; 3]>()) as u64;
        vertices.extend(hull[..keep].iter().map(|&p| to_world(&plane, p)));
        contact = Some(Contact {
            contact_corners,
            unique_points: unique,
            hull_kind: kind,
            hull_vertex_count: hull.len() as u64,
            hull_vertices_mm: vertices,
            hull_truncated: keep < hull.len(),
            hull_area_mm2: area,
            lowest_height_mm: lowest,
            highest_contact_height_mm: highest_contact,
            contact_height_spread_mm: spread,
            hull_min_width_mm: width,
            plane_u: plane.u,
            plane_v: plane.v,
        });
        hull_for_balance = Some((hull, spread, width));
    }

    let mut balance = None;
    let mut status = StabilityStatus::Uncertified;
    if let (Some(n), Some((hull, spread, width)), true) = (&nominal, &hull_for_balance, rigid) {
        // In-plane coordinates relative to the anchor, from the unrounded COM offset.
        let p = [dot(com_offset, plane.u), dot(com_offset, plane.v)];
        let height = dot(sub(n.centre_of_mass_mm, plane.point), plane.up);
        // margin (distance to every edge) and coordinate-scale traversals
        work.step((hull.len() as u64).saturating_mul(2))?;
        let (margin, (i, j)) = hull_margin(hull, p);
        let scale = hull.iter().fold(p[0].abs().max(p[1].abs()), |m, q| {
            m.max(q[0].abs()).max(q[1].abs())
        });
        let rounding = n.com_rounding_estimate_mm + 8.0 * eps * scale;
        // Point and segment supports are never classed stable, and tilt about a segment is
        // already unconstrained, so the term applies to polygon supports.
        let contact_term = match width {
            _ if *spread == 0.0 => 0.0,
            Some(w) if *w > 0.0 => height.max(0.0) * spread / w,
            _ => 0.0,
        };
        let uncertainty = rounding + contact_term;
        let projected = to_world(&plane, p);
        let edge = [to_world(&plane, hull[i]), to_world(&plane, hull[j])];
        let contact_finite = contact.as_ref().is_some_and(|c| {
            c.hull_area_mm2.is_finite()
                && c.hull_min_width_mm.is_none_or(f64::is_finite)
                && c.contact_height_spread_mm.is_finite()
        });
        // Nothing is classified from a non-finite derived value.
        if !(contact_finite
            && [margin, height, rounding, contact_term, uncertainty]
                .iter()
                .all(|x| x.is_finite())
            && finite3(projected)
            && finite3(edge[0])
            && finite3(edge[1]))
        {
            reasons.push(
                work,
                format_args!(
                    "derived contact/balance values are not all finite (margin {margin}, height {height}, uncertainty {uncertainty}); balance is not classified"
                ),
            )?;
        } else {
            status = match (hull.len() >= 3, margin) {
                (true, m) if m > uncertainty => StabilityStatus::NominallyStable,
                (_, m) if m >= -uncertainty => StabilityStatus::Marginal,
                _ => StabilityStatus::NominallyUnstable,
            };
            if status == StabilityStatus::Marginal && hull.len() < 3 {
                reasons.push(
                    work,
                    format_args!(
                        "support is a point or line: the projected centre lies on it, so any perturbation tips the body"
                    ),
                )?;
            }
            let tip = (status == StabilityStatus::NominallyStable && height > 0.0)
                .then(|| margin.atan2(height).to_degrees());
            balance = Some(Balance {
                projected_com_mm: projected,
                com_height_mm: height,
                margin_mm: margin,
                margin_uncertainty_mm: uncertainty,
                rounding_uncertainty_mm: rounding,
                contact_approximation_mm: contact_term,
                nearest_hull_edge_mm: edge,
                tip_angle_deg: tip,
                required_margin_mm: options.required_margin_mm,
                meets_required_margin: options
                    .required_margin_mm
                    .map(|r| margin - uncertainty >= r),
            });
        }
    }
    if let Some((hull, _, _)) = hull_for_balance {
        release_vec(work, hull);
    }
    let mut assumptions = work.vec::<&'static str>(ASSUMPTIONS.len())?;
    let mut does_not_establish = work.vec::<&'static str>(DOES_NOT_ESTABLISH.len())?;
    retained += ((assumptions.capacity() + does_not_establish.capacity())
        * size_of::<&'static str>()) as u64;
    assumptions.extend_from_slice(&ASSUMPTIONS);
    does_not_establish.extend_from_slice(&DOES_NOT_ESTABLISH);
    work.check()?;
    retained += reasons.bytes;
    debug_assert_eq!(work.resident_bytes() - resident_before, retained);
    Ok(StabilityReport {
        schema: STABILITY_SCHEMA,
        frame: "world_mm",
        method: "signed tetrahedra over stored winding (bounding-box-centred, compensated sums); native FM04 world-scope check with intersections; convex hull of contact corners",
        status,
        certified_solid: nominal.is_some(),
        certified_balance: balance.is_some(),
        reasons: reasons.items,
        reasons_total: reasons.total,
        shell_check,
        nominal,
        contact,
        balance,
        assumptions,
        does_not_establish,
        work: StabilityWork {
            steps: work.steps(),
            peak_bytes: work.peak_bytes(),
            check_reserved_bytes: check_reserved,
            check_observed_steps: check_steps,
            retained_bytes: retained,
        },
    })
}

fn to_world(plane: &Plane, p: [f64; 2]) -> [f64; 3] {
    std::array::from_fn(|k| plane.anchor[k] + p[0] * plane.u[k] + p[1] * plane.v[k])
}

/// Shoelace area anchored at the first vertex: every cross product is of edge vectors
/// relative to hull[0], so large absolute coordinates cannot cancel a small true area.
fn polygon_area(hull: &[[f64; 2]]) -> f64 {
    if hull.len() < 3 {
        return 0.0;
    }
    let o = hull[0];
    (1..hull.len() - 1)
        .map(|i| {
            let (a, b) = (hull[i], hull[i + 1]);
            (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
        })
        .sum::<f64>()
        / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::measure::MeasureLimits;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelObject};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Outward (counter-clockwise seen from outside) box faces over corner i = (x bit0, y bit1,
    /// z bit2); every normal was derived by hand from the corner cross products.
    const BOX: [[u32; 3]; 12] = [
        [0, 2, 1],
        [1, 2, 3],
        [4, 5, 6],
        [5, 7, 6],
        [0, 1, 4],
        [1, 5, 4],
        [2, 6, 3],
        [3, 6, 7],
        [0, 4, 2],
        [2, 4, 6],
        [1, 3, 5],
        [3, 7, 5],
    ];

    fn add_box(
        positions: &mut Vec<[f64; 3]>,
        triangles: &mut Vec<[u32; 3]>,
        lo: [f64; 3],
        hi: [f64; 3],
        outward: bool,
    ) {
        let base = positions.len() as u32;
        positions.extend((0..8).map(|i| {
            [
                if i & 1 == 0 { lo[0] } else { hi[0] },
                if i & 2 == 0 { lo[1] } else { hi[1] },
                if i & 4 == 0 { lo[2] } else { hi[2] },
            ]
        }));
        triangles.extend(BOX.iter().map(|t| {
            let t = if outward { *t } else { [t[0], t[2], t[1]] };
            t.map(|v| v + base)
        }));
    }
    fn mesh(positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
        let n = triangles.len();
        Mesh {
            id: "m".into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }
    }
    fn asset(mesh: Mesh, transforms: &[Matrix4]) -> ModelAsset {
        ModelAsset {
            meshes: vec![mesh],
            objects: transforms
                .iter()
                .enumerate()
                .map(|(i, &transform)| ModelObject {
                    id: format!("o{i}"),
                    name: format!("o{i}"),
                    mesh: 0,
                    transform,
                })
                .collect(),
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }
    fn boxes(list: &[([f64; 3], [f64; 3], bool)], transform: Matrix4) -> ModelAsset {
        let (mut p, mut t) = (Vec::new(), Vec::new());
        for &(lo, hi, outward) in list {
            add_box(&mut p, &mut t, lo, hi, outward);
        }
        asset(mesh(p, t), &[transform])
    }
    fn bed() -> StabilityOptions {
        StabilityOptions {
            density_g_per_cm3: 1.25,
            support: SupportPlane {
                point_mm: [0.0; 3],
                up: [0.0, 0.0, 1.0],
            },
            contact_tolerance_mm: 1e-9,
            required_margin_mm: None,
            assume_rigid_union: false,
            check: CheckLimits::default(),
            intersections: IntersectionOptions::default(),
        }
    }
    /// Runs and asserts every transient charge was released: only the report stays charged.
    fn run(asset: &ModelAsset, options: &StabilityOptions) -> StabilityReport {
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let report = nominal_stability(asset, options, &mut work).unwrap();
        assert_eq!(work.resident_bytes(), report.work.retained_bytes);
        assert!(report.work.peak_bytes >= report.work.check_reserved_bytes);
        report
    }
    fn near(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() <= tol,
            "{actual} vs {expected} (tol {tol})"
        );
    }
    fn near3(actual: [f64; 3], expected: [f64; 3], tol: f64) {
        for k in 0..3 {
            near(actual[k], expected[k], tol);
        }
    }
    fn nominal(r: &StabilityReport) -> &NominalMass {
        r.nominal
            .as_ref()
            .unwrap_or_else(|| panic!("uncertified: {:?}", r.reasons))
    }
    fn balance(r: &StabilityReport) -> &Balance {
        r.balance
            .as_ref()
            .unwrap_or_else(|| panic!("no balance: {:?}", r.reasons))
    }
    fn rot_x_90() -> Matrix4 {
        // y' = -z, z' = y (exact).
        [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }
    fn rot_y(deg: f64) -> Matrix4 {
        // x' = x c - z s, z' = x s + z c.
        let (s, c) = deg.to_radians().sin_cos();
        [
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    #[test]
    fn box_volume_mass_centre_contact_margin_and_tip_angle_are_analytical() {
        let r = run(
            &boxes(&[([0.0; 3], [20.0, 10.0, 40.0], true)], IDENTITY),
            &bed(),
        );
        let n = nominal(&r);
        near(n.volume_mm3, 8000.0, 1e-9);
        near(n.mass_g, 10.0, 1e-12); // 8 cm³ × 1.25 g/cm³
        near3(n.centre_of_mass_mm, [10.0, 5.0, 20.0], 1e-12);
        assert!(n.volume_rounding_estimate_mm3 > 0.0 && n.com_rounding_estimate_mm > 0.0);
        let c = r.contact.as_ref().unwrap();
        assert_eq!((c.hull_kind, c.hull_vertex_count), (HullKind::Polygon, 4));
        near(c.hull_area_mm2, 200.0, 1e-9);
        let b = balance(&r);
        near(b.margin_mm, 5.0, 1e-9);
        near(b.com_height_mm, 20.0, 1e-12);
        near(
            b.tip_angle_deg.unwrap(),
            (5.0_f64 / 20.0).atan().to_degrees(),
            1e-9,
        );
        // The nearest edge is a long side (y = 0 or y = 10).
        let e = b.nearest_hull_edge_mm;
        assert!(e[0][1] == e[1][1] && (e[0][1].abs() < 1e-12 || (e[0][1] - 10.0).abs() < 1e-12));
        assert_eq!(r.status, StabilityStatus::NominallyStable);
        assert!(r.certified_solid);
        assert_eq!(
            (r.shell_check.solid_shells, r.shell_check.cavity_shells),
            (Some(1), Some(0))
        );
        near(
            r.shell_check.shell_signed_volume_sum_mm3.unwrap(),
            8000.0,
            1e-6,
        );
        assert!(r.assumptions.len() == ASSUMPTIONS.len() && !r.does_not_establish.is_empty());
    }

    #[test]
    fn right_tetrahedron_on_its_base_matches_closed_forms() {
        let (a, b, c) = (12.0, 12.0, 9.0);
        let p = vec![[0.0; 3], [a, 0.0, 0.0], [0.0, b, 0.0], [0.0, 0.0, c]];
        let t = vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
        let r = run(&asset(mesh(p, t), &[IDENTITY]), &bed());
        let n = nominal(&r);
        near(n.volume_mm3, a * b * c / 6.0, 1e-9);
        near3(n.centre_of_mass_mm, [a / 4.0, b / 4.0, c / 4.0], 1e-12);
        let contact = r.contact.as_ref().unwrap();
        assert_eq!(contact.hull_vertex_count, 3);
        near(contact.hull_area_mm2, a * b / 2.0, 1e-9);
        // Distances to x=0 and y=0 are 3; to the hypotenuse 0.5/sqrt(2/144) ≈ 4.243.
        let hyp = 0.5 / (1.0 / (a * a) + 1.0 / (b * b)).sqrt();
        assert!(hyp > 3.0);
        let bal = balance(&r);
        near(bal.margin_mm, 3.0, 1e-9);
        near(
            bal.tip_angle_deg.unwrap(),
            (3.0_f64 / 2.25).atan().to_degrees(),
            1e-9,
        );
        assert_eq!(r.status, StabilityStatus::NominallyStable);
    }

    #[test]
    fn inward_cavity_subtracts_and_shifts_the_centre_but_an_outward_cavity_cannot_certify() {
        let outer = ([0.0; 3], [20.0; 3], true);
        let cavity = ([2.0, 2.0, 2.0], [8.0, 18.0, 18.0], false); // 6 × 16 × 16 = 1536
        let r = run(&boxes(&[outer, cavity], IDENTITY), &bed());
        let n = nominal(&r);
        let volume = 8000.0 - 1536.0;
        let x = (8000.0 * 10.0 - 1536.0 * 5.0) / volume;
        near(n.volume_mm3, volume, 1e-9);
        near3(n.centre_of_mass_mm, [x, 10.0, 10.0], 1e-9);
        assert_eq!(
            (r.shell_check.solid_shells, r.shell_check.cavity_shells),
            (Some(1), Some(1))
        );
        // Nearest edge is x = 20: margin 20 - x (< 10 on the y edges).
        near(balance(&r).margin_mm, 20.0 - x, 1e-9);
        assert_eq!(r.status, StabilityStatus::NominallyStable);

        let wrong = (cavity.0, cavity.1, true);
        let r = run(&boxes(&[outer, wrong], IDENTITY), &bed());
        assert!(!r.certified_solid && r.nominal.is_none() && r.balance.is_none());
        assert_eq!(r.status, StabilityStatus::Uncertified);
        assert!(
            r.shell_check
                .failed_checks
                .contains(&CheckName::ShellOrientation)
        );
        // Contact geometry is still reported as data; it certifies nothing.
        near(r.contact.as_ref().unwrap().hull_area_mm2, 400.0, 1e-9);
    }

    #[test]
    fn instance_transforms_are_applied_once_in_world_frame() {
        let body = [([0.0; 3], [20.0, 10.0, 40.0], true)];
        // Laid on its 20 × 40 face: y' = -z, z' = y.
        let r = run(&boxes(&body, rot_x_90()), &bed());
        near(nominal(&r).volume_mm3, 8000.0, 1e-9);
        near3(nominal(&r).centre_of_mass_mm, [10.0, -20.0, 5.0], 1e-12);
        near(balance(&r).margin_mm, 10.0, 1e-9);
        near(
            balance(&r).tip_angle_deg.unwrap(),
            (10.0_f64 / 5.0).atan().to_degrees(),
            1e-9,
        );

        // Tilted 30° about y: only the x=0, z=0 edge touches, a segment; the projected
        // centre x' = 10 cos30 - 20 sin30 ≈ -1.34 lies off it.
        let r = run(&boxes(&body, rot_y(30.0)), &bed());
        let (s, c) = 30.0_f64.to_radians().sin_cos();
        let off = 10.0 * c - 20.0 * s;
        assert_eq!(r.contact.as_ref().unwrap().hull_kind, HullKind::Segment);
        near(nominal(&r).volume_mm3, 8000.0, 1e-9);
        near(balance(&r).margin_mm, -off.abs(), 1e-9);
        assert!(balance(&r).tip_angle_deg.is_none());
        assert_eq!(r.status, StabilityStatus::NominallyUnstable);
    }

    #[test]
    fn mirrored_instance_needs_world_outward_winding() {
        let mut mirror = IDENTITY;
        mirror[0][0] = -1.0;
        mirror[0][3] = 20.0;
        // Reversed local winding + reflection = outward world winding: certified.
        let r = run(
            &boxes(&[([0.0; 3], [20.0, 10.0, 40.0], false)], mirror),
            &bed(),
        );
        near(nominal(&r).volume_mm3, 8000.0, 1e-9);
        near3(nominal(&r).centre_of_mass_mm, [10.0, 5.0, 20.0], 1e-12);
        assert_eq!(r.status, StabilityStatus::NominallyStable);
        // Outward local winding under a reflection is an inverted world shell.
        let r = run(
            &boxes(&[([0.0; 3], [20.0, 10.0, 40.0], true)], mirror),
            &bed(),
        );
        assert!(r.nominal.is_none());
        assert_eq!(r.status, StabilityStatus::Uncertified);
        assert!(
            r.shell_check
                .failed_checks
                .contains(&CheckName::ShellOrientation)
        );
    }

    #[test]
    fn knife_edge_prism_with_centre_over_its_line_is_marginal() {
        // Triangle (-5,10), (5,10), (0,0) in xz, extruded y in [0,10]; apex edge on the bed.
        let p = vec![
            [-5.0, 0.0, 10.0],
            [5.0, 0.0, 10.0],
            [0.0, 0.0, 0.0],
            [-5.0, 10.0, 10.0],
            [5.0, 10.0, 10.0],
            [0.0, 10.0, 0.0],
        ];
        let t = vec![
            [0, 2, 1],
            [3, 4, 5],
            [0, 1, 4],
            [0, 4, 3],
            [1, 2, 5],
            [1, 5, 4],
            [0, 3, 5],
            [0, 5, 2],
        ];
        let r = run(&asset(mesh(p, t), &[IDENTITY]), &bed());
        near(nominal(&r).volume_mm3, 500.0, 1e-9);
        near3(nominal(&r).centre_of_mass_mm, [0.0, 5.0, 20.0 / 3.0], 1e-12);
        assert_eq!(r.contact.as_ref().unwrap().hull_kind, HullKind::Segment);
        let b = balance(&r);
        assert!(b.margin_mm.abs() <= b.margin_uncertainty_mm, "{b:?}");
        assert!(b.tip_angle_deg.is_none());
        assert_eq!(r.status, StabilityStatus::Marginal);
    }

    #[test]
    fn floating_penetrating_and_open_bodies_cannot_certify_balance() {
        let floating = run(
            &boxes(&[([0.0, 0.0, 1.0], [10.0, 10.0, 11.0], true)], IDENTITY),
            &bed(),
        );
        assert!(floating.nominal.is_some()); // the solid itself is fine
        assert!(floating.contact.is_none() && floating.balance.is_none());
        assert_eq!(floating.status, StabilityStatus::Uncertified);

        let sunk = run(
            &boxes(&[([0.0, 0.0, -1.0], [10.0, 10.0, 9.0], true)], IDENTITY),
            &bed(),
        );
        assert!(sunk.contact.is_none() && sunk.balance.is_none());
        assert_eq!(sunk.status, StabilityStatus::Uncertified);
        assert!(sunk.reasons.iter().any(|r| r.contains("penetrates")));

        // Open box: the two top triangles removed.
        let (mut p, mut t) = (Vec::new(), Vec::new());
        add_box(&mut p, &mut t, [0.0; 3], [10.0; 3], true);
        t.drain(2..4);
        let open = run(&asset(mesh(p, t), &[IDENTITY]), &bed());
        assert!(!open.certified_solid && open.nominal.is_none() && open.balance.is_none());
        assert_eq!(open.status, StabilityStatus::Uncertified);
        assert!(
            open.shell_check
                .failed_checks
                .contains(&CheckName::BoundaryEdges)
        );
        near(open.contact.as_ref().unwrap().hull_area_mm2, 100.0, 1e-9);
    }

    #[test]
    fn separate_solids_need_explicit_rigid_union_and_overlaps_cannot_certify() {
        let pair = [
            ([0.0; 3], [10.0; 3], true),
            ([30.0, 0.0, 0.0], [40.0, 10.0, 10.0], true),
        ];
        let r = run(&boxes(&pair, IDENTITY), &bed());
        assert_eq!(r.shell_check.solid_shells, Some(2));
        near(nominal(&r).volume_mm3, 2000.0, 1e-9); // mass is still established
        assert!(r.balance.is_none());
        assert_eq!(r.status, StabilityStatus::Uncertified);

        let union = StabilityOptions {
            assume_rigid_union: true,
            ..bed()
        };
        let r = run(&boxes(&pair, IDENTITY), &union);
        near3(nominal(&r).centre_of_mass_mm, [20.0, 5.0, 5.0], 1e-12);
        near(r.contact.as_ref().unwrap().hull_area_mm2, 400.0, 1e-9);
        near(balance(&r).margin_mm, 5.0, 1e-9);
        assert_eq!(r.status, StabilityStatus::NominallyStable);

        let overlap = [
            ([0.0; 3], [10.0; 3], true),
            ([5.0, 5.0, 0.0], [15.0, 15.0, 10.0], true),
        ];
        let r = run(&boxes(&overlap, IDENTITY), &union);
        assert!(r.nominal.is_none());
        assert_eq!(r.status, StabilityStatus::Uncertified);
        assert!(!r.shell_check.all_clear);
    }

    #[test]
    fn contact_tolerance_is_a_declared_approximation_in_the_margin_uncertainty() {
        // Box 20 × 10 × 40 with bottom corner (20, 10, 0) raised by 0.8 µm.
        let (mut p, mut t) = (Vec::new(), Vec::new());
        add_box(&mut p, &mut t, [0.0; 3], [20.0, 10.0, 40.0], true);
        let raise = 8e-4;
        p[3][2] = raise;
        let body = asset(mesh(p, t), &[IDENTITY]);

        // Tolerance 1 µm: the raised corner counts as touching; the hull stays the rectangle.
        let loose = StabilityOptions {
            contact_tolerance_mm: 1e-3,
            ..bed()
        };
        let r = run(&body, &loose);
        assert!(r.certified_solid && r.certified_balance);
        let c = r.contact.as_ref().unwrap();
        assert_eq!(c.hull_vertex_count, 4);
        near(c.contact_height_spread_mm, raise, 1e-15);
        near(c.hull_min_width_mm.unwrap(), 10.0, 1e-9);
        let b = balance(&r);
        near(
            b.contact_approximation_mm,
            b.com_height_mm * raise / 10.0,
            1e-12,
        );
        assert!(b.contact_approximation_mm > 100.0 * b.rounding_uncertainty_mm);
        near(
            b.margin_uncertainty_mm,
            b.rounding_uncertainty_mm + b.contact_approximation_mm,
            1e-15,
        );
        assert_eq!(r.status, StabilityStatus::NominallyStable);
        // The requirement is judged against the total uncertainty, not rounding alone.
        let edge = StabilityOptions {
            required_margin_mm: Some(b.margin_mm - b.rounding_uncertainty_mm),
            ..loose.clone()
        };
        assert_eq!(
            run(&body, &edge).balance.unwrap().meets_required_margin,
            Some(false)
        );

        // Tolerance 0.1 µm: that corner is excluded; the support becomes the triangle whose
        // hypotenuse passes (to first order) through the projected centre.
        let strict = StabilityOptions {
            contact_tolerance_mm: 1e-4,
            ..bed()
        };
        let r = run(&body, &strict);
        let c = r.contact.as_ref().unwrap();
        assert_eq!((c.hull_vertex_count, c.contact_height_spread_mm), (3, 0.0));
        let b = balance(&r);
        assert_eq!(b.contact_approximation_mm, 0.0);
        assert!(b.margin_mm.abs() < 1e-3, "{b:?}");

        // Flat contact: the approximation term is exactly zero.
        let flat = run(
            &boxes(&[([0.0; 3], [20.0, 10.0, 40.0], true)], IDENTITY),
            &loose,
        );
        assert_eq!(balance(&flat).contact_approximation_mm, 0.0);
    }

    #[test]
    fn solid_certification_is_distinct_from_balance_certification() {
        // Floating: the solid is certified, the balance is not.
        let floating = run(
            &boxes(&[([0.0, 0.0, 1.0], [10.0, 10.0, 11.0], true)], IDENTITY),
            &bed(),
        );
        assert!(floating.certified_solid && !floating.certified_balance);
        // Tilted onto an edge: balance is certified and its verdict is unstable.
        let tilted = run(
            &boxes(&[([0.0; 3], [20.0, 10.0, 40.0], true)], rot_y(30.0)),
            &bed(),
        );
        assert!(tilted.certified_solid && tilted.certified_balance);
        assert_eq!(tilted.status, StabilityStatus::NominallyUnstable);
    }

    /// Review finding 5: the native check's observed work is debited once to the shared steps;
    /// its aggregate exhaustion and a zero allowance are budget errors.
    #[test]
    fn native_check_observed_work_is_debited_to_shared_steps() {
        let body = boxes(&[([0.0; 3], [20.0, 10.0, 40.0], true)], IDENTITY);
        let limits = MeasureLimits::default();
        let r = run(&body, &bed());
        // Topology alone visits every one of the 12 triangles.
        assert!(r.work.check_observed_steps >= 12);
        // Observed check work + this kernel's two triangle passes are all in the shared count.
        assert!(r.work.steps >= r.work.check_observed_steps + 2 * 12);
        assert!(r.work.steps <= limits.max_work_steps);
        assert_eq!(r.status, StabilityStatus::NominallyStable);

        let own = own_step_estimate(12);
        // Nothing left after this kernel's own reserve: refused before the check runs.
        // Three steps left: the hook exhausts its aggregate; still a budget error, not data.
        for spare in [0, 3] {
            let starved = MeasureLimits {
                max_work_steps: own + spare,
                ..MeasureLimits::default()
            };
            let mut work = Work::new(&starved).unwrap();
            let e = nominal_stability(&body, &bed(), &mut work).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.field.as_deref()),
                ("measure_budget_exceeded", Some("limits.max_work_steps")),
                "spare {spare}: {}",
                e.message
            );
            assert_eq!(work.resident_bytes(), 0);
            assert!(work.steps() <= starved.max_work_steps);
        }
    }

    /// Review finding 6: a resource-stopped source check is a budget error, never an
    /// `uncertified` result; a located defect stays data even under partial coverage.
    #[test]
    fn resource_stopped_check_is_an_error_but_a_located_defect_is_data() {
        let body = boxes(&[([0.0; 3], [10.0; 3], true)], IDENTITY);
        let limits = MeasureLimits::default();
        let mut few_triangles = bed();
        few_triangles.check.max_triangles = 5;
        let mut few_candidates = bed();
        few_candidates.intersections.limits.max_candidate_tests = 1;
        for options in [&few_triangles, &few_candidates] {
            let mut work = Work::new(&limits).unwrap();
            let e = nominal_stability(&body, options, &mut work).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.field.as_deref()),
                ("measure_budget_exceeded", Some("check"))
            );
            assert_eq!(work.resident_bytes(), 0);
        }
        // Bytes: 2 KiB leaves the checker below its own preflight for 12 triangles.
        let bytes = MeasureLimits {
            max_bytes: 2048,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&bytes).unwrap();
        let e = nominal_stability(&body, &bed(), &mut work).unwrap_err();
        assert_eq!(e.code, "measure_budget_exceeded");

        // Open box with the same starved intersection child: boundary edges are located
        // findings, so this is uncertified DATA, not a budget error.
        let (mut p, mut t) = (Vec::new(), Vec::new());
        add_box(&mut p, &mut t, [0.0; 3], [10.0; 3], true);
        t.drain(2..4);
        let r = run(&asset(mesh(p, t), &[IDENTITY]), &few_candidates);
        assert_eq!(r.status, StabilityStatus::Uncertified);
        assert!(!r.certified_solid);
        assert!(
            r.shell_check
                .failed_checks
                .contains(&CheckName::BoundaryEdges)
        );
    }

    /// Root counterexample: unanchored shoelace terms at 1e12 mm are ~1e24 and cancel a true
    /// 100 mm² area. The anchored form is exact here (all coordinates are exact integers).
    #[test]
    fn polygon_area_is_anchored_far_from_the_origin() {
        let far = 1e12;
        let square = [
            [far, far],
            [far + 10.0, far],
            [far + 10.0, far + 10.0],
            [far, far + 10.0],
        ];
        assert_eq!(polygon_area(&square), 100.0);
        assert_eq!(polygon_area(&square[..2]), 0.0);
    }

    #[test]
    fn cube_translated_to_1e12_keeps_analytical_contact_and_balance() {
        let mut far = IDENTITY;
        far[0][3] = 1e12;
        far[1][3] = 1e12;
        let r = run(&boxes(&[([0.0; 3], [10.0; 3], true)], far), &bed());
        let n = nominal(&r);
        near(n.volume_mm3, 1000.0, 1e-9);
        near3(n.centre_of_mass_mm, [1e12 + 5.0, 1e12 + 5.0, 5.0], 1e-3);
        let c = r.contact.as_ref().unwrap();
        assert_eq!(c.hull_vertex_count, 4);
        near(c.hull_area_mm2, 100.0, 1e-9);
        near(c.hull_min_width_mm.unwrap(), 10.0, 1e-9);
        for v in &c.hull_vertices_mm {
            assert!(v[0] == 1e12 || v[0] == 1e12 + 10.0, "{v:?}");
            assert_eq!(v[2], 0.0);
        }
        let b = balance(&r);
        near(b.margin_mm, 5.0, 1e-9);
        near(b.com_height_mm, 5.0, 1e-9);
        assert!(b.rounding_uncertainty_mm < 1e-9, "{b:?}");
        assert_eq!(r.status, StabilityStatus::NominallyStable);
    }

    /// Review finding 7: hull traversals are step-charged.
    #[test]
    fn hull_and_calipers_charge_steps() {
        let square = [[0.0, 0.0], [0.0, 4.0], [2.0, 2.0], [4.0, 0.0], [4.0, 4.0]];
        let exact = MeasureLimits {
            max_work_steps: 20, // 4 × 5 points
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&exact).unwrap();
        let hull = convex_hull(&square, &mut work).unwrap();
        assert_eq!(work.steps(), 20);
        assert_eq!(
            min_width(&hull, &mut work).unwrap_err().field.as_deref(),
            Some("limits.max_work_steps")
        );
        let short = MeasureLimits {
            max_work_steps: 19,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&short).unwrap();
        assert_eq!(
            convex_hull(&square, &mut work)
                .unwrap_err()
                .field
                .as_deref(),
            Some("limits.max_work_steps")
        );
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let hull = convex_hull(&square, &mut work).unwrap();
        let before = work.steps();
        near(min_width(&hull, &mut work).unwrap(), 4.0, 1e-15);
        assert!(work.steps() > before);
    }

    /// Review finding 8: reasons are precharged and bounded before formatting; a derived mass
    /// that overflows cannot certify the solid.
    #[test]
    fn reasons_are_precharged_and_nonfinite_mass_is_uncertified() {
        let cap = (MAX_REASON_BYTES + '…'.len_utf8()) as u64;
        let slot = size_of::<String>() as u64;
        let limits = MeasureLimits {
            max_bytes: slot + cap - 1,
            max_examples: 1,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let mut reasons = Reasons::new(&mut work).unwrap();
        let e = reasons
            .push(
                &mut work,
                format_args!("{}", "x".repeat(4 * MAX_REASON_BYTES)),
            )
            .unwrap_err();
        assert_eq!(e.code, "measure_budget_exceeded");
        assert_eq!((work.resident_bytes(), reasons.items.len()), (slot, 0));

        let limits = MeasureLimits {
            max_examples: 1,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let mut reasons = Reasons::new(&mut work).unwrap();
        reasons
            .push(&mut work, format_args!("{}", "é".repeat(MAX_REASON_BYTES)))
            .unwrap();
        reasons.push(&mut work, format_args!("dropped")).unwrap();
        let text = &reasons.items[0];
        assert!(text.len() <= MAX_REASON_BYTES + '…'.len_utf8() && text.ends_with('…'));
        assert_eq!((reasons.items.len(), reasons.total), (1, 2));
        assert_eq!(work.resident_bytes(), reasons.bytes);

        let dense = StabilityOptions {
            density_g_per_cm3: f64::MAX,
            ..bed()
        };
        let r = run(&boxes(&[([0.0; 3], [10.0; 3], true)], IDENTITY), &dense);
        assert!(!r.certified_solid && !r.certified_balance);
        assert!(r.nominal.is_none());
        assert_eq!(r.status, StabilityStatus::Uncertified);
        assert!(r.reasons.iter().any(|t| t.contains("derived mass")));
    }

    #[test]
    fn required_margin_is_explicit_and_conservative() {
        let body = boxes(&[([0.0; 3], [20.0, 10.0, 40.0], true)], IDENTITY);
        for (required, meets) in [(4.0, true), (6.0, false)] {
            let options = StabilityOptions {
                required_margin_mm: Some(required),
                ..bed()
            };
            let b = run(&body, &options).balance.unwrap();
            assert_eq!(b.meets_required_margin, Some(meets));
            assert_eq!(b.required_margin_mm, Some(required));
        }
        assert_eq!(
            run(&body, &bed()).balance.unwrap().meets_required_margin,
            None
        );
    }

    #[test]
    fn invalid_options_budget_and_cancellation_are_errors_not_results() {
        let body = boxes(&[([0.0; 3], [10.0; 3], true)], IDENTITY);
        let limits = MeasureLimits::default();
        for (field, options) in [
            (
                "density_g_per_cm3",
                StabilityOptions {
                    density_g_per_cm3: 0.0,
                    ..bed()
                },
            ),
            (
                "density_g_per_cm3",
                StabilityOptions {
                    density_g_per_cm3: f64::NAN,
                    ..bed()
                },
            ),
            (
                "contact_tolerance_mm",
                StabilityOptions {
                    contact_tolerance_mm: -1.0,
                    ..bed()
                },
            ),
            (
                "required_margin_mm",
                StabilityOptions {
                    required_margin_mm: Some(f64::INFINITY),
                    ..bed()
                },
            ),
            (
                "support.up",
                StabilityOptions {
                    support: SupportPlane {
                        point_mm: [0.0; 3],
                        up: [0.0; 3],
                    },
                    ..bed()
                },
            ),
            (
                "support.point_mm",
                StabilityOptions {
                    support: SupportPlane {
                        point_mm: [f64::NAN, 0.0, 0.0],
                        up: [0.0, 0.0, 1.0],
                    },
                    ..bed()
                },
            ),
        ] {
            let mut work = Work::new(&limits).unwrap();
            let e = nominal_stability(&body, &options, &mut work).unwrap_err();
            assert_eq!(
                (e.code.as_str(), e.field.as_deref()),
                ("measure_invalid_input", Some(field))
            );
            assert_eq!(work.resident_bytes(), 0);
        }

        // Exhaustion is an error, never an empty or partial result.
        let tight = MeasureLimits {
            max_bytes: 256,
            max_examples: 1,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&tight).unwrap();
        work.admit(16).unwrap(); // a caller's own prior charge survives the error
        let e = nominal_stability(&body, &bed(), &mut work).unwrap_err();
        assert_eq!(e.code, "measure_budget_exceeded");
        assert_eq!(work.resident_bytes(), 16);
        assert!(work.peak_bytes() > 16);
        let steps = MeasureLimits {
            max_work_steps: 5,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&steps).unwrap();
        let e = nominal_stability(&body, &bed(), &mut work).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("limits.max_work_steps"));

        let flag = Arc::new(AtomicBool::new(false));
        let cancel = MeasureLimits {
            cancellation: Some(flag.clone()),
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&cancel).unwrap();
        flag.store(true, Ordering::Relaxed);
        let e = nominal_stability(&body, &bed(), &mut work).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("measure_cancelled", 130));
    }

    #[test]
    fn options_are_strict_and_explicit() {
        let json = serde_json::json!({
            "density_g_per_cm3": 1.24,
            "support": {"point_mm": [0, 0, 0], "up": [0, 0, 1]},
            "contact_tolerance_mm": 0.001
        });
        let parsed: StabilityOptions = serde_json::from_value(json.clone()).unwrap();
        assert!(!parsed.assume_rigid_union && parsed.required_margin_mm.is_none());
        for missing in ["density_g_per_cm3", "support", "contact_tolerance_mm"] {
            let mut j = json.clone();
            j.as_object_mut().unwrap().remove(missing);
            assert!(
                serde_json::from_value::<StabilityOptions>(j).is_err(),
                "{missing}"
            );
        }
        let mut j = json;
        j["density"] = serde_json::json!(1.0);
        assert!(serde_json::from_value::<StabilityOptions>(j).is_err());
    }

    #[test]
    fn hull_and_margin_helpers_handle_degenerate_and_collinear_inputs() {
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let line = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [3.0, 0.0]];
        let hull = convex_hull(&line, &mut work).unwrap();
        assert_eq!(hull.as_slice(), &[[0.0, 0.0], [3.0, 0.0]]);
        near(hull_margin(&hull, [1.5, 2.0]).0, -2.0, 1e-15);
        let square = [
            [0.0, 0.0],
            [0.0, 4.0],
            [2.0, 2.0], // interior
            [4.0, 0.0],
            [4.0, 4.0],
        ];
        let hull = convex_hull(&square, &mut work).unwrap();
        assert_eq!(hull.len(), 4);
        near(hull_margin(&hull, [1.0, 2.0]).0, 1.0, 1e-15);
        near(hull_margin(&hull, [7.0, 8.0]).0, -5.0, 1e-15); // to the corner (4,4)
        near(hull_margin(&[[1.0, 1.0]], [4.0, 5.0]).0, -5.0, 1e-15);
    }
}
