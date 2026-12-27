//! Bounded wall-thickness and clearance SCREENING on actual world triangles.
//!
//! Each sample is a point on a selected face with the face's world geometric normal (never a
//! possibly stale authored normal). A thickness probe casts along -n, a clearance probe along
//! +n, through the caller's shared `SpatialIndex` (never cloned). The first hit is classified
//! by orientation (a thickness probe must EXIT through a face whose normal agrees with the
//! probe; a clearance probe must ENTER one that opposes it) and by connectivity: the same
//! connected component as the sample (a wall, or a concave self-gap) or a different
//! component (a nested wall or a separate part). Connectivity comes from bounded `select`
//! component queries, cached per component.
//!
//! Which side of a face is material is NOT assumed from winding alone. One bounded native
//! `check` (world scope, intersections not requested) supplies each closed shell's orientation
//! and nesting. A component is qualified only if exactly one checked shell maps to it, and
//! that shell is closed and oriented as its nesting expects: outward at even depth, inward for
//! a cavity at odd depth. Wall and gap classes require qualified sample and hit shells. An
//! entirely inverted shell is `reversed_shell`; open, unresolved or unmapped shells are
//! `unqualified`. Global intersections stay unchecked, so overlapping shells can still
//! mislead, and the report says so.
//!
//! Independent estimators are compared, never averaged:
//! - the distance to the hit face's plane (smaller than the ray length for oblique walls);
//! - the nearest point on the hit face;
//! - a reverse ray from the hit back along the hit face normal, which must land on the
//!   sample's own side at the same distance;
//! - for a bounded number of samples, an in-plane distance to same-class `section` segments.
//!
//! A probe is `consistent` only when its class is the expected one and every available
//! estimator agrees within the explicit tolerance. Sample minima are over consistent probes
//! and are never a certified global minimum.
use super::{Work, budget, invalid};
use crate::modeller::check::{
    self, CheckLimits, CheckName, CheckOptions, ShellOrientation, ShellRecord, ShellScope,
};
use crate::modeller::mesh::{ModelAsset, ModelResult};
use crate::modeller::section::{self, SectionOptions};
use crate::modeller::select::{self, Connectivity, FaceSet, Query, SelectLimits, SelectOptions};
use crate::modeller::spatial::{FaceRef, RayHit, SpatialIndex, SpatialLimits, WorldTriangle};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::mem::size_of;

pub const THICKNESS_SCHEMA: &str = "3dp/model-thickness-screen/1";
const METHOD: &str = "Face-sample probes along the world geometric normal (-n thickness, +n clearance) through the shared BVH; first hit classified by orientation and select-component connectivity; cross-checked by hit-plane distance, nearest point on the hit face, a reverse ray from the hit, and bounded in-plane section distances. Screening only.";
/// Hits sharing the first distance (within the numeric tolerance) that are compared for a tie.
const TIE_MAX: usize = 8;
/// Allowance for the BVH traversal stack of one ray query (its depth is not exposed).
const RAY_STACK_BYTES: u64 = 4096;
/// Upper bound on the section output admitted for one cross-check.
const SECTION_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Explicit barycentric weights must sum to 1 within this (then they are normalized).
const BARYCENTRIC_SUM_TOLERANCE: f64 = 1e-12;
/// Estimated bytes per retained status-count map entry.
const STATUS_ENTRY_BYTES: u64 = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenMode {
    Thickness,
    Clearance,
    Both,
}

/// A sample point on one face; `barycentric` None is the face centroid.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleHandle {
    pub face: FaceRef,
    #[serde(default)]
    pub barycentric: Option<[f64; 3]>,
}

