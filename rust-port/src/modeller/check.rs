//! FM04 native geometric checks over an imported asset, without repair.
//!
//! Declared scope: exact query topology (coincident positions share an identity only
//! for queries; stored data is never welded or reordered), degenerate and duplicate
//! faces, boundary and non-manifold edges, non-manifold (bow-tie) vertices, winding
//! coherence, closed-shell orientation with nested cavities, and the spatial
//! intersection kernel's report. A refused budget, a cancelled or timed-out run, an
//! ambiguous containment and an unresolved contact are `unchecked`, never clear.
//! Geometric validity does not establish printability, strength or appearance.
mod shells;
mod topology;

use super::import::validate_asset;
use super::intersection::{self, IntersectionOptions, IntersectionStatus, PairKind};
use super::mesh::{ImportLimits, Matrix4, ModelAsset, ModelError, ModelResult};
use super::spatial::{FaceRef, SpatialIndex};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const CHECK_SCHEMA: &str = "3dp/model-check/1";

/// Estimated (not measured, not an allocator bound) working bytes per examined face,
/// charged before topology allocation: identity map entry and positions, corners, face
/// reference, three edge uses, neighbours, incidence, component and class tables.
/// It gates `max_bytes` as a planning estimate only; RSS must be measured separately.
const BYTES_PER_FACE: u64 = 320;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellScope {
    /// Each object alone, in mesh-local coordinates. Orientation includes the sign of
    /// the object's transform. Nesting across objects is not evaluated.
    #[default]
    PerObject,
    /// All objects as one unit in world coordinates (exact world-position identity).
    World,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckLimits {
    pub max_triangles: usize,
    pub max_bytes: u64,
    /// Located examples kept per section; counts are always complete for covered work.
    pub max_examples: usize,
    pub max_shell_records: usize,
    /// Triangle visits spent on winding-number containment tests.
    pub max_containment_visits: u64,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for CheckLimits {
    fn default() -> Self {
        Self {
            max_triangles: 5_000_000,
            max_bytes: 2 * 1024 * 1024 * 1024,
            max_examples: 16,
            max_shell_records: 256,
            max_containment_visits: 500_000_000,
            max_elapsed_ms: 300_000,
            cancellation: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckOptions {
    pub scope: ShellScope,
    pub limits: CheckLimits,
    /// `None` leaves the intersection section unchecked ("not requested").
    pub intersections: Option<IntersectionOptions>,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            scope: ShellScope::default(),
            limits: CheckLimits::default(),
            intersections: Some(IntersectionOptions::default()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Completed,
    Failed,
    Unchecked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckName {
    DegenerateFaces,
    DuplicateFaces,
    BoundaryEdges,
    NonmanifoldEdges,
    NonmanifoldVertices,
    WindingCoherence,
    ShellOrientation,
    Intersections,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub kind: String,
    pub faces: Vec<FaceRef>,
    /// World millimetres.
    pub location_mm: Option<[f64; 3]>,
    /// World millimetres `[lo, hi]` around the finding, when the section computes one
    /// (intersection pairs: the overlap of the two triangles' bounding boxes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox_mm: Option<[[f64; 3]; 2]>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckSection {
    pub check: CheckName,
    pub status: CheckStatus,
    pub findings: u64,
    pub inconclusive: u64,
    /// What one finding counts: faces, edges, vertices, shells or face_pairs.
    pub unit: &'static str,
    /// What `covered` and `total` count (faces or triangles). `covered` only includes
    /// work that finished; a stopped or unresolved remainder keeps it below `total`.
    pub coverage_unit: &'static str,
    pub covered: u64,
    pub total: u64,
    pub examples: Vec<Finding>,
    pub inconclusive_examples: Vec<Finding>,
    pub examples_truncated: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellOrientation {
    Outward,
    Inward,
    Unresolved,
    NotClosedManifold,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShellRecord {
    pub object: Option<usize>,
    pub faces: u64,
    pub example_face: FaceRef,
    pub closed: bool,
    pub signed_volume_mm3: Option<f64>,
    pub orientation: ShellOrientation,
    pub nesting_depth: Option<u32>,
    pub expected_orientation: Option<ShellOrientation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Clear,
    DefectsFound,
    Incomplete,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Inventory {
    pub objects: u64,
    pub triangles: u64,
    pub units: u64,
    pub units_completed: u64,
    pub vertices: u64,
    pub edges: u64,
    pub components: u64,
    pub closed_shells: u64,
    pub excluded_degenerate_faces: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckReport {
    pub schema: &'static str,
    pub scope: ShellScope,
    pub verdict: Verdict,
    pub all_clear: bool,
    pub inventory: Inventory,
    pub checks: Vec<CheckSection>,
    pub shells: Vec<ShellRecord>,
    pub shells_truncated: bool,
    pub scope_notes: Vec<String>,
    pub does_not_establish: Vec<&'static str>,
}

impl CheckReport {
    pub fn section(&self, check: CheckName) -> Option<&CheckSection> {
        self.checks.iter().find(|s| s.check == check)
    }
}

pub(crate) struct Stop(String);

/// Work actually consumed by one check. The counters remain available when a
/// section is unchecked or the checker returns an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckWork {
    /// Array-length admission for the existing full structural validation scan.
    pub validation_steps: u64,
    pub topology_steps: u64,
    pub shell_steps: u64,
    pub containment_visits: u64,
    pub index_node_visits: u64,
    pub index_candidate_tests: u64,
    pub intersection_node_visits: u64,
    pub intersection_candidate_tests: u64,
    pub aggregate_exhausted: bool,
}

impl CheckWork {
    pub fn total_steps(&self) -> u64 {
        [
            self.validation_steps,
            self.topology_steps,
            self.shell_steps,
            self.containment_visits,
            self.index_node_visits,
            self.index_candidate_tests,
            self.intersection_node_visits,
            self.intersection_candidate_tests,
        ]
        .into_iter()
        .fold(0_u64, u64::saturating_add)
    }
}

#[derive(Clone, Copy)]
enum WorkKind {
    Validation,
    Topology,
    Shell,
    Containment,
    IndexNodes,
    IndexCandidates,
    IntersectionNodes,
    IntersectionCandidates,
}

struct Budget {
    start: Instant,
    limit: Duration,
    cancel: Option<Arc<AtomicBool>>,
    ticks: u32,
    max_work_steps: Option<u64>,
    work: CheckWork,
}

impl Budget {
    fn new(limits: &CheckLimits, max_work_steps: Option<u64>) -> Self {
        Self {
            start: Instant::now(),
            limit: Duration::from_millis(limits.max_elapsed_ms),
            cancel: limits.cancellation.clone(),
            ticks: 0,
            max_work_steps,
            work: CheckWork::default(),
        }
    }

    fn remaining_steps(&self) -> u64 {
        self.max_work_steps
            .map(|limit| limit.saturating_sub(self.work.total_steps()))
            .unwrap_or(u64::MAX)
    }

    fn charge(&mut self, kind: WorkKind, count: u64) -> Result<(), Stop> {
        let next = self.work.total_steps().checked_add(count);
        if next.is_none_or(|value| self.max_work_steps.is_some_and(|limit| value > limit)) {
            self.work.aggregate_exhausted = true;
            return Err(Stop(format!(
                "max_work_steps {} exhausted",
                self.max_work_steps.unwrap_or(u64::MAX)
            )));
        }
        let slot = match kind {
            WorkKind::Validation => &mut self.work.validation_steps,
            WorkKind::Topology => &mut self.work.topology_steps,
            WorkKind::Shell => &mut self.work.shell_steps,
            WorkKind::Containment => &mut self.work.containment_visits,
            WorkKind::IndexNodes => &mut self.work.index_node_visits,
            WorkKind::IndexCandidates => &mut self.work.index_candidate_tests,
            WorkKind::IntersectionNodes => &mut self.work.intersection_node_visits,
            WorkKind::IntersectionCandidates => &mut self.work.intersection_candidate_tests,
        };
        *slot = slot.saturating_add(count);
        Ok(())
    }

    fn topology(&mut self, count: u64) -> Result<(), Stop> {
        self.charge(WorkKind::Topology, count)
    }

    fn shell(&mut self, count: u64) -> Result<(), Stop> {
        self.charge(WorkKind::Shell, count)
    }

    fn containment(&mut self, count: u64) -> Result<(), Stop> {
        self.charge(WorkKind::Containment, count)
    }

    fn poll(&mut self) -> Result<(), Stop> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % 1024 == 0 {
            self.check()
        } else {
            Ok(())
        }
    }

    fn remaining_ms(&self) -> u64 {
        u64::try_from(self.limit.saturating_sub(self.start.elapsed()).as_millis())
            .unwrap_or(u64::MAX)
    }

    fn check(&self) -> Result<(), Stop> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(Stop("cancelled".into()));
        }
        if self.start.elapsed() > self.limit {
            return Err(Stop(format!(
                "max_elapsed_ms {} exhausted",
                self.limit.as_millis()
            )));
        }
        Ok(())
    }
}

struct Section {
    out: CheckSection,
    max_examples: usize,
}

impl Section {
    fn new(
        check: CheckName,
        unit: &'static str,
        coverage_unit: &'static str,
        total: u64,
        max_examples: usize,
    ) -> Self {
        Self {
            out: CheckSection {
                check,
                status: CheckStatus::Unchecked,
                findings: 0,
                inconclusive: 0,
                unit,
                coverage_unit,
                covered: 0,
                total,
                examples: Vec::new(),
                inconclusive_examples: Vec::new(),
                examples_truncated: false,
                reason: None,
            },
            max_examples,
        }
    }

    fn find(&mut self, make: impl FnOnce() -> Finding) {
        self.out.findings += 1;
        if self.out.examples.len() < self.max_examples {
            self.out.examples.push(make());
        } else {
            self.out.examples_truncated = true;
        }
    }

    fn note(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.out.reason = Some(match self.out.reason.take() {
            Some(own) => format!("{own}; {reason}"),
            None => reason,
        });
    }

    fn inconclusive(&mut self, make: impl FnOnce() -> Finding) {
        self.out.inconclusive += 1;
        if self.out.inconclusive_examples.len() < self.max_examples {
            self.out.inconclusive_examples.push(make());
        } else {
            self.out.examples_truncated = true;
        }
    }

    /// Failed on any finding; otherwise Completed only with full coverage, no stop and
    /// no inconclusive item.
    fn finish(mut self, stop: Option<&str>) -> CheckSection {
        let complete = stop.is_none() && self.out.covered >= self.out.total;
        self.out.status = if self.out.findings > 0 {
            CheckStatus::Failed
        } else if !complete || self.out.inconclusive > 0 {
            CheckStatus::Unchecked
        } else {
            CheckStatus::Completed
        };
        let why = match (stop, complete, self.out.inconclusive) {
            (Some(stop), _, _) => Some(format!("stopped: {stop}; coverage is partial")),
            (None, false, _) => Some(format!(
                "covered {} of {} {}",
                self.out.covered, self.out.total, self.out.coverage_unit
            )),
            (None, true, n) if n > 0 => Some(format!("{n} inconclusive items")),
            _ => None,
        };
        if let Some(why) = why {
            self.note(why);
        }
        self.out
    }
}

fn finding(
    kind: &str,
    faces: Vec<FaceRef>,
    location_mm: Option<[f64; 3]>,
    detail: Option<String>,
) -> Finding {
    Finding {
        kind: kind.into(),
        faces,
        location_mm,
        bbox_mm: None,
        detail,
    }
}

fn apply(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

fn unbounded() -> ImportLimits {
    ImportLimits {
        max_source_bytes: u64::MAX,
        max_decoded_bytes: u64::MAX,
        max_vertices: usize::MAX,
        max_triangles: usize::MAX,
        max_objects: usize::MAX,
        max_texture_bytes: u64::MAX,
    }
}

/// Admit the explicit array walks in `validate_asset` without walking their
/// elements here. Nested material metadata remains subject to import's own
/// decoded-byte limits; this count is a structural scan allowance, not cycles.
fn validation_scan_steps(asset: &ModelAsset) -> Option<u64> {
    let mut steps = u64::try_from(asset.meshes.len())
        .ok()?
        .checked_add(u64::try_from(asset.objects.len()).ok()?.checked_mul(2)?)?
        .checked_add(u64::try_from(asset.materials.len()).ok()?)?
        .checked_add(u64::try_from(asset.textures.len()).ok()?)?
        .checked_add(u64::try_from(asset.diagnostics.len()).ok()?)?;
    for mesh in &asset.meshes {
        let positions = u64::try_from(mesh.positions.len()).ok()?;
        let triangles = u64::try_from(mesh.triangles.len()).ok()?;
        steps = steps
            .checked_add(positions)?
            .checked_add(triangles)?
            .checked_add(u64::try_from(mesh.face_materials.len()).ok()?)?;
        for len in [
            mesh.corner_normals.as_ref().map(Vec::len).unwrap_or(0),
            mesh.corner_uv0.as_ref().map(Vec::len).unwrap_or(0),
            mesh.corner_colours.as_ref().map(Vec::len).unwrap_or(0),
        ] {
            steps = steps.checked_add(u64::try_from(len).ok()?)?;
        }
    }
    for object in &asset.objects {
        if let Some(mesh) = asset.meshes.get(object.mesh) {
            steps = steps.checked_add(u64::try_from(mesh.positions.len()).ok()?)?;
        }
    }
    Some(steps)
}

/// Run every declared check. Only a representationally invalid asset is an error;
/// damaged geometry and exhausted budgets are reported, never refused as all-clear.
pub fn check_asset(asset: &ModelAsset, options: &CheckOptions) -> ModelResult<CheckReport> {
    check_asset_impl(asset, options, None).0
}

/// Run the same checks with one caller-supplied work allowance. Work is charged
/// while traversing, and the consumed counters survive a bounded refusal.
pub fn check_asset_observed(
    asset: &ModelAsset,
    options: &CheckOptions,
    max_work_steps: u64,
) -> (ModelResult<CheckReport>, CheckWork) {
    check_asset_impl(asset, options, Some(max_work_steps))
}

fn check_asset_impl(
    asset: &ModelAsset,
    options: &CheckOptions,
    max_work_steps: Option<u64>,
) -> (ModelResult<CheckReport>, CheckWork) {
    let mut budget = Budget::new(&options.limits, max_work_steps);
    let result = (|| -> ModelResult<CheckReport> {
        validate_options(options)?;
        let limits = &options.limits;
        // One deadline and cancellation flag for every stage, started before the first full
        // mesh scan (asset validation) and shared by intersections, topology and shells.
        let validation_stop = if max_work_steps.is_some() {
            if let Err(Stop(reason)) = budget.check() {
                Some(reason)
            } else {
                match validation_scan_steps(asset) {
                    Some(steps) => budget
                        .charge(WorkKind::Validation, steps)
                        .err()
                        .map(|s| s.0),
                    None => {
                        budget.work.aggregate_exhausted = true;
                        Some("validation scan count overflow".into())
                    }
                }
            }
        } else {
            None
        };
        if validation_stop.is_none() {
            validate_asset(asset, &unbounded())?;
        }
        let max = limits.max_examples;
        let triangles: u64 = asset
            .objects
            .iter()
            .map(|o| {
                asset
                    .meshes
                    .get(o.mesh)
                    .map_or(0, |mesh| mesh.triangles.len() as u64)
            })
            .sum();
        let mut inventory = Inventory {
            objects: asset.objects.len() as u64,
            triangles,
            ..Inventory::default()
        };
        // Every topology and shell section covers the instanced faces; `covered` grows only
        // as whole units finish, and for shells only by faces with a determinate verdict.
        let faces_section = |check: CheckName, unit: &'static str| {
            Section::new(check, unit, "faces", triangles, max)
        };
        let mut topo = topology::Sections {
            degenerate: faces_section(CheckName::DegenerateFaces, "faces"),
            duplicate: faces_section(CheckName::DuplicateFaces, "faces"),
            boundary: faces_section(CheckName::BoundaryEdges, "edges"),
            edges: faces_section(CheckName::NonmanifoldEdges, "edges"),
            vertices: faces_section(CheckName::NonmanifoldVertices, "vertices"),
            winding: faces_section(CheckName::WindingCoherence, "edges"),
        };
        let mut shell = faces_section(CheckName::ShellOrientation, "shells");
        let mut records = Vec::new();
        let mut records_truncated = false;
        let mut scope_notes = Vec::new();

        let refusal = if triangles == 0 {
            Some("no instanced triangles to check".to_string())
        } else if triangles > limits.max_triangles as u64 {
            Some(format!(
                "{triangles} instanced triangles exceed max_triangles {}",
                limits.max_triangles
            ))
        } else if triangles.saturating_mul(BYTES_PER_FACE) > limits.max_bytes {
            Some(format!(
                "estimated {} working bytes exceed max_bytes {}",
                triangles.saturating_mul(BYTES_PER_FACE),
                limits.max_bytes
            ))
        } else if triangles.saturating_mul(3) >= u64::from(u32::MAX) {
            Some("instanced corners exceed the u32 query index space".to_string())
        } else {
            None
        };
        let mut stop =
            validation_stop.or_else(|| refusal.map(|r| format!("aggregate refusal: {r}")));
        if stop.is_none() {
            if let Err(Stop(reason)) = budget.check() {
                stop = Some(reason);
            }
        }
        // Aggregate refusal skips the intersection kernel entirely (no index is built).
        let intersections = intersections_section(
            asset,
            options.intersections.as_ref(),
            triangles,
            limits,
            &mut budget,
            stop.as_deref(),
        )?;
        if stop.is_none() {
            let units: Vec<Vec<usize>> = match options.scope {
                ShellScope::PerObject => (0..asset.objects.len()).map(|o| vec![o]).collect(),
                ShellScope::World => vec![(0..asset.objects.len()).collect()],
            };
            if options.scope == ShellScope::PerObject && asset.objects.len() > 1 {
                scope_notes.push(format!(
                "per_object scope: shell nesting across the {} objects is not evaluated; a shell inside another object's bounds is left inconclusive (use world scope). Cross-object contacts are covered only by the intersection section's own scope",
                asset.objects.len()
            ));
            }
            inventory.units = units.len() as u64;
            let mut visits = 0_u64;
            let mut all_foreign: Vec<shells::Foreign> = Vec::new();
            if options.scope == ShellScope::PerObject && asset.objects.len() > 1 {
                match object_world_bounds(asset, &mut budget) {
                    Ok(found) => all_foreign = found,
                    Err(Stop(reason)) => stop = Some(reason),
                }
            }
            for objects in &units {
                if stop.is_some() {
                    break;
                }
                let foreign: Vec<&shells::Foreign> = all_foreign
                    .iter()
                    .filter(|f| !objects.contains(&f.object))
                    .collect();
                let result = (|| -> Result<(), Stop> {
                    budget.check()?;
                    let unit = topology::build_unit(
                        asset,
                        objects,
                        options.scope == ShellScope::World,
                        &mut budget,
                    )?;
                    budget.check()?;
                    let analysed = topology::analyse(&unit, &mut budget, &mut topo)?;
                    budget.check()?;
                    let closed = shells::analyse(
                        &unit,
                        &analysed,
                        &foreign,
                        &mut budget,
                        limits,
                        &mut visits,
                        &mut shell,
                        &mut records,
                        &mut records_truncated,
                    )?;
                    let faces = unit.faces.len() as u64;
                    for s in [
                        &mut topo.degenerate,
                        &mut topo.duplicate,
                        &mut topo.boundary,
                        &mut topo.edges,
                        &mut topo.vertices,
                        &mut topo.winding,
                    ] {
                        s.out.covered += faces;
                    }
                    inventory.vertices += unit.points.len() as u64;
                    inventory.edges += analysed.edges;
                    inventory.components += analysed.components() as u64;
                    inventory.closed_shells += closed;
                    inventory.excluded_degenerate_faces += analysed.excluded;
                    Ok(())
                })();
                if let Err(Stop(reason)) = result {
                    stop = Some(reason);
                    break;
                }
                inventory.units_completed += 1;
            }
            if stop.is_none() {
                let open = inventory.components - inventory.closed_shells;
                if open > 0 {
                    shell.note(format!(
                    "{open} components are not closed, manifold, coherently wound shells; their orientation is not evaluated"
                ));
                }
                if inventory.excluded_degenerate_faces > 0 {
                    shell.note(format!(
                        "{} repeated-vertex faces belong to no shell",
                        inventory.excluded_degenerate_faces
                    ));
                }
            }
        }

        let stop = stop.as_deref();
        let checks = vec![
            topo.degenerate.finish(stop),
            topo.duplicate.finish(stop),
            topo.boundary.finish(stop),
            topo.edges.finish(stop),
            topo.vertices.finish(stop),
            topo.winding.finish(stop),
            shell.finish(stop),
            intersections,
        ];

        let verdict = if checks.iter().any(|s| s.status == CheckStatus::Failed) {
            Verdict::DefectsFound
        } else if checks.iter().any(|s| s.status == CheckStatus::Unchecked) {
            Verdict::Incomplete
        } else {
            Verdict::Clear
        };
        Ok(CheckReport {
            schema: CHECK_SCHEMA,
            scope: options.scope,
            verdict,
            all_clear: verdict == Verdict::Clear,
            inventory,
            checks,
            shells: records,
            shells_truncated: records_truncated,
            scope_notes,
            does_not_establish: vec![
                "printability or manufacturing coverage",
                "wall thickness, strength or safe support removal",
                "appearance, normals or material correctness",
                "semantic or anatomical correctness",
            ],
        })
    })();
    (result, budget.work)
}

fn pair_kind(kind: &PairKind) -> &'static str {
    match kind {
        PairKind::Disjoint => "disjoint",
        PairKind::SharedBoundary => "shared_boundary",
        PairKind::ProperCrossing => "proper_crossing",
        PairKind::CoplanarOverlap => "coplanar_overlap",
        PairKind::Contact => "contact",
        PairKind::Unresolved => "unresolved",
    }
}

/// World bounds of every object's triangle-referenced vertices (per-object scope only).
fn object_world_bounds(
    asset: &ModelAsset,
    budget: &mut Budget,
) -> Result<Vec<shells::Foreign>, Stop> {
    let mut out = Vec::with_capacity(asset.objects.len());
    for (object, o) in asset.objects.iter().enumerate() {
        let mesh = &asset.meshes[o.mesh];
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for triangle in &mesh.triangles {
            budget.poll()?;
            budget.shell(1)?;
            for &v in triangle {
                let w = apply(&o.transform, mesh.positions[v as usize]);
                for k in 0..3 {
                    lo[k] = lo[k].min(w[k]);
                    hi[k] = hi[k].max(w[k]);
                }
            }
        }
        if !mesh.triangles.is_empty() {
            out.push(shells::Foreign { object, lo, hi });
        }
    }
    Ok(out)
}

fn validate_options(options: &CheckOptions) -> ModelResult<()> {
    let invalid = |field: &str, message: &str| {
        let mut error = ModelError::new("check_invalid_options", message, 2);
        error.field = Some(field.into());
        error.hint =
            "Correct the check request; limits are integers and tolerances finite and nonnegative."
                .into();
        error
    };
    let limits = &options.limits;
    if limits.max_elapsed_ms == 0 {
        return Err(invalid(
            "limits.max_elapsed_ms",
            "max_elapsed_ms must be positive",
        ));
    }
    if limits.max_examples > 100_000 {
        return Err(invalid(
            "limits.max_examples",
            "max_examples must be at most 100000",
        ));
    }
    if limits.max_shell_records > 1_000_000 {
        return Err(invalid(
            "limits.max_shell_records",
            "max_shell_records must be at most 1000000",
        ));
    }
    // The child request is validated even when an aggregate refusal later skips it.
    if let Some(i) = &options.intersections {
        if !i.contact_tolerance_mm.is_finite() || i.contact_tolerance_mm < 0.0 {
            return Err(invalid(
                "intersections.contact_tolerance_mm",
                "contact_tolerance_mm must be finite and nonnegative",
            ));
        }
        if i.limits.leaf_size == 0 {
            return Err(invalid(
                "intersections.limits.leaf_size",
                "leaf_size must be positive",
            ));
        }
    }
    Ok(())
}

/// The child's intersection limits, tightened to the aggregate check: never more
/// triangles, bytes or remaining time than the whole check allows. The aggregate
/// cancellation flag reaches the kernel; a child flag is honoured at stage start.
fn clamp_intersection_options(
    child: &IntersectionOptions,
    aggregate: &CheckLimits,
    remaining_ms: u64,
) -> IntersectionOptions {
    let mut clamped = child.clone();
    clamped.limits.max_triangles = clamped.limits.max_triangles.min(aggregate.max_triangles);
    clamped.limits.max_bytes = clamped.limits.max_bytes.min(aggregate.max_bytes);
    clamped.limits.max_elapsed_ms = clamped.limits.max_elapsed_ms.min(remaining_ms);
    if let Some(cancel) = &aggregate.cancellation {
        clamped.limits.cancellation = Some(cancel.clone());
    }
    clamped
}

/// Coverage is measured in instanced triangles: all of them once the kernel reports
/// complete coverage, none otherwise (the kernel does not report per-triangle progress).
fn intersections_section(
    asset: &ModelAsset,
    options: Option<&IntersectionOptions>,
    triangles: u64,
    aggregate: &CheckLimits,
    budget: &mut Budget,
    refused: Option<&str>,
) -> ModelResult<CheckSection> {
    let mut section = Section::new(
        CheckName::Intersections,
        "face_pairs",
        "triangles",
        triangles,
        aggregate.max_examples,
    );
    let skip = |mut section: Section, why: &str| {
        section.note(why);
        let mut out = section.finish(None);
        out.status = CheckStatus::Unchecked;
        Ok(out)
    };
    let child = match options {
        None => return skip(section, "not requested"),
        Some(_) if triangles == 0 => return skip(section, "no instanced triangles to check"),
        Some(child) => child,
    };
    if let Some(refused) = refused {
        return skip(section, &format!("skipped: {refused}"));
    }
    if child
        .limits
        .cancellation
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Relaxed))
    {
        return skip(section, "skipped: intersection cancellation already set");
    }
    let remaining = budget.remaining_ms();
    if remaining == 0 {
        return skip(
            section,
            "skipped: aggregate max_elapsed_ms exhausted before intersections",
        );
    }
    let mut options = clamp_intersection_options(child, aggregate, remaining);
    // Building the index visits nodes but performs no pair candidate tests. Its
    // observed count is returned even when the build is stopped midway.
    let build_node_cap = options.limits.max_node_visits;
    if budget.max_work_steps.is_some() {
        options.limits.max_node_visits = build_node_cap.min(budget.remaining_steps());
        options.limits.max_candidate_tests = 0;
    }
    section.note(format!(
        "effective intersection limits: max_triangles {}, max_bytes {}, max_elapsed_ms {}",
        options.limits.max_triangles, options.limits.max_bytes, options.limits.max_elapsed_ms
    ));
    // A malformed request is the caller's error; any other kernel stop is unchecked.
    let kernel_stop = |mut section: Section, error: ModelError| {
        if error.code == "spatial_invalid_input" {
            return Err(error);
        }
        section.note(format!("{}: {}", error.code, error.message));
        Ok(section.finish(None))
    };
    let build_clock = Instant::now();
    let (built, build_work) = SpatialIndex::build_observed(asset, &options.limits);
    budget
        .charge(WorkKind::IndexNodes, build_work.node_visits)
        .map_err(|stop| ModelError::new("check_budget_exceeded", stop.0, 1))?;
    budget
        .charge(WorkKind::IndexCandidates, build_work.candidate_tests)
        .map_err(|stop| ModelError::new("check_budget_exceeded", stop.0, 1))?;
    let index = match built {
        Ok(index) => index,
        Err(error) => {
            if error.field.as_deref() == Some("max_node_visits")
                && options.limits.max_node_visits < build_node_cap
            {
                budget.work.aggregate_exhausted = true;
            }
            return kernel_stop(section, error);
        }
    };
    // The kernel starts a fresh clock for pair traversal, so hand it only what remains
    // of both the child deadline (after the build) and the aggregate deadline.
    let build_ms = u64::try_from(build_clock.elapsed().as_millis()).unwrap_or(u64::MAX);
    let traversal_ms = child
        .limits
        .max_elapsed_ms
        .saturating_sub(build_ms)
        .min(budget.remaining_ms());
    if traversal_ms == 0 {
        return skip(
            section,
            "skipped after index build: child or aggregate max_elapsed_ms exhausted before pair traversal",
        );
    }
    options.limits.max_elapsed_ms = traversal_ms;
    options.limits.max_node_visits = child.limits.max_node_visits;
    options.limits.max_candidate_tests = child.limits.max_candidate_tests;
    if budget.max_work_steps.is_some() {
        let remaining = budget.remaining_steps();
        let candidates = options.limits.max_candidate_tests.min(remaining / 2);
        let nodes = options.limits.max_node_visits.min(remaining - candidates);
        options.limits.max_node_visits = nodes;
        options.limits.max_candidate_tests = candidates;
    }
    let traversal_node_cap = options.limits.max_node_visits;
    let traversal_candidate_cap = options.limits.max_candidate_tests;
    section.note(format!("pair traversal max_elapsed_ms {traversal_ms}"));
    let report = match intersection::check_intersections(&index, &options) {
        Ok(report) => report,
        Err(error) => return kernel_stop(section, error),
    };
    budget
        .charge(WorkKind::IntersectionNodes, report.node_visits)
        .map_err(|stop| ModelError::new("check_budget_exceeded", stop.0, 1))?;
    budget
        .charge(WorkKind::IntersectionCandidates, report.candidate_tests)
        .map_err(|stop| ModelError::new("check_budget_exceeded", stop.0, 1))?;
    if report.stop_reason.as_deref().is_some_and(|reason| {
        (reason.contains("max_node_visits") && traversal_node_cap < child.limits.max_node_visits)
            || (reason.contains("max_candidate_tests")
                && traversal_candidate_cap < child.limits.max_candidate_tests)
    }) {
        budget.work.aggregate_exhausted = true;
    }
    section.out.findings = report.intersecting_pairs;
    section.out.inconclusive = report.unresolved_pairs;
    section.out.covered = if report.coverage_complete {
        triangles
    } else {
        0
    };
    section.out.examples_truncated = report.examples_truncated;
    for pair in &report.examples {
        let mut item = finding(
            pair_kind(&pair.kind),
            vec![pair.first, pair.second],
            pair.location_mm,
            pair.reason.clone(),
        );
        item.bbox_mm = pair.bbox_mm;
        match pair.kind {
            PairKind::ProperCrossing | PairKind::CoplanarOverlap => section.out.examples.push(item),
            PairKind::Contact | PairKind::Unresolved => {
                section.out.inconclusive_examples.push(item)
            }
            // Benign kinds carry no finding; their counts stay in the kernel report.
            PairKind::Disjoint | PairKind::SharedBoundary => {}
        }
    }
    section.note(format!(
        "intersection scope {:?}; {} candidate tests; {} node visits; {} shared boundary pairs",
        report.scope, report.candidate_tests, report.node_visits, report.shared_boundary_pairs
    ));
    if let Some(stop) = &report.stop_reason {
        section.note(stop.clone());
    }
    let mut out = section.finish(None);
    // The kernel's own verdict can only make this section stricter.
    if matches!(report.status, IntersectionStatus::Failed) {
        out.status = CheckStatus::Failed;
    } else if matches!(report.status, IntersectionStatus::Unchecked)
        && out.status == CheckStatus::Completed
    {
        out.status = CheckStatus::Unchecked;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelObject};

    type P = [f64; 3];

    fn mesh(id: &str, positions: Vec<P>, triangles: Vec<[u32; 3]>) -> Mesh {
        let faces = triangles.len();
        Mesh {
            id: id.into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; faces],
        }
    }

    fn asset(meshes: Vec<Mesh>, objects: Vec<(usize, Matrix4)>) -> ModelAsset {
        ModelAsset {
            objects: objects
                .into_iter()
                .enumerate()
                .map(|(i, (mesh, transform))| ModelObject {
                    id: format!("o{i}"),
                    name: format!("o{i}"),
                    mesh,
                    transform,
                })
                .collect(),
            meshes,
            materials: Vec::new(),
            textures: Vec::new(),
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: Vec::new(),
        }
    }

    /// Axis-aligned box: vertex i has x from bit 0, y from bit 1, z from bit 2.
    /// Outward winding is verified independently in `authored_box_winding_is_outward`.
    const BOX_TRIANGLES: [[u32; 3]; 12] = [
        [0, 2, 3],
        [0, 3, 1], // -Z
        [4, 5, 7],
        [4, 7, 6], // +Z
        [0, 1, 5],
        [0, 5, 4], // -Y
        [2, 6, 7],
        [2, 7, 3], // +Y
        [0, 4, 6],
        [0, 6, 2], // -X
        [1, 3, 7],
        [1, 7, 5], // +X
    ];

    fn box_parts(lo: P, hi: P, outward: bool, base: u32) -> (Vec<P>, Vec<[u32; 3]>) {
        let positions = (0..8)
            .map(|i| {
                [
                    if i & 1 == 0 { lo[0] } else { hi[0] },
                    if i & 2 == 0 { lo[1] } else { hi[1] },
                    if i & 4 == 0 { lo[2] } else { hi[2] },
                ]
            })
            .collect();
        let triangles = BOX_TRIANGLES
            .iter()
            .map(|&[a, b, c]| {
                if outward {
                    [a + base, b + base, c + base]
                } else {
                    [a + base, c + base, b + base]
                }
            })
            .collect();
        (positions, triangles)
    }

    /// Several boxes in one mesh: (lo, hi, outward).
    fn boxes(parts: &[(P, P, bool)]) -> Mesh {
        let (mut positions, mut triangles) = (Vec::new(), Vec::new());
        for &(lo, hi, outward) in parts {
            let (p, t) = box_parts(lo, hi, outward, positions.len() as u32);
            positions.extend(p);
            triangles.extend(t);
        }
        mesh("boxes", positions, triangles)
    }

    /// Independent corners per triangle, as an STL soup stores them.
    fn soup(indexed: &Mesh) -> Mesh {
        let positions: Vec<P> = indexed
            .triangles
            .iter()
            .flat_map(|t| t.map(|v| indexed.positions[v as usize]))
            .collect();
        let triangles = (0..indexed.triangles.len() as u32)
            .map(|f| [3 * f, 3 * f + 1, 3 * f + 2])
            .collect();
        mesh("soup", positions, triangles)
    }

    fn topology_only() -> CheckOptions {
        CheckOptions {
            intersections: None,
            ..CheckOptions::default()
        }
    }

    fn run(asset: &ModelAsset) -> CheckReport {
        check_asset(asset, &topology_only()).unwrap()
    }

    fn status(report: &CheckReport, check: CheckName) -> CheckStatus {
        report.section(check).unwrap().status
    }

    #[test]
    fn observed_check_preserves_the_ordinary_box_report() {
        let model = asset(
            vec![boxes(&[([0.0; 3], [2.0; 3], true)])],
            vec![(0, IDENTITY)],
        );
        let options = topology_only();
        let ordinary = check_asset(&model, &options).unwrap();
        let (observed, work) = check_asset_observed(&model, &options, 1_000_000);
        let observed = observed.unwrap();
        assert_eq!(ordinary.verdict, Verdict::Incomplete);
        assert_eq!(
            ordinary.section(CheckName::Intersections).unwrap().status,
            CheckStatus::Unchecked
        );
        for check in [
            CheckName::DegenerateFaces,
            CheckName::DuplicateFaces,
            CheckName::BoundaryEdges,
            CheckName::NonmanifoldEdges,
            CheckName::NonmanifoldVertices,
            CheckName::WindingCoherence,
            CheckName::ShellOrientation,
        ] {
            assert_eq!(
                ordinary.section(check).unwrap().status,
                CheckStatus::Completed
            );
        }
        assert_eq!(
            serde_json::to_value(&ordinary).unwrap(),
            serde_json::to_value(&observed).unwrap()
        );
        assert!(!work.aggregate_exhausted);
        assert!(work.validation_steps > 0);
        assert!(work.topology_steps > 0);
        assert!(work.shell_steps > 0);
        assert!(work.total_steps() <= 1_000_000);

        let (with_intersections, native_work) =
            check_asset_observed(&model, &CheckOptions::default(), 1_000_000);
        assert!(with_intersections.unwrap().all_clear);
        assert!(native_work.index_node_visits > 0);
        assert!(native_work.intersection_node_visits > 0);
        assert!(!native_work.aggregate_exhausted);
    }

    #[test]
    fn zero_and_exact_validation_allowances_cannot_clear_geometry() {
        let model = asset(
            vec![mesh(
                "one",
                vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![[0, 1, 2]],
            )],
            vec![(0, IDENTITY)],
        );
        let options = topology_only();
        // One mesh, two object loop admissions, three stored positions, one
        // triangle, one face material and three expanded world positions.
        assert_eq!(validation_scan_steps(&model), Some(11));
        let (zero, zero_work) = check_asset_observed(&model, &options, 0);
        let zero = zero.unwrap();
        assert_eq!(zero.verdict, Verdict::Incomplete);
        assert!(!zero.all_clear);
        assert_eq!(zero_work.total_steps(), 0);
        assert!(zero_work.aggregate_exhausted);

        let (bounded, work) = check_asset_observed(&model, &options, 11);
        let bounded = bounded.unwrap();
        assert_eq!(bounded.verdict, Verdict::Incomplete);
        assert!(!bounded.all_clear);
        assert_eq!(work.validation_steps, 11);
        assert_eq!(work.topology_steps, 0);
        assert_eq!(work.total_steps(), 11);
        assert!(work.aggregate_exhausted);

        let (one_step, work) = check_asset_observed(&model, &options, 12);
        assert_eq!(one_step.unwrap().verdict, Verdict::Incomplete);
        assert_eq!(work.validation_steps, 11);
        assert_eq!(work.topology_steps, 1);
        assert_eq!(work.total_steps(), 12);
        assert!(work.aggregate_exhausted);
    }

    #[test]
    fn stopped_index_build_reports_spent_native_work_without_clearance() {
        let model = asset(
            vec![boxes(&[([0.0; 3], [2.0; 3], true)])],
            vec![(0, IDENTITY)],
        );
        let validation = validation_scan_steps(&model).unwrap();
        let (result, work) = check_asset_observed(&model, &CheckOptions::default(), validation + 1);
        let report = result.unwrap();
        assert_eq!(report.verdict, Verdict::Incomplete);
        assert!(!report.all_clear);
        assert_eq!(
            status(&report, CheckName::Intersections),
            CheckStatus::Unchecked
        );
        assert_eq!(work.validation_steps, validation);
        assert_eq!(work.index_node_visits, 1);
        assert_eq!(work.index_candidate_tests, 0);
        assert_eq!(work.topology_steps, 0);
        assert_eq!(work.total_steps(), validation + 1);
        assert!(work.aggregate_exhausted);
    }

    #[test]
    fn cancelled_observed_check_is_never_clear() {
        let model = asset(
            vec![boxes(&[([0.0; 3], [2.0; 3], true)])],
            vec![(0, IDENTITY)],
        );
        let cancel = Arc::new(AtomicBool::new(true));
        let mut options = CheckOptions::default();
        options.limits.cancellation = Some(cancel);
        let (result, work) = check_asset_observed(&model, &options, 1_000_000);
        let report = result.unwrap();
        assert_eq!(report.verdict, Verdict::Incomplete);
        assert!(!report.all_clear);
        assert_eq!(work.validation_steps, 0);
        assert_eq!(work.index_node_visits, 0);
    }

    fn findings(report: &CheckReport, check: CheckName) -> u64 {
        report.section(check).unwrap().findings
    }

    const TOPOLOGY: [CheckName; 6] = [
        CheckName::DegenerateFaces,
        CheckName::DuplicateFaces,
        CheckName::BoundaryEdges,
        CheckName::NonmanifoldEdges,
        CheckName::NonmanifoldVertices,
        CheckName::WindingCoherence,
    ];

    fn sub(a: P, b: P) -> P {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }
    fn cross(a: P, b: P) -> P {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }

    #[test]
    fn authored_box_winding_is_outward() {
        let (positions, triangles) = box_parts([0.0; 3], [1.0; 3], true, 0);
        for t in triangles {
            let [a, b, c] = t.map(|v| positions[v as usize]);
            let n = cross(sub(b, a), sub(c, a));
            let centroid: P = std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0);
            let outward = sub(centroid, [0.5; 3]);
            assert!(
                n.iter().zip(outward).map(|(x, y)| x * y).sum::<f64>() > 0.0,
                "{t:?}"
            );
        }
    }

    #[test]
    fn outward_box_passes_every_topology_and_shell_check() {
        let report = run(&asset(
            vec![boxes(&[([0.0; 3], [2.0; 3], true)])],
            vec![(0, IDENTITY)],
        ));
        for check in TOPOLOGY {
            assert_eq!(
                status(&report, check),
                CheckStatus::Completed,
                "{check:?}: {:?}",
                report.section(check)
            );
        }
        assert_eq!(
            status(&report, CheckName::ShellOrientation),
            CheckStatus::Completed
        );
        assert_eq!(
            (
                report.inventory.vertices,
                report.inventory.edges,
                report.inventory.components
            ),
            (8, 18, 1)
        );
        let shell = &report.shells[0];
        assert_eq!(
            (shell.orientation, shell.nesting_depth, shell.closed),
            (ShellOrientation::Outward, Some(0), true)
        );
        assert!((shell.signed_volume_mm3.unwrap() - 8.0).abs() < 1e-12);
        // Intersections were not requested, so the aggregate cannot be all-clear.
        assert_eq!(
            status(&report, CheckName::Intersections),
            CheckStatus::Unchecked
        );
        assert_eq!(report.verdict, Verdict::Incomplete);
        assert!(!report.all_clear);
    }

    #[test]
    fn inward_cavity_inside_outward_shell_is_valid_and_nested() {
        let mesh = boxes(&[([0.0; 3], [4.0; 3], true), ([1.0; 3], [3.0; 3], false)]);
        let report = run(&asset(vec![mesh], vec![(0, IDENTITY)]));
        for check in TOPOLOGY {
            assert_eq!(status(&report, check), CheckStatus::Completed, "{check:?}");
        }
        assert_eq!(
            status(&report, CheckName::ShellOrientation),
            CheckStatus::Completed,
            "{:?}",
            report.section(CheckName::ShellOrientation)
        );
        let mut shells: Vec<_> = report
            .shells
            .iter()
            .map(|s| (s.nesting_depth, s.orientation, s.signed_volume_mm3.unwrap()))
            .collect();
        shells.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            (shells[0].0, shells[0].1),
            (Some(0), ShellOrientation::Outward)
        );
        assert_eq!(
            (shells[1].0, shells[1].1),
            (Some(1), ShellOrientation::Inward)
        );
        assert!((shells[0].2 - 64.0).abs() < 1e-12 && (shells[1].2 + 8.0).abs() < 1e-12);
    }

    #[test]
    fn full_aggregate_with_intersections_clears_a_valid_hollow_box() {
        let mesh = boxes(&[([0.0; 3], [4.0; 3], true), ([1.0; 3], [3.0; 3], false)]);
        let report = check_asset(
            &asset(vec![mesh], vec![(0, IDENTITY)]),
            &CheckOptions::default(),
        )
        .unwrap();
        assert_eq!(
            status(&report, CheckName::Intersections),
            CheckStatus::Completed,
            "{:?}",
            report.section(CheckName::Intersections)
        );
        assert_eq!(report.verdict, Verdict::Clear);
        assert!(report.all_clear);
    }

    #[test]
    fn crossing_shells_and_coplanar_overlap_cannot_be_cleared() {
        // Two closed outward boxes that interpenetrate: topology is valid per face set.
        let crossing = boxes(&[([0.0; 3], [2.0; 3], true), ([1.0; 3], [3.0; 3], true)]);
        let report = check_asset(
            &asset(vec![crossing], vec![(0, IDENTITY)]),
            &CheckOptions::default(),
        )
        .unwrap();
        for check in TOPOLOGY {
            assert_eq!(status(&report, check), CheckStatus::Completed, "{check:?}");
        }
        let section = report.section(CheckName::Intersections).unwrap();
        assert_eq!(section.status, CheckStatus::Failed, "{section:?}");
        assert!(
            section.examples.iter().any(|f| f.kind == "proper_crossing"),
            "{section:?}"
        );
        // Neither box's bounds enclose the other, so both are depth-0 outward shells:
        // the crossing is established by the intersection section, not by nesting.
        assert!(
            report
                .shells
                .iter()
                .all(|s| s.orientation == ShellOrientation::Outward)
        );
        assert_eq!(report.verdict, Verdict::DefectsFound);

        // A separate triangle lying in the box's top face plane and overlapping it.
        let mut overlapped = boxes(&[([0.0; 3], [2.0; 3], true)]);
        overlapped
            .positions
            .extend([[0.5, 0.5, 2.0], [3.0, 0.5, 2.0], [0.5, 3.0, 2.0]]);
        overlapped.triangles.push([8, 9, 10]);
        overlapped.face_materials.push(None);
        let report = check_asset(
            &asset(vec![overlapped], vec![(0, IDENTITY)]),
            &CheckOptions::default(),
        )
        .unwrap();
        let section = report.section(CheckName::Intersections).unwrap();
        assert_eq!(section.status, CheckStatus::Failed, "{section:?}");
        assert!(
            section
                .examples
                .iter()
                .any(|f| f.kind == "coplanar_overlap"),
            "{section:?}"
        );
        assert!(!report.all_clear);
    }

    #[test]
    fn island_inside_a_cavity_must_face_outward_again() {
        let mesh = boxes(&[
            ([0.0; 3], [6.0; 3], true),
            ([1.0; 3], [5.0; 3], false),
            ([2.0; 3], [4.0; 3], true),
        ]);
        let report = run(&asset(vec![mesh], vec![(0, IDENTITY)]));
        assert_eq!(
            status(&report, CheckName::ShellOrientation),
            CheckStatus::Completed
        );
        let mut depths: Vec<_> = report
            .shells
            .iter()
            .map(|s| (s.nesting_depth.unwrap(), s.orientation))
            .collect();
        depths.sort_by_key(|d| d.0);
        assert_eq!(
            depths,
            [
                (0, ShellOrientation::Outward),
                (1, ShellOrientation::Inward),
                (2, ShellOrientation::Outward)
            ]
        );
    }

    #[test]
    fn outward_facing_cavity_is_a_located_failure() {
        let mesh = boxes(&[([0.0; 3], [4.0; 3], true), ([1.0; 3], [3.0; 3], true)]);
        let report = run(&asset(vec![mesh], vec![(0, IDENTITY)]));
        let section = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!((section.status, section.findings), (CheckStatus::Failed, 1));
        let finding = &section.examples[0];
        assert_eq!(finding.kind, "cavity_outward");
        assert!(
            finding.faces[0].face >= 12,
            "the located face belongs to the inner box: {finding:?}"
        );
        let location = finding.location_mm.unwrap();
        assert!(
            location.iter().all(|&v| (1.0..=3.0).contains(&v)),
            "{location:?}"
        );
        assert_eq!(report.verdict, Verdict::DefectsFound);
    }

    #[test]
    fn inverted_outer_shell_is_a_failure() {
        let report = run(&asset(
            vec![boxes(&[([0.0; 3], [1.0; 3], false)])],
            vec![(0, IDENTITY)],
        ));
        let section = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (section.status, section.examples[0].kind.as_str()),
            (CheckStatus::Failed, "inverted_shell")
        );
        assert!((report.shells[0].signed_volume_mm3.unwrap() + 1.0).abs() < 1e-12);
    }

    #[test]
    fn mirrored_transform_flips_world_orientation_and_singular_is_unresolved() {
        let mirror = [
            [-2.0, 0.0, 0.0, 0.0],
            [0.0, 2.0, 0.0, 0.0],
            [0.0, 0.0, 2.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let outward = boxes(&[([0.0; 3], [1.0; 3], true)]);
        let inward = boxes(&[([0.0; 3], [1.0; 3], false)]);
        let report = run(&asset(vec![outward.clone()], vec![(0, mirror)]));
        assert_eq!(
            report
                .section(CheckName::ShellOrientation)
                .unwrap()
                .examples[0]
                .kind,
            "inverted_shell"
        );
        assert!(
            (report.shells[0].signed_volume_mm3.unwrap() + 8.0).abs() < 1e-12,
            "world volume includes the transform"
        );
        let report = run(&asset(vec![inward], vec![(0, mirror)]));
        assert_eq!(
            status(&report, CheckName::ShellOrientation),
            CheckStatus::Completed
        );
        let mut flat = IDENTITY;
        flat[2][2] = 0.0;
        let report = run(&asset(vec![outward], vec![(0, flat)]));
        let section = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (section.status, section.inconclusive),
            (CheckStatus::Unchecked, 1)
        );
        assert_eq!(
            section.inconclusive_examples[0].kind,
            "unresolved_shell_orientation"
        );
    }

    #[test]
    fn soup_and_indexed_storage_give_the_same_query_topology_without_welding() {
        let indexed = boxes(&[([0.0; 3], [4.0; 3], true), ([1.0; 3], [3.0; 3], false)]);
        let stored = soup(&indexed);
        let soup_asset = asset(vec![stored.clone()], vec![(0, IDENTITY)]);
        let a = run(&asset(vec![indexed], vec![(0, IDENTITY)]));
        let b = run(&soup_asset);
        for check in TOPOLOGY.into_iter().chain([CheckName::ShellOrientation]) {
            assert_eq!(
                (status(&a, check), findings(&a, check)),
                (status(&b, check), findings(&b, check)),
                "{check:?}"
            );
        }
        assert_eq!(
            b.inventory.vertices, 16,
            "exact coincident corners share query identities"
        );
        assert_eq!(soup_asset.meshes[0], stored, "stored soup is untouched");
        assert_eq!(soup_asset.meshes[0].positions.len(), 72);
    }

    #[test]
    fn signed_zero_does_not_invent_cracks_but_tiny_offsets_are_not_welded() {
        let mut stored = soup(&boxes(&[([0.0; 3], [1.0; 3], true)]));
        for (i, p) in stored.positions.iter_mut().enumerate() {
            if i % 2 == 0 {
                for v in p.iter_mut() {
                    if *v == 0.0 {
                        *v = -0.0;
                    }
                }
            }
        }
        let report = run(&asset(vec![stored.clone()], vec![(0, IDENTITY)]));
        assert_eq!(
            status(&report, CheckName::BoundaryEdges),
            CheckStatus::Completed
        );
        assert_eq!(report.inventory.vertices, 8);

        let mut cracked = stored;
        cracked.positions[0][0] = 1e-12; // one corner of face 0, previously the origin
        let report = run(&asset(vec![cracked], vec![(0, IDENTITY)]));
        let boundary = report.section(CheckName::BoundaryEdges).unwrap();
        assert_eq!(
            (boundary.status, boundary.findings),
            (CheckStatus::Failed, 4)
        );
        assert_eq!(report.inventory.vertices, 9);
    }

    #[test]
    fn open_box_reports_each_rim_edge_and_leaves_orientation_unchecked() {
        let mut open = boxes(&[([0.0; 3], [1.0; 3], true)]);
        open.triangles.drain(2..4); // remove the +Z face
        open.face_materials.truncate(10);
        let report = run(&asset(vec![open], vec![(0, IDENTITY)]));
        let boundary = report.section(CheckName::BoundaryEdges).unwrap();
        assert_eq!(
            (boundary.status, boundary.findings),
            (CheckStatus::Failed, 4)
        );
        assert!(
            boundary
                .examples
                .iter()
                .all(|f| f.location_mm.unwrap()[2] == 1.0),
            "rim midpoints lie at z=1"
        );
        assert_eq!(
            status(&report, CheckName::NonmanifoldEdges),
            CheckStatus::Completed
        );
        let shell = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (
                shell.status,
                shell.covered,
                shell.total,
                shell.unit,
                shell.coverage_unit
            ),
            (CheckStatus::Unchecked, 0, 10, "shells", "faces")
        );
        let boundary = report.section(CheckName::BoundaryEdges).unwrap();
        assert_eq!(
            (
                boundary.unit,
                boundary.coverage_unit,
                boundary.covered,
                boundary.total
            ),
            ("edges", "faces", 10, 10)
        );
        assert_eq!(
            report.shells[0].orientation,
            ShellOrientation::NotClosedManifold
        );
    }

    #[test]
    fn closed_bowtie_vertex_fails_although_every_edge_is_manifold() {
        // Two closed tetrahedra sharing only the apex (0,0,0).
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
            [0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 0.0, -1.0],
            [0.0, -1.0, -1.0],
            [-1.0, -1.0, -1.0],
        ];
        let tetra = |a: u32, b: u32, c: u32| vec![[0, a, b], [0, b, c], [0, c, a], [a, c, b]];
        let mut triangles = tetra(1, 2, 3);
        triangles.extend(tetra(4, 5, 6));
        let report = run(&asset(
            vec![mesh("bowtie", positions, triangles)],
            vec![(0, IDENTITY)],
        ));
        for check in [
            CheckName::BoundaryEdges,
            CheckName::NonmanifoldEdges,
            CheckName::WindingCoherence,
        ] {
            assert_eq!(status(&report, check), CheckStatus::Completed, "{check:?}");
        }
        let vertices = report.section(CheckName::NonmanifoldVertices).unwrap();
        assert_eq!(
            (vertices.status, vertices.findings),
            (CheckStatus::Failed, 1)
        );
        assert_eq!(vertices.examples[0].location_mm, Some([0.0, 0.0, 0.0]));
        assert!(
            report
                .shells
                .iter()
                .all(|s| s.orientation == ShellOrientation::NotClosedManifold)
        );
        assert_eq!(
            status(&report, CheckName::ShellOrientation),
            CheckStatus::Unchecked
        );
        assert!(!report.all_clear);
    }

    #[test]
    fn open_bowtie_of_two_triangles_fails_vertex_and_boundary_checks() {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
        ];
        let report = run(&asset(
            vec![mesh("fan", positions, vec![[0, 1, 2], [0, 3, 4]])],
            vec![(0, IDENTITY)],
        ));
        assert_eq!(findings(&report, CheckName::NonmanifoldVertices), 1);
        assert_eq!(findings(&report, CheckName::BoundaryEdges), 6);
        assert_eq!(report.inventory.components, 2);
    }

    #[test]
    fn duplicate_and_opposed_duplicate_faces_are_located() {
        let mut solid = boxes(&[([0.0; 3], [1.0; 3], true)]);
        solid.triangles.push(solid.triangles[0]);
        let [a, b, c] = solid.triangles[5];
        solid.triangles.push([a, c, b]);
        solid.face_materials.extend([None, None]);
        let report = run(&asset(vec![solid], vec![(0, IDENTITY)]));
        let duplicates = report.section(CheckName::DuplicateFaces).unwrap();
        assert_eq!(
            (duplicates.status, duplicates.findings),
            (CheckStatus::Failed, 2)
        );
        let mut kinds: Vec<_> = duplicates
            .examples
            .iter()
            .map(|f| (f.kind.as_str(), f.faces[0].face, f.faces[1].face))
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            [("duplicate_face", 0, 12), ("opposed_duplicate_face", 5, 13)]
        );
        // Six edges now carry three face uses each.
        assert_eq!(findings(&report, CheckName::NonmanifoldEdges), 6);
        assert!(!report.all_clear);
    }

    #[test]
    fn flat_closed_pair_has_no_resolvable_orientation() {
        let positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let report = run(&asset(
            vec![mesh("flat", positions, vec![[0, 1, 2], [0, 2, 1]])],
            vec![(0, IDENTITY)],
        ));
        assert_eq!(findings(&report, CheckName::DuplicateFaces), 1);
        assert_eq!(
            status(&report, CheckName::BoundaryEdges),
            CheckStatus::Completed
        );
        let shell = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (shell.status, shell.inconclusive),
            (CheckStatus::Unchecked, 1)
        );
        assert_eq!(report.shells[0].orientation, ShellOrientation::Unresolved);
    }

    #[test]
    fn nonmanifold_fin_edge_is_counted_once_with_its_faces() {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let report = run(&asset(
            vec![mesh(
                "fin",
                positions,
                vec![[0, 1, 2], [1, 0, 3], [0, 1, 4]],
            )],
            vec![(0, IDENTITY)],
        ));
        let edges = report.section(CheckName::NonmanifoldEdges).unwrap();
        assert_eq!((edges.status, edges.findings), (CheckStatus::Failed, 1));
        assert_eq!(edges.examples[0].faces.len(), 3);
        assert_eq!(edges.examples[0].location_mm, Some([0.5, 0.0, 0.0]));
    }

    #[test]
    fn one_flipped_face_breaks_winding_on_its_three_edges() {
        let mut solid = boxes(&[([0.0; 3], [1.0; 3], true)]);
        let [a, b, c] = solid.triangles[7];
        solid.triangles[7] = [a, c, b];
        let report = run(&asset(vec![solid], vec![(0, IDENTITY)]));
        let winding = report.section(CheckName::WindingCoherence).unwrap();
        assert_eq!((winding.status, winding.findings), (CheckStatus::Failed, 3));
        assert!(
            winding
                .examples
                .iter()
                .all(|f| f.faces.iter().any(|r| r.face == 7))
        );
        assert_eq!(
            status(&report, CheckName::ShellOrientation),
            CheckStatus::Unchecked
        );
    }

    #[test]
    fn degenerate_faces_are_reported_and_repeated_corners_excluded() {
        let mut solid = boxes(&[([0.0; 3], [1.0; 3], true)]);
        solid.positions.push([0.5, 0.0, 0.0]); // exactly on the edge from vertex 0 to 1
        solid.triangles.push([0, 0, 1]);
        solid.triangles.push([0, 8, 1]);
        solid.face_materials.extend([None, None]);
        let report = run(&asset(vec![solid], vec![(0, IDENTITY)]));
        let degenerate = report.section(CheckName::DegenerateFaces).unwrap();
        assert_eq!(
            (degenerate.status, degenerate.findings),
            (CheckStatus::Failed, 2)
        );
        let mut kinds: Vec<_> = degenerate
            .examples
            .iter()
            .map(|f| f.kind.as_str())
            .collect();
        kinds.sort_unstable();
        assert_eq!(kinds, ["repeated_vertex_face", "zero_area_face"]);
        assert_eq!(report.inventory.excluded_degenerate_faces, 1);
    }

    #[test]
    fn tangent_cavity_is_ambiguous_not_clear() {
        // The cavity's -X face lies inside the outer -X face; no vertex is shared.
        let mesh = boxes(&[
            ([0.0; 3], [4.0; 3], true),
            ([0.0, 1.0, 1.0], [2.0, 3.0, 3.0], false),
        ]);
        let report = run(&asset(vec![mesh], vec![(0, IDENTITY)]));
        assert_eq!(
            status(&report, CheckName::NonmanifoldVertices),
            CheckStatus::Completed
        );
        let shell = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(shell.status, CheckStatus::Unchecked, "{shell:?}");
        assert!(
            shell
                .inconclusive_examples
                .iter()
                .any(|f| f.kind == "ambiguous_nesting")
        );
        assert!(!report.all_clear);
    }

    #[test]
    fn per_object_scope_declares_what_world_scope_resolves() {
        let outer = boxes(&[([0.0; 3], [4.0; 3], true)]);
        let cavity = boxes(&[([1.0; 3], [3.0; 3], false)]);
        let assembly = asset(vec![outer, cavity], vec![(0, IDENTITY), (1, IDENTITY)]);
        // Per object, the separate cavity cannot be judged: it lies within the outer
        // object's bounds, so it is inconclusive rather than a confident inverted shell.
        let per_object = run(&assembly);
        let shell = per_object.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (shell.status, shell.findings, shell.inconclusive),
            (CheckStatus::Unchecked, 0, 1),
            "{shell:?}"
        );
        let why = shell.inconclusive_examples[0].detail.as_deref().unwrap();
        assert!(
            why.contains("per_object scope") && why.contains("object 0"),
            "{why}"
        );
        assert_eq!(shell.inconclusive_examples[0].faces[0].object, 1);
        assert!(
            per_object
                .scope_notes
                .iter()
                .any(|n| n.contains("not evaluated"))
        );
        assert_eq!(per_object.verdict, Verdict::Incomplete);
        let world = check_asset(
            &assembly,
            &CheckOptions {
                scope: ShellScope::World,
                ..topology_only()
            },
        )
        .unwrap();
        assert_eq!(
            status(&world, CheckName::ShellOrientation),
            CheckStatus::Completed
        );
        assert!(
            world
                .shells
                .iter()
                .any(|s| s.object.is_none() && s.nesting_depth == Some(1))
        );
    }

    #[test]
    fn exhausted_or_cancelled_budgets_are_never_clear() {
        let hollow = asset(
            vec![boxes(&[
                ([0.0; 3], [4.0; 3], true),
                ([1.0; 3], [3.0; 3], false),
            ])],
            vec![(0, IDENTITY)],
        );
        let mut cases = Vec::new();
        let mut limits = CheckLimits {
            max_triangles: 23,
            ..CheckLimits::default()
        };
        cases.push(("max_triangles", limits.clone()));
        limits = CheckLimits {
            max_bytes: 24 * BYTES_PER_FACE - 1,
            ..CheckLimits::default()
        };
        cases.push(("max_bytes", limits.clone()));
        limits = CheckLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..CheckLimits::default()
        };
        cases.push(("cancellation", limits.clone()));
        for (name, limits) in cases {
            let report = check_asset(
                &hollow,
                &CheckOptions {
                    limits,
                    ..topology_only()
                },
            )
            .unwrap();
            assert_eq!(report.verdict, Verdict::Incomplete, "{name}");
            for check in TOPOLOGY.into_iter().chain([CheckName::ShellOrientation]) {
                let section = report.section(check).unwrap();
                assert_eq!(section.status, CheckStatus::Unchecked, "{name} {check:?}");
                assert!(section.reason.is_some(), "{name} {check:?}");
            }
        }
        let limits = CheckLimits {
            max_containment_visits: 0,
            ..CheckLimits::default()
        };
        let report = check_asset(
            &hollow,
            &CheckOptions {
                limits,
                ..topology_only()
            },
        )
        .unwrap();
        for check in TOPOLOGY {
            assert_eq!(status(&report, check), CheckStatus::Completed, "{check:?}");
        }
        let shell = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!((shell.status, shell.findings), (CheckStatus::Unchecked, 0));
        assert!(shell.covered < shell.total);
        assert!(shell.inconclusive_examples.iter().any(|f| {
            f.detail
                .as_deref()
                .is_some_and(|d| d.contains("max_containment_visits"))
        }));
        assert!(
            shell
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("max_containment_visits 0 exhausted")),
            "the section itself must name the exhausted budget: {shell:?}"
        );
    }

    #[test]
    fn examples_are_bounded_but_counts_are_complete() {
        // Corner y = 0, 1, 4 keeps each separate triangle non-collinear.
        let positions: Vec<P> = (0..60)
            .map(|i| [i as f64, ((i % 3) * (i % 3)) as f64, 0.0])
            .collect();
        let triangles: Vec<[u32; 3]> = (0..20).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]).collect();
        let options = CheckOptions {
            limits: CheckLimits {
                max_examples: 2,
                ..CheckLimits::default()
            },
            ..topology_only()
        };
        let report = check_asset(
            &asset(
                vec![mesh("tris", positions, triangles)],
                vec![(0, IDENTITY)],
            ),
            &options,
        )
        .unwrap();
        let boundary = report.section(CheckName::BoundaryEdges).unwrap();
        assert_eq!(
            (
                boundary.findings,
                boundary.examples.len(),
                boundary.examples_truncated
            ),
            (60, 2, true)
        );
    }

    /// Outward tetrahedron with its right angle at `origin` (Sol2 review geometry).
    fn tetrahedron(s: f64, origin: P) -> (Vec<P>, Vec<[u32; 3]>) {
        let positions = vec![
            origin,
            [origin[0] + s, origin[1], origin[2]],
            [origin[0], origin[1] + s, origin[2]],
            [origin[0], origin[1], origin[2] + s],
        ];
        (positions, vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]])
    }

    #[test]
    fn disjoint_objects_are_clear_in_default_per_object_scope() {
        let (p, t) = tetrahedron(1.0, [0.0; 3]);
        let apart = [
            [1.0, 0.0, 0.0, 10.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let two = asset(vec![mesh("t", p, t)], vec![(0, IDENTITY), (0, apart)]);
        let report = check_asset(&two, &CheckOptions::default()).unwrap();
        assert!(report.all_clear, "{:#?}", report.checks);
        for section in &report.checks {
            assert_eq!(
                (section.status, section.covered, section.total),
                (CheckStatus::Completed, 8, 8),
                "{section:?}"
            );
        }
        assert!(
            report
                .shells
                .iter()
                .all(|s| s.orientation == ShellOrientation::Outward && s.nesting_depth == Some(0))
        );
    }

    #[test]
    fn sol2_underflowing_tiny_triangle_is_not_zero_area() {
        let s = 2.0_f64.powi(-600);
        let report = run(&asset(
            vec![mesh(
                "tiny",
                vec![[0.0; 3], [s, 0.0, 0.0], [0.0, s, 0.0]],
                vec![[0, 1, 2]],
            )],
            vec![(0, IDENTITY)],
        ));
        let degenerate = report.section(CheckName::DegenerateFaces).unwrap();
        assert_eq!(
            (
                degenerate.status,
                degenerate.findings,
                degenerate.inconclusive
            ),
            (CheckStatus::Completed, 0, 0),
            "{degenerate:?}"
        );
    }

    #[test]
    fn sol2_overflowing_collinear_face_is_zero_area() {
        let s = 2.0_f64.powi(600);
        let report = run(&asset(
            vec![mesh(
                "huge",
                vec![[0.0; 3], [s, s, 0.0], [2.0 * s, 2.0 * s, 0.0]],
                vec![[0, 1, 2]],
            )],
            vec![(0, IDENTITY)],
        ));
        let degenerate = report.section(CheckName::DegenerateFaces).unwrap();
        assert_eq!(
            (degenerate.status, degenerate.findings),
            (CheckStatus::Failed, 1),
            "{degenerate:?}"
        );
        assert_eq!(degenerate.examples[0].kind, "zero_area_face");
    }

    #[test]
    fn coordinates_beyond_the_predicate_domain_are_unresolved_not_decided() {
        // One corner 2^-500 below the others' scale: exact rescaling cannot keep it
        // above the orient2d window, so the area is explicitly undecided.
        let tiny = 2.0_f64.powi(-500);
        let report = run(&asset(
            vec![mesh(
                "wide",
                vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [tiny, tiny, 0.0]],
                vec![[0, 1, 2]],
            )],
            vec![(0, IDENTITY)],
        ));
        let degenerate = report.section(CheckName::DegenerateFaces).unwrap();
        assert_eq!(
            (
                degenerate.status,
                degenerate.findings,
                degenerate.inconclusive
            ),
            (CheckStatus::Unchecked, 0, 1),
            "{degenerate:?}"
        );
        assert_eq!(
            degenerate.inconclusive_examples[0].kind,
            "unresolved_face_area"
        );
    }

    #[test]
    fn sol2_world_volume_underflow_cannot_reverse_an_outward_shell() {
        let (p, t) = tetrahedron(2.0_f64.powi(-170), [0.0; 3]);
        let mut tiny = IDENTITY;
        for axis in 0..3 {
            tiny[axis][axis] = 2.0_f64.powi(-190);
        }
        let report = run(&asset(vec![mesh("t", p, t)], vec![(0, tiny)]));
        let shell = report.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (shell.status, shell.findings, shell.inconclusive),
            (CheckStatus::Completed, 0, 0),
            "{shell:?}"
        );
        assert_eq!(report.shells[0].orientation, ShellOrientation::Outward);
        // The world magnitude 2^-1080/6 is not representable, so it is not reported.
        assert_eq!(report.shells[0].signed_volume_mm3, None);
        // The same geometry mirrored by a tiny reflection is inverted, not unresolved.
        tiny[0][0] = -tiny[0][0];
        let (p, t) = tetrahedron(2.0_f64.powi(-170), [0.0; 3]);
        let report = run(&asset(vec![mesh("t", p, t)], vec![(0, tiny)]));
        assert_eq!(
            report
                .section(CheckName::ShellOrientation)
                .unwrap()
                .examples[0]
                .kind,
            "inverted_shell"
        );
    }

    #[test]
    fn sol2_many_disjoint_shells_charge_rejected_candidates() {
        // Twelve disjoint tetrahedra: 12 * 11 = 132 candidate pairs, all rejected by bounds.
        let (mut positions, mut triangles) = (Vec::new(), Vec::new());
        for i in 0..12 {
            let (p, t) = tetrahedron(1.0, [3.0 * i as f64, 0.0, 0.0]);
            let base = positions.len() as u32;
            positions.extend(p);
            triangles.extend(t.into_iter().map(|f| f.map(|v| v + base)));
        }
        let many = asset(
            vec![mesh("many", positions, triangles)],
            vec![(0, IDENTITY)],
        );
        let clear = run(&many);
        assert_eq!(
            status(&clear, CheckName::ShellOrientation),
            CheckStatus::Completed
        );
        let limits = CheckLimits {
            max_containment_visits: 100,
            ..CheckLimits::default()
        };
        let starved = check_asset(
            &many,
            &CheckOptions {
                limits,
                ..topology_only()
            },
        )
        .unwrap();
        let shell = starved.section(CheckName::ShellOrientation).unwrap();
        assert_eq!(
            (shell.status, shell.findings),
            (CheckStatus::Unchecked, 0),
            "{shell:?}"
        );
        assert!(
            shell.inconclusive > 0 && shell.covered < shell.total,
            "{shell:?}"
        );
        assert!(
            shell
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("max_containment_visits 100 exhausted"))
        );
    }

    #[test]
    fn requests_default_missing_fields_and_reject_unknown_ones() {
        let options: CheckOptions = serde_json::from_str(r#"{"scope":"world"}"#).unwrap();
        assert_eq!(options.scope, ShellScope::World);
        assert_eq!(
            options.limits.max_triangles,
            CheckLimits::default().max_triangles
        );
        assert!(
            options.intersections.is_some(),
            "intersections default to requested"
        );
        let options: CheckOptions =
            serde_json::from_str(r#"{"limits":{"max_examples":3}}"#).unwrap();
        assert_eq!(
            (options.scope, options.limits.max_examples),
            (ShellScope::PerObject, 3)
        );
        assert_eq!(
            options.limits.max_containment_visits,
            CheckLimits::default().max_containment_visits
        );
        let options: CheckOptions = serde_json::from_str(r#"{"intersections":null}"#).unwrap();
        assert!(options.intersections.is_none());
        for typo in [
            r#"{"scopee":"world"}"#,
            r#"{"limits":{"max_trianglez":1}}"#,
            r#"{"scope":"everything"}"#,
            r#"{"limits":{"max_triangles":-1}}"#,
        ] {
            assert!(
                serde_json::from_str::<CheckOptions>(typo).is_err(),
                "{typo}"
            );
        }
    }

    #[test]
    fn invalid_numeric_options_are_request_errors() {
        let (p, t) = tetrahedron(1.0, [0.0; 3]);
        let one = asset(vec![mesh("t", p, t)], vec![(0, IDENTITY)]);
        let mut zero_time = topology_only();
        zero_time.limits.max_elapsed_ms = 0;
        let mut huge_examples = topology_only();
        huge_examples.limits.max_examples = 100_001;
        let mut negative = CheckOptions::default();
        negative
            .intersections
            .as_mut()
            .unwrap()
            .contact_tolerance_mm = -1.0;
        let mut nan = CheckOptions::default();
        nan.intersections.as_mut().unwrap().contact_tolerance_mm = f64::NAN;
        for (field, options) in [
            ("limits.max_elapsed_ms", zero_time),
            ("limits.max_examples", huge_examples),
            ("intersections.contact_tolerance_mm", negative),
            ("intersections.contact_tolerance_mm", nan),
        ] {
            let err = check_asset(&one, &options).unwrap_err();
            assert_eq!(
                (err.code.as_str(), err.exit_code, err.field.as_deref()),
                ("check_invalid_options", 2, Some(field))
            );
        }
    }

    #[test]
    fn intersection_coverage_is_counted_in_triangles_or_left_short() {
        let hollow = asset(
            vec![boxes(&[
                ([0.0; 3], [4.0; 3], true),
                ([1.0; 3], [3.0; 3], false),
            ])],
            vec![(0, IDENTITY)],
        );
        let report = check_asset(&hollow, &CheckOptions::default()).unwrap();
        let section = report.section(CheckName::Intersections).unwrap();
        assert_eq!(
            (
                section.unit,
                section.coverage_unit,
                section.covered,
                section.total
            ),
            ("face_pairs", "triangles", 24, 24)
        );
        let skipped = run(&hollow);
        let section = skipped.section(CheckName::Intersections).unwrap();
        assert_eq!(
            (section.status, section.covered, section.total),
            (CheckStatus::Unchecked, 0, 24)
        );
        assert!(
            section
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("not requested"))
        );
    }

    fn hollow_box() -> ModelAsset {
        asset(
            vec![boxes(&[
                ([0.0; 3], [4.0; 3], true),
                ([1.0; 3], [3.0; 3], false),
            ])],
            vec![(0, IDENTITY)],
        )
    }

    #[test]
    fn aggregate_refusal_skips_the_intersection_kernel_with_explicit_coverage() {
        let cases = [
            (
                "max_bytes",
                CheckLimits {
                    max_bytes: 0,
                    ..CheckLimits::default()
                },
            ),
            (
                "max_triangles",
                CheckLimits {
                    max_triangles: 1,
                    ..CheckLimits::default()
                },
            ),
            (
                "cancelled",
                CheckLimits {
                    cancellation: Some(Arc::new(AtomicBool::new(true))),
                    ..CheckLimits::default()
                },
            ),
        ];
        for (word, limits) in cases {
            let report = check_asset(
                &hollow_box(),
                &CheckOptions {
                    limits,
                    ..CheckOptions::default()
                },
            )
            .unwrap();
            let section = report.section(CheckName::Intersections).unwrap();
            assert_eq!(
                (
                    section.status,
                    section.findings,
                    section.covered,
                    section.total
                ),
                (CheckStatus::Unchecked, 0, 0, 24),
                "{word}: {section:?}"
            );
            let reason = section.reason.as_deref().unwrap();
            assert!(
                reason.contains("skipped") && reason.contains(word),
                "{word}: {reason}"
            );
            if word != "cancelled" {
                assert!(reason.contains("aggregate refusal"), "{word}: {reason}");
            }
            // Only a kernel run produces effective limits or candidate-test counts.
            assert!(
                !reason.contains("effective intersection limits")
                    && !reason.contains("candidate tests"),
                "{word}: the intersection kernel ran despite the refusal: {reason}"
            );
            assert_eq!(report.verdict, Verdict::Incomplete, "{word}");
        }
    }

    #[test]
    fn invalid_child_request_is_an_error_even_under_aggregate_refusal() {
        let cases: [(&str, fn(&mut IntersectionOptions)); 2] = [
            ("intersections.limits.leaf_size", |o| o.limits.leaf_size = 0),
            ("intersections.contact_tolerance_mm", |o| {
                o.contact_tolerance_mm = f64::NAN
            }),
        ];
        for (field, edit) in cases {
            let mut options = CheckOptions {
                limits: CheckLimits {
                    max_bytes: 0,
                    ..CheckLimits::default()
                },
                ..CheckOptions::default()
            };
            edit(options.intersections.as_mut().unwrap());
            let err = check_asset(&hollow_box(), &options).unwrap_err();
            assert_eq!(
                (err.code.as_str(), err.exit_code, err.field.as_deref()),
                ("check_invalid_options", 2, Some(field))
            );
        }
    }

    #[test]
    fn intersection_limits_are_clamped_to_the_aggregate_and_keep_tighter_child_limits() {
        use crate::modeller::spatial::SpatialLimits;
        let child = SpatialLimits::default();
        let aggregate = CheckLimits {
            max_triangles: 24,
            max_bytes: 1_000_000,
            max_elapsed_ms: 60_000,
            ..CheckLimits::default()
        };
        let report = check_asset(
            &hollow_box(),
            &CheckOptions {
                limits: aggregate.clone(),
                ..CheckOptions::default()
            },
        )
        .unwrap();
        let reason = report
            .section(CheckName::Intersections)
            .unwrap()
            .reason
            .clone()
            .unwrap();
        let expected = format!(
            "max_triangles {}, max_bytes {}",
            child.max_triangles.min(24),
            child.max_bytes.min(1_000_000)
        );
        assert!(reason.contains(&expected), "{reason}");
        let effective_ms: u64 = reason
            .split("max_elapsed_ms ")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|digits| digits.parse().ok())
            .unwrap_or_else(|| panic!("{reason}"));
        assert!(
            effective_ms <= 60_000 && effective_ms <= child.max_elapsed_ms,
            "{reason}"
        );

        // A tighter child limit stays in force and stops the kernel short of clear.
        let mut options = CheckOptions {
            limits: aggregate,
            ..CheckOptions::default()
        };
        options.intersections.as_mut().unwrap().limits.max_triangles = 5;
        let report = check_asset(&hollow_box(), &options).unwrap();
        let section = report.section(CheckName::Intersections).unwrap();
        assert_eq!(
            (section.status, section.covered),
            (CheckStatus::Unchecked, 0),
            "{section:?}"
        );
        assert!(
            section
                .reason
                .as_deref()
                .unwrap()
                .contains("max_triangles 5,"),
            "{section:?}"
        );
    }

    /// Opt-in differential on retained geometry. Expectations come from the retained
    /// `check-export` reports (trimesh with exact-coordinate indexing, 2026-09-17/20):
    /// a prior tool's record, not an independent oracle, and not intersection evidence.
    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/modeller/check-regression.rs"));

}