fn exact_position() -> Connectivity {
    Connectivity::ExactPosition
}
fn default_max_hits() -> usize {
    64
}
fn default_section_checks() -> usize {
    4
}
fn default_component_queries() -> usize {
    8
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThicknessOptions {
    pub mode: ScreenMode,
    /// Required search radius (world mm).
    pub max_distance_mm: f64,
    /// Required estimator agreement tolerance (world mm).
    pub agreement_tolerance_mm: f64,
    /// Explicit request/profile thresholds; None gives no threshold verdicts.
    #[serde(default)]
    pub min_thickness_mm: Option<f64>,
    #[serde(default)]
    pub min_clearance_mm: Option<f64>,
    /// Explicit samples, each on a selected face; None samples selected face centroids.
    #[serde(default)]
    pub samples: Option<Vec<SampleHandle>>,
    #[serde(default = "exact_position")]
    pub connectivity: Connectivity,
    /// Ray start offset, hit-tie tolerance and section near-plane tolerance (world mm).
    /// None: max(1e-9 x index bounds diagonal, the coordinate rounding floor), where the floor
    /// is 64 eps x the largest absolute bound coordinate (reported as
    /// `coordinate_floor_mm`).
    /// Some(t): t is used exactly as given and is never raised. A t below the floor leaves
    /// section cross-checks numerically ambiguous there, so they report `section_unavailable`
    /// and the probe is not consistent; nothing is silently overridden.
    #[serde(default)]
    pub numeric_tolerance_mm: Option<f64>,
    #[serde(default = "default_max_hits")]
    pub max_hits_per_ray: usize,
    /// Each section cross-check scans every indexed triangle once.
    #[serde(default = "default_section_checks")]
    pub max_section_checks: usize,
    #[serde(default = "default_component_queries")]
    pub max_component_queries: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RayStatus {
    /// Thickness: material from the sample exits through its own qualified shell.
    SameWall,
    /// Thickness: material from the sample exits through a different qualified shell (e.g. a
    /// nested cavity boundary). Outer-to-outer is refused as unqualified (implies overlap).
    NestedWall,
    /// Clearance: void from the sample enters a different qualified outer shell.
    SeparatePart,
    /// Clearance: void from the sample enters its own qualified shell (concave or cavity gap).
    SelfGap,
    /// Thickness probe from a qualified shell met nothing within max_distance.
    Missed,
    /// Clearance probe from a qualified shell met nothing within max_distance (this ray only).
    Clear,
    /// The hit face's winding contradicts the probe's expected crossing.
    Reversed,
    /// The sample's or hit's whole shell is inverted relative to its expected orientation.
    ReversedShell,
    /// Closure, orientation or nesting of the sample's or hit's shell is not established.
    Unqualified,
    Grazing,
    Tied,
    Unresolved,
    ComponentUnknown,
}

impl RayStatus {
    fn name(self) -> &'static str {
        match self {
            Self::SameWall => "same_wall",
            Self::NestedWall => "nested_wall",
            Self::SeparatePart => "separate_part",
            Self::SelfGap => "self_gap",
            Self::Missed => "missed",
            Self::Clear => "clear",
            Self::Reversed => "reversed",
            Self::ReversedShell => "reversed_shell",
            Self::Unqualified => "unqualified",
            Self::Grazing => "grazing",
            Self::Tied => "tied",
            Self::Unresolved => "unresolved",
            Self::ComponentUnknown => "component_unknown",
        }
    }
    fn accepted(self) -> bool {
        matches!(
            self,
            Self::SameWall | Self::NestedWall | Self::SeparatePart | Self::SelfGap
        )
    }
}

/// Solid-side qualification of one connected component from the native shell check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Qual {
    /// Closed, outward at even nesting depth.
    Outer,
    /// Closed, inward at odd nesting depth (a cavity boundary).
    Cavity,
    Reversed,
    Unqualified,
}
impl Qual {
    fn qualified(self) -> bool {
        matches!(self, Self::Outer | Self::Cavity)
    }
    fn of(shell: &ShellRecord) -> Self {
        if !shell.closed {
            return Self::Unqualified;
        }
        match (shell.orientation, shell.expected_orientation) {
            (ShellOrientation::Outward, Some(ShellOrientation::Outward)) => Self::Outer,
            (ShellOrientation::Inward, Some(ShellOrientation::Inward)) => Self::Cavity,
            (ShellOrientation::Inward, Some(ShellOrientation::Outward))
            | (ShellOrientation::Outward, Some(ShellOrientation::Inward)) => Self::Reversed,
            _ => Self::Unqualified,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RayMeasurement {
    pub status: RayStatus,
    pub ray_mm: Option<f64>,
    pub estimate_mm: Option<f64>,
    pub consistent: bool,
    pub hit_face: Option<FaceRef>,
    pub hit_point_mm: Option<[f64; 3]>,
    pub opposing_cos: Option<f64>,
    pub plane_mm: Option<f64>,
    pub nearest_on_hit_face_mm: Option<f64>,
    pub reverse_mm: Option<f64>,
    pub section_mm: Option<f64>,
    /// A cross-check that applied to this accepted probe could not corroborate it (the reverse
    /// ray did not land on the sample's side, or a requested section was inconclusive or out
    /// of allowance). Missing corroboration is never agreement: `consistent` is then false.
    pub reverse_unavailable: bool,
    pub section_unavailable: bool,
    pub same_component: Option<bool>,
    pub below_threshold: Option<bool>,
}

impl RayMeasurement {
    fn bare(status: RayStatus) -> Self {
        Self {
            status,
            ray_mm: None,
            estimate_mm: None,
            consistent: false,
            hit_face: None,
            hit_point_mm: None,
            opposing_cos: None,
            plane_mm: None,
            nearest_on_hit_face_mm: None,
            reverse_mm: None,
            section_mm: None,
            reverse_unavailable: false,
            section_unavailable: false,
            same_component: None,
            below_threshold: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SampleRecord {
    pub index: usize,
    pub face: FaceRef,
    pub point_mm: [f64; 3],
    pub normal: [f64; 3],
    pub thickness: Option<RayMeasurement>,
    pub clearance: Option<RayMeasurement>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub rays: u64,
    pub consistent: u64,
    pub estimator_disagreement: u64,
    pub status_counts: BTreeMap<String, u64>,
    pub sampled_min_consistent_mm: Option<f64>,
    pub sampled_min_consistent_sample: Option<usize>,
    pub sampled_min_any_estimate_mm: Option<f64>,
    pub threshold_mm: Option<f64>,
    pub below_threshold: Vec<usize>,
    pub possibly_below_threshold: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThicknessReport {
    pub schema: String,
    pub frame: String,
    pub method: String,
    pub selected_faces: u64,
    pub sampling: String,
    pub samples_requested: u64,
    pub samples_measured: u64,
    pub degenerate_sample_faces: u64,
    pub numeric_tolerance_mm: f64,
    /// 64 eps x the largest absolute bound coordinate: the rounding scale of world-coordinate
    /// plane evaluations (sections) at this placement.
    pub coordinate_floor_mm: f64,
    /// True when max(coordinate_floor_mm, numeric_tolerance_mm) exceeds
    /// agreement_tolerance_mm. Estimators cannot then be compared at the requested precision,
    /// so no probe is consistent and no threshold verdict is certified.
    pub precision_insufficient: bool,
    pub agreement_tolerance_mm: f64,
    pub max_distance_mm: f64,
    pub thickness: Option<Summary>,
    pub clearance: Option<Summary>,
    pub samples: Vec<SampleRecord>,
    pub section_checks_run: u64,
    pub section_checks_unavailable: u64,
    pub component_queries: u64,
    /// Shells reported by the native check; truncation leaves unmapped components unqualified.
    pub shells_checked: u64,
    pub shells_truncated: bool,
    /// Shell-orientation defects (inverted shells/cavities) and inconclusive shells reported
    /// by the native check; those shells' components stay unqualified or reversed.
    pub shell_findings: u64,
    pub shell_inconclusive: u64,
    pub ray_node_visits: u64,
    pub ray_candidate_tests: u64,
    pub work_steps: u64,
    pub certified_global_minimum: bool,
    pub notes: Vec<String>,
}

// ------------------------------------------------------------------ vector helpers

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add_scaled(a: [f64; 3], s: f64, b: [f64; 3]) -> [f64; 3] {
    [a[0] + s * b[0], a[1] + s * b[1], a[2] + s * b[2]]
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
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let scale = a.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
    if !scale.is_finite() || scale == 0.0 {
        return None;
    }
    let s = a.map(|v| v / scale);
    let n = norm(s);
    Some(s.map(|v| v / n))
}
fn face_normal(t: &WorldTriangle) -> Option<[f64; 3]> {
    let p = t.positions;
    unit(cross(sub(p[1], p[0]), sub(p[2], p[0])))
}

/// Barycentric point anchored at the first corner: p0 + b1 (p1 - p0) + b2 (p2 - p0). Only
/// local edge vectors are scaled, so a large world translation does not cancel precision
/// the way sum_j b_j p_j does. b0 is implied by the (normalized) weights. The result can
/// differ from the exact decimal point by a few ulps.
fn anchored_point(t: &WorldTriangle, b: [f64; 3]) -> [f64; 3] {
    let [p0, p1, p2] = t.positions;
    let (e1, e2) = (sub(p1, p0), sub(p2, p0));
    std::array::from_fn(|k| p0[k] + (b[1] * e1[k] + b[2] * e2[k]))
}

fn point_segment_distance(p: [f64; 3], a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = sub(b, a);
    let length2 = dot(d, d);
    let t = if length2 > 0.0 {
        (dot(sub(p, a), d) / length2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    norm(sub(p, add_scaled(a, t, d)))
}

/// Euclidean distance from `p` to a closed triangle (Ericson's closest-point regions).
fn point_triangle_distance(p: [f64; 3], t: &WorldTriangle) -> f64 {
    let [a, b, c] = t.positions;
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return norm(ap);
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return norm(bp);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return norm(sub(p, add_scaled(a, d1 / (d1 - d3), ab)));
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return norm(cp);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return norm(sub(p, add_scaled(a, d2 / (d2 - d6), ac)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return norm(sub(p, add_scaled(b, w, sub(c, b))));
    }
    let denominator = 1.0 / (va + vb + vc);
    let (v, w) = (vb * denominator, vc * denominator);
    norm(sub(p, add_scaled(add_scaled(a, v, ab), w, ac)))
}

// ------------------------------------------------------------------ probes

#[derive(Clone, Copy, PartialEq, Eq)]
enum Probe {
    Thickness,
    Clearance,
}
impl Probe {
    /// +1: the first hit must exit (normal along the probe); -1: it must enter.
    fn expected_sign(self) -> f64 {
        match self {
            Self::Thickness => 1.0,
            Self::Clearance => -1.0,
        }
    }
}

enum Cast {
    Missed,
    Unresolved,
    Hit {
        first: RayHit,
        tie: [FaceRef; TIE_MAX],
        ties: usize,
    },
}

struct Screen<'a, 'w, 'l> {
    asset: &'a ModelAsset,
    index: &'a SpatialIndex,
    options: &'a ThicknessOptions,
    work: &'w mut Work<'l>,
    tol: f64,
    /// Precision gate: probes can be consistent only when this is false.
    precision_insufficient: bool,
    components: Vec<FaceSet>,
    /// Qualification of each cached component (parallel to `components`).
    quals: Vec<Qual>,
    /// (example face, qualification) per checked shell, loaded once on first need.
    shells: Option<Vec<(FaceRef, Qual)>>,
    shells_truncated: bool,
    shell_findings: u64,
    shell_inconclusive: u64,
    component_queries: u64,
    section_checks: u64,
    section_unavailable: u64,
    node_visits: u64,
    candidate_tests: u64,
}

impl Screen<'_, '_, '_> {
    fn remaining_steps(&self) -> u64 {
        self.work
            .limits()
            .max_work_steps
            .saturating_sub(self.work.steps())
    }

    fn cast(
        &mut self,
        origin: [f64; 3],
        direction: [f64; 3],
        exclude: FaceRef,
    ) -> ModelResult<Cast> {
        let bytes = (self.options.max_hits_per_ray as u64)
            .checked_mul(size_of::<RayHit>() as u64)
            .and_then(|n| n.checked_add(RAY_STACK_BYTES))
            .ok_or_else(|| budget("max_hits_per_ray", "Ray hit buffer size overflows"))?;
        let remaining_ms = self.work.remaining_ms()?;
        let remaining = self.remaining_steps();
        // The shared index is charged by the caller; this query's hit buffer and traversal
        // stack are admitted here, and the native cap is exactly index + that admitted room.
        let max_bytes = self
            .index
            .allocated_bytes()
            .checked_add(bytes)
            .ok_or_else(|| budget("max_hits_per_ray", "Ray query byte cap overflows"))?;
        self.work.admit(bytes)?;
        // Traversal work is the aggregate remainder of this measurement's steps, split so node
        // visits plus candidate tests can never exceed it during traversal.
        let node_share = remaining / 2;
        let limits = SpatialLimits {
            max_triangles: usize::MAX,
            max_bytes,
            max_nodes: usize::MAX,
            max_candidate_tests: remaining - node_share,
            max_node_visits: node_share,
            max_elapsed_ms: remaining_ms,
            leaf_size: 8,
            cancellation: self.work.limits().cancellation.clone(),
        };
        let (result, stats) = self.index.ray_hits_clipped_observed(
            origin,
            direction,
            self.tol,
            self.options.max_distance_mm,
            self.options.max_hits_per_ray,
            &[],
            &limits,
        );
        self.node_visits = self.node_visits.saturating_add(stats.node_visits);
        self.candidate_tests = self.candidate_tests.saturating_add(stats.candidate_tests);
        let outcome = match result {
            Err(e) if e.code == "spatial_numerical_ambiguity" => Ok(Cast::Unresolved),
            Err(e)
                if e.code == "spatial_budget_exceeded"
                    && e.field.as_deref() == Some("max_hits") =>
            {
                Ok(Cast::Unresolved)
            }
            Err(e) => Err(e),
            Ok(hits) => {
                let mut valid = hits.into_iter().filter(|h| h.face != exclude);
                match valid.next() {
                    None => Ok(Cast::Missed),
                    Some(first) => {
                        let mut tie = [first.face; TIE_MAX];
                        let mut ties = 0;
                        let mut overflow = false;
                        for h in valid.take_while(|h| h.distance_mm <= first.distance_mm + self.tol)
                        {
                            if ties == TIE_MAX {
                                overflow = true;
                                break;
                            }
                            tie[ties] = h.face;
                            ties += 1;
                        }
                        if overflow {
                            Ok(Cast::Unresolved)
                        } else {
                            Ok(Cast::Hit { first, tie, ties })
                        }
                    }
                }
            }
        };
        self.work.release(bytes);
        self.work
            .step(stats.node_visits.saturating_add(stats.candidate_tests))?;
        outcome
    }

    /// Run the native shell check once (world scope, no intersections) within the remaining
    /// aggregate budget, keeping only each shell's example face and qualification.
    ///
    /// Memory: the retained shell table is allocated (and admitted) first at its maximum
    /// record count; the checker then receives an ADMITTED reservation of what remains, its
    /// report is copied into the table and dropped, and only then is the reservation released.
    /// Work: Sol3's `check_asset_observed` enforces the remaining shared steps during native
    /// traversal; its observed total is debited exactly once, even on refusal, and exhaustion
    /// is rejected explicitly. Nothing is precharged for triangles or the borrowed index.
    /// A check that did not complete every unit (its own byte, triangle or time refusal, or a
    /// stop) is a located budget error, never ordinary unqualified samples. A COMPLETED check
    /// whose shell section is merely inconclusive (open or ambiguous shells) is data: those
    /// shells map to `unqualified`.
    fn load_shells(&mut self) -> ModelResult<()> {
        if self.shells.is_some() {
            return Ok(());
        }
        let records = CheckLimits::default().max_shell_records;
        let mut shells = self.work.vec::<(FaceRef, Qual)>(records)?;
        let remaining_ms = self.work.remaining_ms()?;
        let steps = self.remaining_steps();
        let reserve = self.work.bytes_left();
        self.work.admit(reserve)?;
        let options = CheckOptions {
            scope: ShellScope::World,
            limits: CheckLimits {
                max_bytes: reserve,
                max_examples: 1,
                max_shell_records: records,
                max_elapsed_ms: remaining_ms,
                cancellation: self.work.limits().cancellation.clone(),
                ..CheckLimits::default()
            },
            intersections: None,
        };
        let (result, observed) = check::check_asset_observed(self.asset, &options, steps);
        let outcome = result.and_then(|report| {
            let inventory = &report.inventory;
            let section = report.section(CheckName::ShellOrientation);
            if inventory.units == 0 || inventory.units_completed < inventory.units {
                let reason = section
                    .and_then(|s| s.reason.as_deref())
                    .unwrap_or("the native check did not complete");
                return Err(budget(
                    "shell_check",
                    format!("Solid-side qualification could not run: {reason}"),
                ));
            }
            let (findings, inconclusive) = section.map_or((0, 0), |s| (s.findings, s.inconclusive));
            shells.extend(report.shells.iter().map(|s| (s.example_face, Qual::of(s))));
            Ok((report.shells_truncated, findings, inconclusive))
        });
        // The native report was dropped inside the closure; release its reservation, then
        // debit the observed native work once, whatever the outcome.
        self.work.release(reserve);
        self.work.step(observed.total_steps())?;
        if observed.aggregate_exhausted {
            return Err(budget(
                "shell_check",
                "The native shell check exhausted the shared work allowance",
            ));
        }
        let (truncated, findings, inconclusive) = outcome?;
        self.work.check()?; // cancellation or the shared deadline are errors, not data
        self.shells_truncated = truncated;
        self.shell_findings = findings;
        self.shell_inconclusive = inconclusive;
        self.shells = Some(shells);
        Ok(())
    }

    /// A cached component's index without issuing a new query.
    fn lookup(&self, face: FaceRef) -> Option<usize> {
        self.components.iter().position(|c| c.contains(face))
    }

    fn qual(&self, component: Option<usize>) -> Option<Qual> {
        component.map(|c| self.quals[c])
    }

    /// Cache index of the connected component containing `face`, querying `select` once per
    /// new component while the query allowance lasts, and qualifying it against the shells.
    fn component_of(&mut self, face: FaceRef) -> ModelResult<Option<usize>> {
        self.work.step(self.components.len() as u64 + 1)?;
        if let Some(i) = self.lookup(face) {
            return Ok(Some(i));
        }
        if self.components.len() >= self.options.max_component_queries {
            return Ok(None);
        }
        self.load_shells()?;
        let options = SelectOptions {
            limits: SelectLimits {
                max_bytes: self.work.bytes_left(),
                max_work_steps: self.remaining_steps(),
                max_elapsed_ms: self.work.remaining_ms()?,
                cancellation: self.work.limits().cancellation.clone(),
                ..SelectLimits::default()
            },
            metrics_connectivity: self.options.connectivity,
        };
        let query = Query::Components {
            seeds: vec![face],
            connectivity: self.options.connectivity,
        };
        let selection = select::select(self.asset, &query, &options)?;
        self.component_queries += 1;
        self.work.step(selection.report.work_steps)?;
        self.work.admit(selection.set.allocated_bytes())?;
        // Exactly one checked shell must map to this component; otherwise unqualified.
        let shells = self.shells.as_deref().unwrap_or(&[]);
        self.work.step(shells.len() as u64)?;
        let mut matched = shells.iter().filter(|(f, _)| selection.set.contains(*f));
        let qual = match (matched.next(), matched.next()) {
            (Some(&(_, q)), None) => q,
            _ => Qual::Unqualified,
        };
        self.components.push(selection.set); // capacity reserved (and admitted) up front
        self.quals.push(qual);
        Ok(Some(self.components.len() - 1))
    }

    /// Orientation sign of a hit face relative to a direction: +1, -1 or 0 (degenerate/grazing).
    fn sign(&self, face: FaceRef, direction: [f64; 3]) -> (f64, Option<[f64; 3]>) {
        let normal = self.index.triangle(face).and_then(face_normal);
        match normal {
            Some(n) => {
                let c = dot(n, direction);
                (
                    if c > 0.0 {
                        1.0
                    } else if c < 0.0 {
                        -1.0
                    } else {
                        0.0
                    },
                    Some(n),
                )
            }
            None => (0.0, None),
        }
    }

    fn probe(
        &mut self,
        kind: Probe,
        point: [f64; 3],
        direction: [f64; 3],
        sample: FaceRef,
        component: Option<usize>,
        run_section: bool,
    ) -> ModelResult<RayMeasurement> {
        let sample_qual = self.qual(component);
        let (first, tie, ties) = match self.cast(point, direction, sample)? {
            Cast::Missed => {
                // A miss only says something when the sample's material side is qualified.
                return Ok(RayMeasurement::bare(match (sample_qual, kind) {
                    (None, _) => RayStatus::ComponentUnknown,
                    (Some(Qual::Reversed), _) => RayStatus::ReversedShell,
                    (Some(Qual::Unqualified), _) => RayStatus::Unqualified,
                    (Some(_), Probe::Thickness) => RayStatus::Missed,
                    (Some(_), Probe::Clearance) => RayStatus::Clear,
                }));
            }
            Cast::Unresolved => return Ok(RayMeasurement::bare(RayStatus::Unresolved)),
            Cast::Hit { first, tie, ties } => (first, tie, ties),
        };
        let (sign, hit_normal) = self.sign(first.face, direction);
        let hit_component = self.component_of(first.face)?;
        let hit_qual = self.qual(hit_component);
        let same = component.zip(hit_component).map(|(a, b)| a == b);
        let mut m = RayMeasurement::bare(RayStatus::Unresolved);
        m.ray_mm = Some(first.distance_mm);
        m.hit_face = Some(first.face);
        m.hit_point_mm = Some(first.position_mm);
        m.same_component = same;
        // Every tied face must agree with the first in orientation and component.
        let mut tied = false;
        for &f in &tie[..ties] {
            let c = self.component_of(f)?;
            tied |= self.sign(f, direction).0 != sign || c != hit_component;
        }
        m.status = if tied {
            RayStatus::Tied
        } else if sign == 0.0 {
            RayStatus::Grazing
        } else if sign != kind.expected_sign() {
            RayStatus::Reversed
        } else if sample_qual == Some(Qual::Reversed) || hit_qual == Some(Qual::Reversed) {
            RayStatus::ReversedShell
        } else {
            match (kind, same, sample_qual, hit_qual) {
                (_, None, _, _) => RayStatus::ComponentUnknown,
                (_, _, Some(s), Some(h)) if !(s.qualified() && h.qualified()) => {
                    RayStatus::Unqualified
                }
                (Probe::Thickness, Some(true), _, _) => RayStatus::SameWall,
                // Material between two separate outer shells implies an overlap.
                (Probe::Thickness, Some(false), Some(Qual::Outer), Some(Qual::Outer)) => {
                    RayStatus::Unqualified
                }
                (Probe::Thickness, Some(false), _, _) => RayStatus::NestedWall,
                (Probe::Clearance, Some(true), _, _) => RayStatus::SelfGap,
                // Void is entered only through an outer shell of another part.
                (Probe::Clearance, Some(false), _, Some(Qual::Outer)) => RayStatus::SeparatePart,
                (Probe::Clearance, Some(false), _, _) => RayStatus::Unqualified,
            }
        };
        let hit = self
            .index
            .triangle(first.face)
            .ok_or_else(|| invalid("index", "hit face missing from the spatial index"))?;
        let mut estimates = vec_estimates(first.distance_mm);
        if let Some(n) = hit_normal {
            m.opposing_cos = Some(dot(n, direction));
            let plane = dot(sub(point, hit.positions[0]), n).abs();
            m.plane_mm = Some(plane);
            estimates.push(plane);
        }
        let nearest = point_triangle_distance(point, hit);
        m.nearest_on_hit_face_mm = Some(nearest);
        estimates.push(nearest);
        let accepted = m.status.accepted();
        let tolerance = self.options.agreement_tolerance_mm;
        let mut agree = accepted
            && m.plane_mm
                .is_some_and(|plane| first.distance_mm - plane <= tolerance);
        if accepted {
            // Reverse ray: from the hit, back along its own normal toward the sample's side.
            let n = hit_normal.expect("accepted hits have a normal");
            let back = n.map(|v| -sign * v);
            match self.cast(first.position_mm, back, first.face)? {
                Cast::Hit {
                    first: r,
                    tie: rt,
                    ties: rties,
                } => {
                    let (rsign, _) = self.sign(r.face, back);
                    let mut lands =
                        rsign == kind.expected_sign() && self.component_of(r.face)? == component;
                    for &f in &rt[..rties] {
                        lands &=
                            self.sign(f, back).0 == rsign && self.component_of(f)? == component;
                    }
                    if lands {
                        m.reverse_mm = Some(r.distance_mm);
                        estimates.push(r.distance_mm);
                        agree &= (r.distance_mm - first.distance_mm).abs() <= tolerance;
                    } else {
                        m.reverse_unavailable = true;
                        agree = false;
                    }
                }
                Cast::Missed | Cast::Unresolved => {
                    m.reverse_unavailable = true;
                    agree = false;
                }
            }
            if run_section {
                match self.section_distance(point, direction, sample, hit_component, sign)? {
                    Some(d) => {
                        m.section_mm = Some(d);
                        estimates.push(d);
                        agree &= first.distance_mm - d <= tolerance;
                    }
                    None => {
                        m.section_unavailable = true;
                        agree = false;
                    }
                }
            }
        }
        m.estimate_mm = estimates.iter().copied().reduce(f64::min);
        // Agreement below the achievable coordinate precision is not evidence.
        m.consistent = accepted && agree && !self.precision_insufficient;
        Ok(m)
    }

    /// In-plane distance from `point` to section segments of faces in the hit's class (same
    /// orientation sign, same cached component as the hit), in a plane containing the probe.
    /// None when the section is inconclusive (no such segment ahead, or a diagnostic on such a
    /// face) or its output allowance is exhausted.
    fn section_distance(
        &mut self,
        point: [f64; 3],
        direction: [f64; 3],
        sample: FaceRef,
        hit_component: Option<usize>,
        sign: f64,
    ) -> ModelResult<Option<f64>> {
        if hit_component.is_none() {
            return Ok(None);
        }
        let tri = self
            .index
            .triangle(sample)
            .ok_or_else(|| invalid("selection", "sample face missing from the spatial index"))?;
        let edge = sub(tri.positions[1], tri.positions[0]);
        let Some(m) = unit(cross(direction, edge)) else {
            return Ok(None);
        };
        let plane = [m[0], m[1], m[2], -dot(m, point)];
        let triangles = self.index.triangles().len() as u64;
        self.work.step(triangles)?;
        let output = self.work.bytes_left().min(SECTION_OUTPUT_BYTES);
        self.work.admit(output)?;
        let options = SectionOptions {
            tolerance_mm: self.tol,
            max_triangles: usize::MAX,
            max_segments: usize::MAX,
            max_diagnostics: usize::MAX,
            max_output_bytes: output,
            max_elapsed_ms: match self.work.remaining_ms() {
                Ok(ms) => ms,
                Err(e) => {
                    self.work.release(output);
                    return Err(e);
                }
            },
        };
        let result = section::section(self.index, plane, &options);
        self.section_checks += 1;
        let outcome = match result {
            Err(e)
                if e.code == "section_budget_exceeded"
                    && e.field.as_deref() != Some("max_elapsed_ms") =>
            {
                self.section_unavailable += 1;
                Ok(None)
            }
            Err(e) => Err(e),
            Ok(report) => {
                let class = |f: FaceRef| {
                    f != sample
                        && self.sign(f, direction).0 == sign
                        && self.lookup(f) == hit_component
                };
                let diagnosed = report.diagnostics.iter().any(|d| class(d.face));
                let nearest = report
                    .segments
                    .iter()
                    .filter(|s| class(s.face))
                    .filter(|s| {
                        s.endpoints_mm
                            .iter()
                            .any(|&e| dot(sub(e, point), direction) > self.tol)
                    })
                    .map(|s| point_segment_distance(point, s.endpoints_mm[0], s.endpoints_mm[1]))
                    .reduce(f64::min);
                if diagnosed || nearest.is_none() {
                    self.section_unavailable += 1;
                    Ok(None)
                } else {
                    Ok(nearest)
                }
            }
        };
        self.work.release(output);
        outcome
    }
}

/// Estimator list for one probe: ray, plane, nearest, reverse, section (fixed small array).
struct Estimates {
    values: [f64; 5],
    len: usize,
}
impl Estimates {
    fn push(&mut self, v: f64) {
        if self.len < self.values.len() {
            self.values[self.len] = v;
            self.len += 1;
        }
    }
    fn iter(&self) -> std::slice::Iter<'_, f64> {
        self.values[..self.len].iter()
    }
}
fn vec_estimates(ray: f64) -> Estimates {
    let mut e = Estimates {
        values: [0.0; 5],
        len: 0,
    };
    e.push(ray);
    e
}

// ------------------------------------------------------------------ entry point

fn validate(options: &ThicknessOptions) -> ModelResult<()> {
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if !positive(options.max_distance_mm) {
        return Err(invalid("max_distance_mm", "must be finite and positive"));
    }
    if !positive(options.agreement_tolerance_mm) {
        return Err(invalid(
            "agreement_tolerance_mm",
            "must be finite and positive",
        ));
    }
    for (field, value) in [
        ("min_thickness_mm", options.min_thickness_mm),
        ("min_clearance_mm", options.min_clearance_mm),
        ("numeric_tolerance_mm", options.numeric_tolerance_mm),
    ] {
        if value.is_some_and(|v| !positive(v)) {
            return Err(invalid(field, "must be finite and positive when given"));
        }
    }
    if !(1..=4096).contains(&options.max_hits_per_ray) {
        return Err(invalid("max_hits_per_ray", "must be 1..=4096"));
    }
    if options.max_section_checks > 64 || options.max_component_queries > 64 {
        return Err(invalid(
            "max_section_checks",
            "section checks and component queries are each limited to 64",
        ));
    }
    Ok(())
}

fn summarize(
    records: &[SampleRecord],
    pick: fn(&SampleRecord) -> Option<&RayMeasurement>,
    threshold: Option<f64>,
    work: &mut Work<'_>,
) -> ModelResult<Summary> {
    let mut s = Summary {
        threshold_mm: threshold,
        ..Summary::default()
    };
    let rays = records.iter().filter(|r| pick(r).is_some()).count();
    s.below_threshold = work.vec::<usize>(if threshold.is_some() { rays } else { 0 })?;
    s.possibly_below_threshold = work.vec::<usize>(if threshold.is_some() { rays } else { 0 })?;
    work.admit(16 * STATUS_ENTRY_BYTES)?; // at most one entry per status (13)
    for r in records {
        let Some(m) = pick(r) else { continue };
        s.rays += 1;
        *s.status_counts
            .entry(m.status.name().to_string())
            .or_insert(0) += 1;
        if m.status.accepted() && !m.consistent {
            s.estimator_disagreement += 1;
        }
        if let Some(e) = m.estimate_mm {
            s.sampled_min_any_estimate_mm =
                Some(s.sampled_min_any_estimate_mm.map_or(e, |v| v.min(e)));
        }
        if m.consistent {
            s.consistent += 1;
            let e = m.estimate_mm.expect("consistent probes carry an estimate");
            if s.sampled_min_consistent_mm.is_none_or(|v| e < v) {
                s.sampled_min_consistent_mm = Some(e);
                s.sampled_min_consistent_sample = Some(r.index);
            }
        }
        if let (Some(t), Some(e)) = (threshold, m.estimate_mm) {
            if e < t {
                if m.consistent {
                    s.below_threshold.push(r.index);
                } else {
                    s.possibly_below_threshold.push(r.index);
                }
            }
        }
    }
    Ok(s)
}

fn samples(
    index: &SpatialIndex,
    selection: &FaceSet,
    options: &ThicknessOptions,
    work: &mut Work<'_>,
) -> ModelResult<(Vec<SampleHandle>, String)> {
    let max = work.limits().max_samples;
    if let Some(explicit) = &options.samples {
        if explicit.is_empty() || explicit.len() > max {
            return Err(invalid(
                "samples",
                format!("1..={max} explicit samples are allowed"),
            ));
        }
        let mut out = work.vec::<SampleHandle>(explicit.len())?;
        for (i, h) in explicit.iter().enumerate() {
            if !selection.contains(h.face) || index.triangle(h.face).is_none() {
                return Err(invalid(
                    "samples",
                    format!("sample {i} is not on a selected, indexed face"),
                ));
            }
            // Weights within the tolerance of summing to 1 are normalized, so the stored and
            // interpolated weights sum to 1 up to rounding.
            let barycentric = match h.barycentric {
                None => None,
                Some(b) => {
                    let total: f64 = b.iter().sum();
                    if b.iter().any(|v| !v.is_finite() || *v < 0.0)
                        || !((total - 1.0).abs() <= BARYCENTRIC_SUM_TOLERANCE)
                    {
                        return Err(invalid(
                            "samples",
                            format!(
                                "sample {i} barycentric must be finite, nonnegative and sum to 1 within {BARYCENTRIC_SUM_TOLERANCE}"
                            ),
                        ));
                    }
                    Some(b.map(|v| v / total))
                }
            };
            out.push(SampleHandle {
                face: h.face,
                barycentric,
            });
        }
        return Ok((out, owned_str(work, "explicit")?));
    }
    let faces = selection.faces();
    let stride = faces.len().div_ceil(max).max(1);
    let mut out = work.vec::<SampleHandle>(faces.len().div_ceil(stride))?;
    for &face in faces.iter().step_by(stride) {
        if index.triangle(face).is_none() {
            return Err(invalid(
                "selection",
                "a selected face is missing from the spatial index",
            ));
        }
        out.push(SampleHandle {
            face,
            barycentric: None,
        });
    }
    let mut digits = [0_u8; 20];
    let label = decimal(stride as u64, &mut digits);
    let mut sampling = owned_str_with_capacity(work, "centroid_stride:".len() + label.len())?;
    sampling.push_str("centroid_stride:");
    sampling.push_str(label);
    Ok((out, sampling))
}

/// Decimal digits of `n` in a caller buffer (no allocation).
fn decimal(mut n: u64, buf: &mut [u8; 20]) -> &str {
    let mut at = buf.len();
    loop {
        at -= 1;
        buf[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[at..]).expect("ASCII digits")
}

/// An empty retained string with `capacity` admitted and fallibly reserved first; any extra
/// capacity the allocator returns is admitted as well.
fn owned_str_with_capacity(work: &mut Work<'_>, capacity: usize) -> ModelResult<String> {
    work.admit(capacity as u64)?;
    let mut s = String::new();
    if s.try_reserve_exact(capacity).is_err() {
        work.release(capacity as u64);
        return Err(budget("allocation", "Report string allocation failed"));
    }
    if s.capacity() > capacity {
        if let Err(e) = work.admit((s.capacity() - capacity) as u64) {
            work.release(capacity as u64);
            return Err(e);
        }
    }
    Ok(s)
}

fn owned_str(work: &mut Work<'_>, text: &str) -> ModelResult<String> {
    let mut s = owned_str_with_capacity(work, text.len())?;
    s.push_str(text);
    Ok(s)
}

const NOTES: [&str; 7] = [
    "Sample minima are not a certified global minimum; unsampled regions remain unknown.",
    "Surfaces closer to a sample than numeric_tolerance_mm are not observed by its probes.",
    "Thickness is geometric only; it does not establish strength, deposited walls or physical fit.",
    "Clearance/Clear is per probe ray within max_distance_mm, not a global clearance.",
    "Material side comes from the native shell check (closure, orientation, nesting); global intersections are not checked, so overlapping shells can still mislead a qualified classification.",
    "An applicable cross-check that could not corroborate a probe (reverse ray or requested section) makes it uncertain, never agreeing.",
    "When coordinate_floor_mm or numeric_tolerance_mm exceeds agreement_tolerance_mm (precision_insufficient), no probe is consistent: agreement below the achievable precision is not evidence.",
];

/// Screen wall thickness and/or clearance. On any error, every charge this call made in the
/// shared `Work` is released (its allocations were dropped); on success the report's retained
/// allocations stay charged.
pub fn screen_thickness(
    asset: &ModelAsset,
    index: &SpatialIndex,
    selection: &FaceSet,
    options: &ThicknessOptions,
    work: &mut Work<'_>,
) -> ModelResult<ThicknessReport> {
    let before = work.resident_bytes();
    let result = screen(asset, index, selection, options, work);
    if result.is_err() {
        let now = work.resident_bytes();
        if now > before {
            work.release(now - before);
        }
    }
    result
}

fn screen(
    asset: &ModelAsset,
    index: &SpatialIndex,
    selection: &FaceSet,
    options: &ThicknessOptions,
    work: &mut Work<'_>,
) -> ModelResult<ThicknessReport> {
    validate(options)?;
    work.check()?;
    let steps_before = work.steps();
    if selection.is_empty() {
        return Err(invalid("selection", "screening needs a nonempty selection"));
    }
    let [lo, hi] = index
        .bounds()
        .ok_or_else(|| invalid("index", "the spatial index is empty"))?;
    // Absolute-coordinate floor. `section` estimates each vertex's plane-distance rounding as
    // 8 eps (|n|.|p| + |d|) <= 8 eps * 2 sqrt(3) * max|coordinate| for points in the index
    // bounds, and marks a triangle ambiguous when that exceeds its tolerance. 64 eps * max
    // |coordinate| stays above it. A tolerance scaled only by the model's extent fails far
    // from the origin (a 20 mm part at x = 1e7 mm).
    let max_abs = lo
        .iter()
        .chain(hi.iter())
        .fold(0.0_f64, |m, v| m.max(v.abs()));
    let floor = 64.0 * f64::EPSILON * max_abs;
    // Default: the extent-relative tolerance widened only as far as the floor. An explicit
    // tolerance is used exactly as given (see `ThicknessOptions::numeric_tolerance_mm`).
    let tol = options
        .numeric_tolerance_mm
        .unwrap_or_else(|| (1e-9 * norm(sub(hi, lo))).max(floor).max(f64::MIN_POSITIVE));
    let precision_insufficient = floor.max(tol) > options.agreement_tolerance_mm;
    let (handles, sampling) = samples(index, selection, options, work)?;
    let mut records = work.vec::<SampleRecord>(handles.len())?;
    let components = work.vec::<FaceSet>(options.max_component_queries)?;
    let quals = work.vec::<Qual>(options.max_component_queries)?;
    let mut screen = Screen {
        asset,
        index,
        options,
        work,
        tol,
        precision_insufficient,
        components,
        quals,
        shells: None,
        shells_truncated: false,
        shell_findings: 0,
        shell_inconclusive: 0,
        component_queries: 0,
        section_checks: 0,
        section_unavailable: 0,
        node_visits: 0,
        candidate_tests: 0,
    };
    let mut degenerate = 0;
    let mut measured = 0;
    for (i, h) in handles.iter().enumerate() {
        screen.work.check()?;
        let tri = *index.triangle(h.face).expect("validated sample face");
        let Some(normal) = face_normal(&tri) else {
            degenerate += 1;
            records.push(SampleRecord {
                index: i,
                face: h.face,
                point_mm: tri.positions[0],
                normal: [0.0; 3],
                thickness: None,
                clearance: None,
            });
            continue;
        };
        let b = h.barycentric.unwrap_or([1.0 / 3.0; 3]);
        let point = anchored_point(&tri, b);
        let component = screen.component_of(h.face)?;
        let section = (screen.section_checks as usize) < options.max_section_checks;
        let thickness = match options.mode {
            ScreenMode::Thickness | ScreenMode::Both => Some(screen.probe(
                Probe::Thickness,
                point,
                normal.map(|v| -v),
                h.face,
                component,
                section,
            )?),
            ScreenMode::Clearance => None,
        };
        let section = (screen.section_checks as usize) < options.max_section_checks;
        let clearance = match options.mode {
            ScreenMode::Clearance | ScreenMode::Both => {
                Some(screen.probe(Probe::Clearance, point, normal, h.face, component, section)?)
            }
            ScreenMode::Thickness => None,
        };
        measured += 1;
        let verdict = |m: Option<RayMeasurement>, threshold: Option<f64>| {
            m.map(|mut m| {
                if let (true, Some(t), Some(e)) = (m.consistent, threshold, m.estimate_mm) {
                    m.below_threshold = Some(e < t);
                }
                m
            })
        };
        records.push(SampleRecord {
            index: i,
            face: h.face,
            point_mm: point,
            normal,
            thickness: verdict(thickness, options.min_thickness_mm),
            clearance: verdict(clearance, options.min_clearance_mm),
        });
    }
    let Screen {
        section_checks,
        section_unavailable,
        component_queries,
        node_visits,
        candidate_tests,
        components,
        quals,
        shells,
        shells_truncated,
        shell_findings,
        shell_inconclusive,
        work,
        ..
    } = screen;
    // Release transient working data: component sets, qualifications, shell table, handles.
    let shells_checked = shells.as_ref().map_or(0, |s| s.len() as u64);
    let transient = components.capacity() as u64 * size_of::<FaceSet>() as u64
        + components.iter().map(FaceSet::allocated_bytes).sum::<u64>()
        + quals.capacity() as u64 * size_of::<Qual>() as u64
        + shells.as_ref().map_or(0, |s| {
            s.capacity() as u64 * size_of::<(FaceRef, Qual)>() as u64
        })
        + handles.capacity() as u64 * size_of::<SampleHandle>() as u64;
    let samples_requested = handles.len() as u64;
    drop((components, quals, shells, handles));
    work.release(transient);
    let thickness = match options.mode {
        ScreenMode::Clearance => None,
        _ => Some(summarize(
            &records,
            |r| r.thickness.as_ref(),
            options.min_thickness_mm,
            work,
        )?),
    };
    let clearance = match options.mode {
        ScreenMode::Thickness => None,
        _ => Some(summarize(
            &records,
            |r| r.clearance.as_ref(),
            options.min_clearance_mm,
            work,
        )?),
    };
    let mut notes = work.vec::<String>(NOTES.len())?;
    for note in NOTES {
        notes.push(owned_str(work, note)?);
    }
    Ok(ThicknessReport {
        schema: owned_str(work, THICKNESS_SCHEMA)?,
        frame: owned_str(work, "world_mm")?,
        method: owned_str(work, METHOD)?,
        selected_faces: selection.len() as u64,
        sampling,
        samples_requested,
        samples_measured: measured,
        degenerate_sample_faces: degenerate,
        numeric_tolerance_mm: tol,
        coordinate_floor_mm: floor,
        precision_insufficient,
        agreement_tolerance_mm: options.agreement_tolerance_mm,
        max_distance_mm: options.max_distance_mm,
        thickness,
        clearance,
        samples: records,
        section_checks_run: section_checks,
        section_checks_unavailable: section_unavailable,
        component_queries,
        shells_checked,
        shells_truncated,
        shell_findings,
        shell_inconclusive,
        ray_node_visits: node_visits,
        ray_candidate_tests: candidate_tests,
        work_steps: work.steps() - steps_before,
        certified_global_minimum: false,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::super::MeasureLimits;
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Matrix4, Mesh, ModelObject};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    type Box3 = ([f64; 3], [f64; 3]);

    /// Closed cuboid, outward winding; vertex (i,j,k) = i + 2j + 4k. `top_lift` raises the
    /// two +X top corners (a tilted top); `flip_top` reverses the top triangles.
    fn cuboid(b: Box3, top_lift: f64, flip_top: bool) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
        let (lo, hi) = b;
        let positions = (0..8)
            .map(|v| {
                let (i, j, k) = (v & 1, (v >> 1) & 1, (v >> 2) & 1);
                let z = if k == 1 {
                    hi[2] + if i == 1 { top_lift } else { 0.0 }
                } else {
                    lo[2]
                };
                [
                    if i == 1 { hi[0] } else { lo[0] },
                    if j == 1 { hi[1] } else { lo[1] },
                    z,
                ]
            })
            .collect();
        let mut t = vec![
            [0, 2, 3],
            [0, 3, 1], // -Z (faces 0, 1)
            [4, 5, 7],
            [4, 7, 6], // +Z (faces 2, 3)
            [0, 1, 5],
            [0, 5, 4], // -Y
            [2, 6, 7],
            [2, 7, 3], // +Y
            [0, 4, 6],
            [0, 6, 2], // -X
            [1, 3, 7],
            [1, 7, 5], // +X
        ];
        if flip_top {
            t[2] = [4, 7, 5];
            t[3] = [4, 6, 7];
        }
        (positions, t)
    }
    fn mesh(parts: &[(Vec<[f64; 3]>, Vec<[u32; 3]>)]) -> Mesh {
        let (mut positions, mut triangles) = (Vec::new(), Vec::new());
        for (p, t) in parts {
            let base = positions.len() as u32;
            positions.extend(p.iter().copied());
            triangles.extend(t.iter().map(|f| f.map(|v| v + base)));
        }
        let n = triangles.len();
        Mesh {
            id: format!("m{n}"),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }
    }
    fn asset(meshes: Vec<Mesh>, objects: &[(usize, Matrix4)]) -> ModelAsset {
        ModelAsset {
            meshes,
            objects: objects
                .iter()
                .enumerate()
                .map(|(i, &(mesh, transform))| ModelObject {
                    id: format!("o{i}"),
                    name: format!("o{i}"),
                    mesh,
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
    fn f(object: usize, mesh: usize, face: usize) -> FaceRef {
        FaceRef { object, mesh, face }
    }
    fn options(mode: ScreenMode) -> ThicknessOptions {
        ThicknessOptions {
            mode,
            max_distance_mm: 50.0,
            agreement_tolerance_mm: 1e-6,
            min_thickness_mm: None,
            min_clearance_mm: None,
            samples: None,
            connectivity: Connectivity::ExactPosition,
            numeric_tolerance_mm: None,
            max_hits_per_ray: 64,
            max_section_checks: 4,
            max_component_queries: 8,
        }
    }
    fn run(
        a: &ModelAsset,
        faces: &[FaceRef],
        o: &ThicknessOptions,
    ) -> ModelResult<ThicknessReport> {
        run_with(a, faces, o, &MeasureLimits::default())
    }
    fn run_with(
        a: &ModelAsset,
        faces: &[FaceRef],
        o: &ThicknessOptions,
        limits: &MeasureLimits,
    ) -> ModelResult<ThicknessReport> {
        let index = SpatialIndex::build(a, &SpatialLimits::default()).unwrap();
        let selection = FaceSet::from_faces(a, faces.iter().copied()).unwrap();
        let mut work = Work::new(limits).unwrap();
        screen_thickness(a, &index, &selection, o, &mut work)
    }
    fn statuses(r: &ThicknessReport, thickness: bool) -> Vec<RayStatus> {
        r.samples
            .iter()
            .filter_map(|s| {
                if thickness {
                    s.thickness.as_ref()
                } else {
                    s.clearance.as_ref()
                }
            })
            .map(|m| m.status)
            .collect()
    }

    #[test]
    fn a_two_millimetre_slab_measures_two_with_every_estimator_agreeing() {
        let slab = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false)])],
            &[(0, IDENTITY)],
        );
        let mut o = options(ScreenMode::Thickness);
        o.min_thickness_mm = Some(2.5);
        let r = run(&slab, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        assert_eq!((r.samples_measured, r.certified_global_minimum), (2, false));
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert_eq!(m.status, RayStatus::SameWall, "{m:?}");
            assert!(m.consistent, "{m:?}");
            for v in [m.ray_mm, m.plane_mm, m.nearest_on_hit_face_mm, m.reverse_mm] {
                assert!((v.unwrap() - 2.0).abs() < 1e-9, "{m:?}");
            }
            assert!((m.section_mm.unwrap() - 2.0).abs() < 1e-9, "{m:?}");
            assert_eq!(m.below_threshold, Some(true));
            assert!(m.hit_face.unwrap().face == 2 || m.hit_face.unwrap().face == 3);
        }
        let t = r.thickness.as_ref().unwrap();
        assert!((t.sampled_min_consistent_mm.unwrap() - 2.0).abs() < 1e-9);
        assert_eq!(
            (t.consistent, t.below_threshold.as_slice()),
            (2, &[0, 1][..])
        );
        assert_eq!(r.section_checks_run, 2);
        // A threshold under the wall flags nothing.
        o.min_thickness_mm = Some(1.5);
        let r = run(&slab, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        assert!(r.thickness.unwrap().below_threshold.is_empty());
    }

    #[test]
    fn a_gap_to_a_separate_part_is_clearance_not_wall_even_within_one_mesh() {
        let low = cuboid(([0., 0., 0.], [10., 10., 2.]), 0.0, false);
        let high = cuboid(([0., 0., 5.], [10., 10., 7.]), 0.0, false);
        // Two components in ONE object's mesh: only connectivity can separate them.
        let a = asset(vec![mesh(&[low, high])], &[(0, IDENTITY)]);
        let mut o = options(ScreenMode::Both);
        o.min_clearance_mm = Some(3.5);
        let r = run(&a, &[f(0, 0, 2), f(0, 0, 3)], &o).unwrap();
        for s in &r.samples {
            let c = s.clearance.as_ref().unwrap();
            assert_eq!(
                (c.status, c.consistent, c.same_component),
                (RayStatus::SeparatePart, true, Some(false)),
                "{c:?}"
            );
            assert!(
                (c.estimate_mm.unwrap() - 3.0).abs() < 1e-9
                    && (c.reverse_mm.unwrap() - 3.0).abs() < 1e-9
            );
            let t = s.thickness.as_ref().unwrap();
            assert_eq!(t.status, RayStatus::SameWall);
            assert!((t.estimate_mm.unwrap() - 2.0).abs() < 1e-9);
        }
        let c = r.clearance.unwrap();
        assert_eq!(c.below_threshold.len(), 2);
        assert!((c.sampled_min_consistent_mm.unwrap() - 3.0).abs() < 1e-9);
        // The sample's component and the hit's component, each queried once and cached.
        assert_eq!(
            (r.component_queries, r.shells_checked, r.shells_truncated),
            (2, 2, false)
        );
        // Nothing above the upper part along +z: clear per ray, not a certified clearance.
        let r = run(&a, &[f(0, 0, 14)], &options(ScreenMode::Clearance)).unwrap();
        assert_eq!(statuses(&r, false), vec![RayStatus::Clear]);
        assert!(r.clearance.unwrap().sampled_min_consistent_mm.is_none());
    }

    #[test]
    fn disconnected_sheets_and_open_sheets_never_become_a_wall() {
        // Sheet A at z=0 facing down, sheet B at z=1 facing up: looks like a 1 mm wall but is
        // two unconnected sheets.
        let sheet = |z: f64, up: bool| {
            let p = vec![[0., 0., z], [10., 0., z], [10., 10., z], [0., 10., z]];
            let t = if up {
                vec![[0, 1, 2], [0, 2, 3]]
            } else {
                vec![[0, 2, 1], [0, 3, 2]]
            };
            (p, t)
        };
        let a = asset(
            vec![mesh(&[sheet(0.0, false), sheet(1.0, true)])],
            &[(0, IDENTITY)],
        );
        let mut o = options(ScreenMode::Both);
        o.min_thickness_mm = Some(5.0);
        let r = run(&a, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        // Open sheets have no established material side: the 1 mm reading stays unqualified.
        assert_eq!(statuses(&r, true), vec![RayStatus::Unqualified; 2]);
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert!((m.ray_mm.unwrap() - 1.0).abs() < 1e-9 && m.same_component == Some(false));
        }
        // Nothing below the down-facing sheet, but without a qualified side that is not "clear".
        assert_eq!(statuses(&r, false), vec![RayStatus::Unqualified; 2]);
        let t = r.thickness.unwrap();
        assert_eq!((t.consistent, t.sampled_min_consistent_mm), (0, None));
        assert!(t.below_threshold.is_empty() && t.possibly_below_threshold.len() == 2);
        // A single open sheet: its miss is not a thick wall either.
        let one = asset(vec![mesh(&[sheet(0.0, true)])], &[(0, IDENTITY)]);
        let r = run(&one, &[f(0, 0, 0)], &options(ScreenMode::Thickness)).unwrap();
        assert_eq!(statuses(&r, true), vec![RayStatus::Unqualified]);
    }

    #[test]
    fn a_fully_inverted_shell_cannot_swap_wall_and_gap() {
        // Every triangle reversed: all orientation and distance estimators would agree that the
        // solid interior is a 2 mm "self gap". The shell check qualifies it as reversed.
        let (p, t) = cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false);
        let inverted: Vec<[u32; 3]> = t.iter().map(|&[a, b, c]| [a, c, b]).collect();
        let a = asset(vec![mesh(&[(p, inverted)])], &[(0, IDENTITY)]);
        let mut o = options(ScreenMode::Both);
        o.min_clearance_mm = Some(3.0);
        let r = run(&a, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        assert_eq!(statuses(&r, false), vec![RayStatus::ReversedShell; 2]);
        assert_eq!(statuses(&r, true), vec![RayStatus::ReversedShell; 2]);
        for s in &r.samples {
            let c = s.clearance.as_ref().unwrap();
            assert!(
                (c.ray_mm.unwrap() - 2.0).abs() < 1e-9 && !c.consistent,
                "{c:?}"
            );
        }
        let c = r.clearance.unwrap();
        assert_eq!((c.consistent, c.sampled_min_consistent_mm), (0, None));
        assert!(c.below_threshold.is_empty() && c.possibly_below_threshold.len() == 2);
    }

    #[test]
    fn a_nested_cavity_boundary_is_the_same_material_wall() {
        // A 20 mm cube with an inward-facing 10 mm cavity: the floor between the outside and
        // the cavity is 5 mm of material, although the two boundaries are not connected.
        let outer = cuboid(([0., 0., 0.], [20., 20., 20.]), 0.0, false);
        let (p, t) = cuboid(([5., 5., 5.], [15., 15., 15.]), 0.0, false);
        let cavity = (p, t.iter().map(|&[a, b, c]| [a, c, b]).collect::<Vec<_>>());
        let a = asset(vec![mesh(&[outer, cavity])], &[(0, IDENTITY)]);
        let r = run(
            &a,
            &[f(0, 0, 0), f(0, 0, 1)],
            &options(ScreenMode::Thickness),
        )
        .unwrap();
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert_eq!(
                (m.status, m.consistent, m.same_component),
                (RayStatus::NestedWall, true, Some(false)),
                "{m:?}"
            );
            for v in [m.ray_mm, m.plane_mm, m.reverse_mm, m.section_mm] {
                assert!((v.unwrap() - 5.0).abs() < 1e-9, "{m:?}");
            }
        }
        // From the cavity floor (faces 12, 13, winding reversed so the normal faces into the
        // cavity): 10 mm of void up to the cavity roof, 5 mm of material down to the outside.
        let r = run(&a, &[f(0, 0, 12), f(0, 0, 13)], &options(ScreenMode::Both)).unwrap();
        for s in &r.samples {
            let c = s.clearance.as_ref().unwrap();
            assert_eq!(
                (c.status, c.consistent),
                (RayStatus::SelfGap, true),
                "{c:?}"
            );
            assert!((c.estimate_mm.unwrap() - 10.0).abs() < 1e-9);
            let t = s.thickness.as_ref().unwrap();
            assert_eq!(
                (t.status, t.consistent),
                (RayStatus::NestedWall, true),
                "{t:?}"
            );
            assert!((t.estimate_mm.unwrap() - 5.0).abs() < 1e-9);
        }
        // Without the nesting (the cavity box NOT inverted), the inner box is a second outer
        // shell inside material: the classification is refused, not declared a separate part.
        let overlap = asset(
            vec![mesh(&[
                cuboid(([0., 0., 0.], [20., 20., 20.]), 0.0, false),
                cuboid(([5., 5., 5.], [15., 15., 15.]), 0.0, false),
            ])],
            &[(0, IDENTITY)],
        );
        let r = run(&overlap, &[f(0, 0, 0)], &options(ScreenMode::Thickness)).unwrap();
        let m = r.samples[0].thickness.as_ref().unwrap();
        assert!(
            !m.consistent && m.status != RayStatus::SeparatePart,
            "{m:?}"
        );
    }

    #[test]
    fn reversed_normals_and_oblique_walls_are_not_certified() {
        let flipped = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, true)])],
            &[(0, IDENTITY)],
        );
        let r = run(
            &flipped,
            &[f(0, 0, 0), f(0, 0, 1)],
            &options(ScreenMode::Thickness),
        )
        .unwrap();
        assert_eq!(statuses(&r, true), vec![RayStatus::Reversed; 2]);
        assert_eq!(r.thickness.unwrap().consistent, 0);
        // Top rises from z=2 at x=0 to z=4 at x=20 (slope 0.1): the vertical ray overstates
        // the wall; the plane distance is ray * cos, about 0.5 % smaller.
        let wedge = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 2.0, false)])],
            &[(0, IDENTITY)],
        );
        let mut o = options(ScreenMode::Thickness);
        o.agreement_tolerance_mm = 1e-3;
        o.min_thickness_mm = Some(5.0);
        let r = run(&wedge, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        let cos = 1.0 / (1.0_f64 + 0.01).sqrt();
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert_eq!(
                (m.status, m.consistent),
                (RayStatus::SameWall, false),
                "{m:?}"
            );
            let (ray, plane) = (m.ray_mm.unwrap(), m.plane_mm.unwrap());
            assert!(
                (plane - ray * cos).abs() < 1e-9 && ray - plane > 1e-3,
                "{m:?}"
            );
            assert_eq!(m.estimate_mm, Some(m.estimate_mm.unwrap().min(plane)));
            assert_eq!(m.below_threshold, None);
        }
        let t = r.thickness.unwrap();
        assert_eq!((t.consistent, t.estimator_disagreement), (0, 2));
        assert!(t.below_threshold.is_empty() && t.possibly_below_threshold.len() == 2);
        assert!(t.sampled_min_any_estimate_mm.is_some() && t.sampled_min_consistent_mm.is_none());
    }

    #[test]
    fn world_transforms_apply_and_exhausted_component_queries_stay_unknown() {
        let unit_box = mesh(&[cuboid(([0., 0., 0.], [1., 1., 1.]), 0.0, false)]);
        let scale3 = [
            [3., 0., 0., 0.],
            [0., 3., 0., 0.],
            [0., 0., 3., 0.],
            [0., 0., 0., 1.],
        ];
        // Same 3 x 3 footprint, 1 mm tall, from z = 4: a 1 mm gap above the scaled cube.
        let lifted = [
            [3., 0., 0., 0.],
            [0., 3., 0., 0.],
            [0., 0., 1., 4.],
            [0., 0., 0., 1.],
        ];
        let a = asset(vec![unit_box], &[(0, scale3), (0, lifted)]);
        let mut o = options(ScreenMode::Both);
        o.max_component_queries = 2;
        let r = run(&a, &[f(0, 0, 2), f(0, 0, 3)], &o).unwrap();
        for s in &r.samples {
            let t = s.thickness.as_ref().unwrap();
            assert_eq!((t.status, t.consistent), (RayStatus::SameWall, true));
            assert!((t.estimate_mm.unwrap() - 3.0).abs() < 1e-9);
            let c = s.clearance.as_ref().unwrap();
            assert_eq!((c.status, c.consistent), (RayStatus::SeparatePart, true));
            assert!((c.estimate_mm.unwrap() - 1.0).abs() < 1e-9, "{c:?}");
        }
        // No component queries: neither the wall nor the separate object is established.
        o.max_component_queries = 0;
        let r = run(&a, &[f(0, 0, 2)], &o).unwrap();
        assert_eq!(statuses(&r, true), vec![RayStatus::ComponentUnknown]);
        assert_eq!(statuses(&r, false), vec![RayStatus::ComponentUnknown]);
        assert_eq!(
            (
                r.thickness.unwrap().consistent,
                r.clearance.unwrap().consistent
            ),
            (0, 0)
        );
    }

    #[test]
    fn sampling_inputs_limits_and_cancellation_are_explicit() {
        let slab = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false)])],
            &[(0, IDENTITY)],
        );
        let all: Vec<FaceRef> = (0..12).map(|i| f(0, 0, i)).collect();
        let limits = MeasureLimits {
            max_samples: 5,
            ..MeasureLimits::default()
        };
        let mut o = options(ScreenMode::Thickness);
        o.max_section_checks = 0;
        let r = run_with(&slab, &all, &o, &limits).unwrap();
        assert_eq!(
            (r.sampling.as_str(), r.samples_requested, r.selected_faces),
            ("centroid_stride:3", 4, 12)
        );
        assert_eq!(
            (r.section_checks_run, r.certified_global_minimum),
            (0, false)
        );
        assert!(
            r.samples
                .iter()
                .all(|s| s.thickness.as_ref().unwrap().section_mm.is_none())
        );
        // Explicit samples must be on selected faces with valid barycentrics.
        o.samples = Some(vec![SampleHandle {
            face: f(0, 0, 4),
            barycentric: None,
        }]);
        assert_eq!(
            run(&slab, &all[..2], &o).unwrap_err().code,
            "measure_invalid_input"
        );
        o.samples = Some(vec![SampleHandle {
            face: f(0, 0, 0),
            barycentric: Some([0.5, 0.5, 0.5]),
        }]);
        assert_eq!(
            run(&slab, &all[..2], &o).unwrap_err().code,
            "measure_invalid_input"
        );
        o.samples = Some(vec![SampleHandle {
            face: f(0, 0, 0),
            barycentric: Some([0.2, 0.3, 0.5]),
        }]);
        let r = run(&slab, &all[..2], &o).unwrap();
        assert!(
            (r.samples[0]
                .thickness
                .as_ref()
                .unwrap()
                .estimate_mm
                .unwrap()
                - 2.0)
                .abs()
                < 1e-9
        );
        for bad in [
            ThicknessOptions {
                max_distance_mm: 0.0,
                ..options(ScreenMode::Both)
            },
            ThicknessOptions {
                agreement_tolerance_mm: f64::NAN,
                ..options(ScreenMode::Both)
            },
            ThicknessOptions {
                min_thickness_mm: Some(-1.0),
                ..options(ScreenMode::Both)
            },
            ThicknessOptions {
                max_hits_per_ray: 0,
                ..options(ScreenMode::Both)
            },
        ] {
            assert_eq!(
                run(&slab, &all[..2], &bad).unwrap_err().code,
                "measure_invalid_input"
            );
        }
        assert!(
            serde_json::from_str::<ThicknessOptions>(
                r#"{"mode":"both","max_distance_mm":1,"agreement_tolerance_mm":1,"min_wall":1}"#
            )
            .is_err()
        );
        // Aggregate budget exhaustion is an error, never a partial or clear result.
        let tiny = MeasureLimits {
            max_work_steps: 10,
            ..MeasureLimits::default()
        };
        assert!(run_with(&slab, &all[..2], &options(ScreenMode::Both), &tiny).is_err());
        let flag = Arc::new(AtomicBool::new(true));
        let cancelled = MeasureLimits {
            cancellation: Some(flag),
            ..MeasureLimits::default()
        };
        let index = SpatialIndex::build(&slab, &SpatialLimits::default()).unwrap();
        assert_eq!(Work::new(&cancelled).err().unwrap().exit_code, 130);
        let _ = index;
    }

    /// A closed, connected U: the (x, z) outline P0..P7 = (0,0) (30,0) (30,20) (20,20) (20,5)
    /// (10,5) (10,20) (0,20), counter-clockwise, extruded over y in [0, 10]. Arms 10 mm thick
    /// (x 0..10 and 20..30), a 10 mm gap between them (x 10..20, z 5..20), a base 5 mm thick.
    /// Faces: 0..5 cap y=0 (normal -y), 6..11 cap y=10 (+y), then per outline edge i the side
    /// quad 12 + 2i, 13 + 2i with outward normal (dz, 0, -dx). Only outline vertices are used.
    fn u_shape() -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
        let outline = [
            [0., 0.],
            [30., 0.],
            [30., 20.],
            [20., 20.],
            [20., 5.],
            [10., 5.],
            [10., 20.],
            [0., 20.],
        ];
        let mut positions: Vec<[f64; 3]> = outline.iter().map(|&[x, z]| [x, 0., z]).collect();
        positions.extend(outline.iter().map(|&[x, z]| [x, 10., z]));
        let cap: [[u32; 3]; 6] = [
            [0, 1, 4],
            [0, 4, 5],
            [1, 2, 3],
            [1, 3, 4],
            [0, 5, 6],
            [0, 6, 7],
        ];
        let mut triangles: Vec<[u32; 3]> = cap.to_vec();
        triangles.extend(cap.iter().map(|&[a, b, c]| [a + 8, c + 8, b + 8]));
        for a in 0..8u32 {
            let b = (a + 1) % 8;
            triangles.push([a, a + 8, b + 8]);
            triangles.push([a, b + 8, b]);
        }
        (positions, triangles)
    }

    #[test]
    fn a_concave_connected_part_reports_its_gap_as_a_self_gap() {
        let a = asset(vec![mesh(&[u_shape()])], &[(0, IDENTITY)]);
        // Inner face of the left arm (outline edge P5 -> P6, x = 10, normal +x). An explicit
        // off-diagonal point avoids landing on the far quad's diagonal edge.
        let sample = SampleHandle {
            face: f(0, 0, 22),
            barycentric: Some([0.5, 0.25, 0.25]),
        };
        let mut o = options(ScreenMode::Both);
        o.samples = Some(vec![sample]);
        o.min_clearance_mm = Some(12.0);
        let r = run(&a, &[f(0, 0, 22)], &o).unwrap();
        let s = &r.samples[0];
        assert_eq!(s.point_mm, [10.0, 5.0, 8.75]);
        let c = s.clearance.as_ref().unwrap();
        assert_eq!(
            (c.status, c.consistent, c.same_component),
            (RayStatus::SelfGap, true, Some(true)),
            "{c:?}"
        );
        for v in [
            c.ray_mm,
            c.plane_mm,
            c.nearest_on_hit_face_mm,
            c.reverse_mm,
            c.section_mm,
        ] {
            assert!((v.unwrap() - 10.0).abs() < 1e-9, "{c:?}");
        }
        assert!([18, 19].contains(&c.hit_face.unwrap().face)); // right arm inner wall (P3 -> P4)
        assert_eq!(c.below_threshold, Some(true));
        // Through the arm's material to its outer wall (P7 -> P0, x = 0): a 10 mm wall.
        let t = s.thickness.as_ref().unwrap();
        assert_eq!(
            (t.status, t.consistent),
            (RayStatus::SameWall, true),
            "{t:?}"
        );
        assert!((t.estimate_mm.unwrap() - 10.0).abs() < 1e-9);
        assert_eq!(r.clearance.unwrap().below_threshold, vec![0]);
        assert_eq!((r.component_queries, r.shells_checked), (1, 1));
    }

    #[test]
    fn coincident_faces_of_conflicting_class_tie_and_stay_unknown() {
        // Box B rests on box A: B's bottom (normal -z) lies in A's top plane (normal +z) over
        // x 5..15, without shared vertices. A thickness probe from A's bottom reaches both at
        // exactly 2 mm, one exiting and one entering: a tie, never a certified wall.
        let a_box = cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false);
        let b_box = cuboid(([5., 0., 2.], [15., 20., 4.]), 0.0, false);
        let a = asset(vec![mesh(&[a_box, b_box])], &[(0, IDENTITY)]);
        let mut o = options(ScreenMode::Thickness);
        o.min_thickness_mm = Some(3.0);
        let r = run(&a, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert_eq!((m.status, m.consistent), (RayStatus::Tied, false), "{m:?}");
            assert!((m.ray_mm.unwrap() - 2.0).abs() < 1e-12);
            assert_eq!(m.below_threshold, None);
            assert!(m.reverse_mm.is_none() && m.section_mm.is_none());
        }
        let t = r.thickness.unwrap();
        assert_eq!((t.consistent, t.sampled_min_consistent_mm), (0, None));
        assert_eq!(t.status_counts.get("tied"), Some(&2));
        assert!(t.below_threshold.is_empty() && t.possibly_below_threshold.len() == 2);
    }

    #[test]
    fn an_inconclusive_requested_section_is_uncertain_not_agreement() {
        // A closed 20 x 20 x 2 slab whose top is a fan around a centre vertex (10, 10, 2).
        // The sample (10, 15, 0) on face 0 puts the section plane at x = 10, through that
        // centre vertex: the top fan faces touching it there are diagnosed, so the section
        // cannot corroborate. The ray, plane and reverse estimators still agree on 2 mm.
        let (mut p, t) = cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false);
        p.push([10., 10., 2.]);
        let mut triangles = vec![t[0], t[1], [8, 4, 5], [8, 5, 7], [8, 7, 6], [8, 6, 4]];
        triangles.extend_from_slice(&t[4..]);
        let a = asset(vec![mesh(&[(p, triangles)])], &[(0, IDENTITY)]);
        let mut o = options(ScreenMode::Thickness);
        o.samples = Some(vec![SampleHandle {
            face: f(0, 0, 0),
            barycentric: Some([0.25, 0.25, 0.5]),
        }]);
        let r = run(&a, &[f(0, 0, 0)], &o).unwrap();
        assert_eq!(r.samples[0].point_mm, [10.0, 15.0, 0.0]);
        let m = r.samples[0].thickness.as_ref().unwrap();
        assert_eq!(m.status, RayStatus::SameWall, "{m:?}");
        for v in [m.ray_mm, m.plane_mm, m.reverse_mm] {
            assert!((v.unwrap() - 2.0).abs() < 1e-9, "{m:?}");
        }
        assert_eq!(
            (
                m.section_mm,
                m.section_unavailable,
                m.reverse_unavailable,
                m.consistent
            ),
            (None, true, false, false),
            "{m:?}"
        );
        assert_eq!((r.section_checks_run, r.section_checks_unavailable), (1, 1));
        let t = r.thickness.unwrap();
        assert_eq!(
            (
                t.consistent,
                t.estimator_disagreement,
                t.sampled_min_consistent_mm
            ),
            (0, 1, None)
        );
        // Without a requested section the other estimators decide.
        o.max_section_checks = 0;
        let r = run(&a, &[f(0, 0, 0)], &o).unwrap();
        let m = r.samples[0].thickness.as_ref().unwrap();
        assert!(m.consistent && !m.section_unavailable, "{m:?}");
    }

    #[test]
    fn explicit_weights_are_normalized_and_interpolated_locally() {
        // The slab far from the origin: the point is formed from local edge vectors.
        let far = [
            [1., 0., 0., 1e7],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ];
        let a = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false)])],
            &[(0, far)],
        );
        let sample = |b: [f64; 3]| {
            let mut o = options(ScreenMode::Thickness);
            o.samples = Some(vec![SampleHandle {
                face: f(0, 0, 0),
                barycentric: Some(b),
            }]);
            o
        };
        // Face 0 corners (world): (1e7, 0, 0), (1e7, 20, 0), (1e7 + 20, 20, 0).
        let r = run(&a, &[f(0, 0, 0)], &sample([0.2, 0.3, 0.5])).unwrap();
        assert_eq!(r.samples[0].point_mm, [1e7 + 10.0, 16.0, 0.0]);
        let m = r.samples[0].thickness.as_ref().unwrap();
        assert!(
            m.consistent && (m.estimate_mm.unwrap() - 2.0).abs() < 1e-9,
            "{m:?}"
        );
        // The section at x = 1e7 + 10 corroborates: the default tolerance is widened to the
        // coordinate floor 64 eps (1e7 + 20) = 1.4e-7 mm. That covers the rounding `section`
        // assigns at this magnitude (8 eps * 2 * (1e7 + 10) = 3.6e-8 mm), which the
        // extent-only 1e-9 x sqrt(804) = 2.8e-8 mm did not.
        assert!(
            (m.section_mm.unwrap() - 2.0).abs() < 1e-9 && !m.section_unavailable,
            "{m:?}"
        );
        assert_eq!(r.section_checks_unavailable, 0);
        let floor = 64.0 * f64::EPSILON * (1e7 + 20.0);
        assert_eq!(
            (r.coordinate_floor_mm, r.numeric_tolerance_mm),
            (floor, floor)
        );
        assert!(floor > 8.0 * f64::EPSILON * 2.0 * (1e7 + 20.0) && !r.precision_insufficient);
        // A sum within 1e-12 of one is accepted and normalized; the point moves negligibly.
        let r = run(&a, &[f(0, 0, 0)], &sample([0.25, 0.25, 0.5 + 4e-13])).unwrap();
        let p = r.samples[0].point_mm;
        assert!(
            (p[0] - (1e7 + 10.0)).abs() < 1e-8 && (p[1] - 15.0).abs() < 1e-9,
            "{p:?}"
        );
        assert!(r.samples[0].thickness.as_ref().unwrap().consistent);
        // Beyond the tolerance it is refused.
        let e = run(&a, &[f(0, 0, 0)], &sample([0.25, 0.25, 0.5 + 1e-9])).unwrap_err();
        assert_eq!(e.code, "measure_invalid_input");
    }

    #[test]
    fn precision_beyond_the_coordinate_floor_is_never_certified() {
        let far = [
            [1., 0., 0., 1e7],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ];
        let a = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false)])],
            &[(0, far)],
        );
        let floor = 64.0 * f64::EPSILON * (1e7 + 20.0); // about 1.4e-7 mm
        // Asking for 1e-8 mm agreement at x = 1e7 exceeds the achievable precision: every
        // estimator reads 2 mm, yet nothing is consistent and no threshold is certified.
        let mut o = options(ScreenMode::Thickness);
        o.agreement_tolerance_mm = 1e-8;
        o.min_thickness_mm = Some(3.0);
        let r = run(&a, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        assert!(r.precision_insufficient && r.coordinate_floor_mm == floor);
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert_eq!(
                (m.status, m.consistent, m.below_threshold),
                (RayStatus::SameWall, false, None),
                "{m:?}"
            );
            assert!((m.estimate_mm.unwrap() - 2.0).abs() < 1e-6);
        }
        let t = r.thickness.unwrap();
        assert_eq!((t.consistent, t.sampled_min_consistent_mm), (0, None));
        assert!(t.below_threshold.is_empty() && t.possibly_below_threshold.len() == 2);
        // An explicit numeric tolerance below the floor is used as given, not raised: the
        // section cannot resolve the plane there, so it is unavailable and nothing agrees.
        let mut o = options(ScreenMode::Thickness);
        o.numeric_tolerance_mm = Some(1e-9);
        let r = run(&a, &[f(0, 0, 0), f(0, 0, 1)], &o).unwrap();
        assert_eq!(r.numeric_tolerance_mm, 1e-9);
        assert!(!r.precision_insufficient); // floor 1.4e-7 < agreement 1e-6
        for s in &r.samples {
            let m = s.thickness.as_ref().unwrap();
            assert_eq!(
                (m.status, m.section_unavailable, m.consistent),
                (RayStatus::SameWall, true, false),
                "{m:?}"
            );
            assert!((m.ray_mm.unwrap() - 2.0).abs() < 1e-6);
        }
        assert_eq!(r.section_checks_unavailable, 2);
        // Near the origin the floor is negligible and the default is the extent tolerance.
        let near = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false)])],
            &[(0, IDENTITY)],
        );
        let r = run(&near, &[f(0, 0, 0)], &options(ScreenMode::Thickness)).unwrap();
        assert_eq!(r.numeric_tolerance_mm, 1e-9 * 804.0_f64.sqrt());
        assert!(r.coordinate_floor_mm < r.numeric_tolerance_mm && !r.precision_insufficient);
    }

    #[test]
    fn failed_calls_release_their_charges_and_retained_text_is_admitted() {
        // Sol3 finding 1: an invalid second explicit sample is found after the sample vector
        // was admitted; the failed call must leave the shared Work as it found it.
        let slab = asset(
            vec![mesh(&[cuboid(([0., 0., 0.], [20., 20., 2.]), 0.0, false)])],
            &[(0, IDENTITY)],
        );
        let index = SpatialIndex::build(&slab, &SpatialLimits::default()).unwrap();
        let selection = FaceSet::from_faces(&slab, [f(0, 0, 0), f(0, 0, 1)]).unwrap();
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let mut o = options(ScreenMode::Thickness);
        o.samples = Some(vec![
            SampleHandle {
                face: f(0, 0, 0),
                barycentric: None,
            },
            SampleHandle {
                face: f(0, 0, 4),
                barycentric: None,
            },
        ]);
        let e = screen_thickness(&slab, &index, &selection, &o, &mut work).unwrap_err();
        assert_eq!(
            (e.code.as_str(), work.resident_bytes()),
            ("measure_invalid_input", 0)
        );
        // A later independent measurement on the same Work is unaffected, and its retained
        // report text (schema, frame, method, sampling, notes) is charged.
        let r = screen_thickness(
            &slab,
            &index,
            &selection,
            &options(ScreenMode::Thickness),
            &mut work,
        )
        .unwrap();
        let text: usize = [&r.schema, &r.frame, &r.method, &r.sampling]
            .iter()
            .map(|s| s.len())
            .sum::<usize>()
            + r.notes
                .iter()
                .map(|n| n.len() + size_of::<String>())
                .sum::<usize>();
        assert!(
            work.resident_bytes() >= text as u64,
            "{} < {text}",
            work.resident_bytes()
        );
        // Sol3 finding 3: aggregate ray work never exceeds what the call charged.
        assert!(r.ray_node_visits + r.ray_candidate_tests <= r.work_steps);
        // A tight step allowance fails as a budget error, within the limit, charges released.
        let tight = MeasureLimits {
            max_work_steps: 40,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&tight).unwrap();
        let e = screen_thickness(
            &slab,
            &index,
            &selection,
            &options(ScreenMode::Both),
            &mut work,
        )
        .unwrap_err();
        assert!(e.code.ends_with("budget_exceeded"), "{e:?}");
        assert!(work.steps() <= 40 && work.resident_bytes() == 0);
    }

    #[test]
    fn a_shell_check_refused_for_budget_is_a_located_error_not_unqualified_samples() {
        // Sol3 finding 2: 84 separate boxes (1008 triangles) need about 320 B per triangle of
        // checker working memory; 100 kB leaves the checker far less after the retained shell
        // table. The native check returns an Unchecked shell section, which must surface.
        let boxes: Vec<_> = (0..84)
            .map(|i| {
                let x = 3.0 * i as f64;
                cuboid(([x, 0., 0.], [x + 1., 1., 1.]), 0.0, false)
            })
            .collect();
        let a = asset(vec![mesh(&boxes)], &[(0, IDENTITY)]);
        let index = SpatialIndex::build(&a, &SpatialLimits::default()).unwrap();
        let selection = FaceSet::from_faces(&a, [f(0, 0, 0)]).unwrap();
        let limits = MeasureLimits {
            max_bytes: 100_000,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        let e = screen_thickness(
            &a,
            &index,
            &selection,
            &options(ScreenMode::Both),
            &mut work,
        )
        .unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref()),
            ("measure_budget_exceeded", Some("shell_check")),
            "{e:?}"
        );
        assert!(e.message.contains("max_bytes"), "{}", e.message);
        assert_eq!(work.resident_bytes(), 0);
        // With room, the same selection is screened and the shells are reported.
        let r = run(&a, &[f(0, 0, 0)], &options(ScreenMode::Thickness)).unwrap();
        assert_eq!(
            (r.shells_checked, r.shells_truncated, r.shell_findings),
            (84, false, 0)
        );
        assert_eq!(statuses(&r, true), vec![RayStatus::SameWall]);
    }

    #[test]
    fn distance_helpers_match_hand_values() {
        let t = WorldTriangle {
            face: f(0, 0, 0),
            positions: [[0., 0., 0.], [2., 0., 0.], [0., 2., 0.]],
        };
        assert!((point_triangle_distance([0.5, 0.5, 3.0], &t) - 3.0).abs() < 1e-12);
        assert!((point_triangle_distance([-3.0, -4.0, 0.0], &t) - 5.0).abs() < 1e-12);
        assert!((point_triangle_distance([2.0, 2.0, 0.0], &t) - 2.0_f64.sqrt()).abs() < 1e-12);
        assert!((point_triangle_distance([1.0, -1.0, 0.0], &t) - 1.0).abs() < 1e-12);
        assert!(
            (point_segment_distance([1., 1., 0.], [0., 0., 0.], [2., 0., 0.]) - 1.0).abs() < 1e-12
        );
        assert!(
            (point_segment_distance([3., 0., 4.], [0., 0., 0.], [0., 0., 0.]) - 5.0).abs() < 1e-12
        );
    }
}
