//! FS04 mesh sections: Z parity lattice, bucket sweep, mesh-edge chaining,
//! tolerant contour assembly and deviation-bounded simplification.
//!
//! Provenance (RESEARCH.md §0 format). The Z parity lattice (vertex Z on even,
//! planes on odd multiples of ε) and the bucket-list incremental sweep are
//! invariants re-implemented in original Rust from Minetto et al., CAD 92
//! (2017) §3.1 and Algorithms 1-2. Chaining segments by the mesh edge they
//! cross, exact endpoint chaining with and without reversal, and the 0.3 x
//! polyline-length anti-short-circuit rule for self-closing are invariants
//! re-implemented in original Rust from PrusaSlicer 2.9.6
//! src/libslic3r/TriangleMeshSlicer.cpp (lines 1015-1137, 1155-1298,
//! 1352-1355); the deterministic global best-first gap matcher ordered by
//! squared distance, in-order before reversed, then terminus index, is an
//! invariant re-implemented in original Rust from CuraEngine src/slicer.cpp
//! (lines 113-194, 459-539). The band caps 2e-5 / 0.02 / 1.0 mm are FSlicer
//! bounds (R-sectioning §3.3). No source was copied and no function
//! correspondence is claimed. See
//! research/fslicer/takeover-20260929/RESEARCH.md §1.
use super::mesh::{FeatureReference, NONE};
use super::{
    AccuracyPolicy, Point, PolygonSet, Quantizer, Result, Ring, SurfaceMesh, WorkBudget, error,
    located,
};
use crate::manufacturing::{Feature, FixedSlabs, ManufacturingObject, ResourceBudget};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerSlab {
    pub index: u32,
    pub bottom: i64,
    pub section: i64,
    pub top: i64,
    pub requested_bottom_mm: f64,
    pub requested_top_mm: f64,
    /// Positive remainder of the source extent, retained instead of discarded.
    pub final_sliver: bool,
    /// Set on the final slab: exact input mesh top before Z quantization.
    pub source_top_mm: Option<f64>,
    /// Signed top movement, recorded even for sub-tick binary-STL residue.
    pub top_quantization_delta_mm: f64,
}
#[derive(Debug, Clone, Serialize)]
pub struct AttributedSegment {
    pub start: Point,
    pub end: Point,
    pub face_index: u64,
    pub component_id: u32,
    pub features: Vec<FeatureReference>,
    /// Mesh edge ids (`SurfaceMesh` edge order) crossed at `start` and `end`.
    pub edges: [u32; 2],
}
#[derive(Debug, Clone, Serialize)]
pub struct LayerSection {
    pub implementation: super::ImplementationIdentity,
    pub object: ManufacturingObject,
    pub slab: LayerSlab,
    pub polygons: PolygonSet,
    /// Source-face mapping before exact collinear canonicalization of rings.
    pub segments: Vec<AttributedSegment>,
    pub inherited_features: Vec<Feature>,
    pub numerical_error_bound_mm: f64,
    pub source_tessellation_error_mm: Option<f64>,
    pub half_open_rule: &'static str,
}

impl LayerSection {
    /// Recheck the source-derived planar geometry without admitting generated
    /// contacts through mutable public fields. Full source replay, slab/profile
    /// qualification and attributed-segment checks remain their own gates.
    pub fn validate_source_geometry(
        &self,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<()> {
        self.polygons.validate_source(policy, budget)
    }
}

const HALF_OPEN_RULE: &str = "Z parity lattice: vertex Z on even, section planes on odd multiples of quantum/2; plane = 2*section+1, so a vertex at the section tick lies below and solid immediately above section is sectioned (z_min <= section < z_max); coplanar facets contribute no edge";

/// Donor resolution used as the default simplification deviation (QIDI /
/// Orca emit sections at `resolution = 0.012`; U4 §3 line 228).
pub const DONOR_RESOLUTION_MM: f64 = 0.012;

/// Section assembly options. `SectionOptions::default()` is the tolerant
/// slicing substrate at the donor resolution; `for_policy` / `strict_for`
/// derive the options the policy-driven entry points use.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SectionOptions {
    /// Deviation-bounded simplification of assembled rings in mm; 0 disables.
    /// The measured deviation is folded into `boundary_error_bound_mm`.
    pub simplify_deviation_mm: f64,
    /// Largest gap the Tier 3 matcher may close, mm. Every stitch is reported.
    pub max_stitch_mm: f64,
    /// Repair (Tiers 2-4) and report, or refuse with a located diagnostic.
    pub repair: bool,
    /// Worker threads for the slab-parallel stage; None = the current pool.
    pub threads: Option<usize>,
}
impl Default for SectionOptions {
    fn default() -> Self {
        Self {
            simplify_deviation_mm: DONOR_RESOLUTION_MM,
            max_stitch_mm: 1.0,
            repair: true,
            threads: None,
        }
    }
}
impl SectionOptions {
    /// Tolerant options for a policy: simplify at the donor resolution only
    /// when the policy's boundary ceiling is at least that resolution (then
    /// spending at most the ceiling minus the section's own numerical error);
    /// under a tighter ceiling sections stay exact. Every consumer of one
    /// policy therefore derives identical sections.
    pub fn for_policy(policy: &AccuracyPolicy) -> Self {
        Self {
            simplify_deviation_mm: policy_simplification_mm(policy),
            ..Self::default()
        }
    }
    /// The strict FS04 contract of `section_mesh`: the same simplification
    /// rule, but any Tier 2-4 repair is refused with a located diagnostic.
    pub fn strict_for(policy: &AccuracyPolicy) -> Self {
        Self {
            repair: false,
            ..Self::for_policy(policy)
        }
    }
}

/// Numerical section error excluding simplification: transform
/// construction, XY rounding and the two Z lattice moves (vertex ≤ ε,
/// plane ≤ ε, recorded as a Z displacement).
fn base_section_error(mesh: &SurfaceMesh, q: &Quantizer) -> f64 {
    mesh.construction_error_bound_mm + q.rounding_bound_mm() + 2. * q.z_lattice_epsilon_mm()
}
fn policy_simplification_mm(policy: &AccuracyPolicy) -> f64 {
    if !(policy.max_boundary_error_mm >= DONOR_RESOLUTION_MM) {
        return 0.;
    }
    // Leave the section's own rounding/lattice error (and a small construction
    // allowance) inside the ceiling.
    let reserve = policy.quantum_mm / 2f64.sqrt() + policy.quantum_mm + 1e-6;
    DONOR_RESOLUTION_MM
        .min(policy.max_boundary_error_mm - reserve)
        .max(0.)
}

/// One located repair or tolerance decision made while assembling a layer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SectionRepair {
    pub object_id: String,
    pub slab_index: u32,
    pub section_tick: i64,
    /// exact_endpoint_join | gap_closed | ring_reoriented | degenerate_ring_dropped |
    /// fill_rule_union | simplification_fallback
    pub kind: &'static str,
    /// 0 exact, 1 <= 2 quanta, 2 <= 0.02 mm, 3 <= max_stitch_mm.
    pub band: Option<u8>,
    pub gap_mm: f64,
    pub reversed: bool,
    pub faces: Vec<u64>,
    pub components: Vec<u32>,
    pub points: Vec<Point>,
    pub detail: String,
}

/// Ring continuity between consecutive layers: ring `below` of slab
/// `slab_below` and ring `above` of the next slab lie on one connected piece
/// of the surface band between the two planes (faces joined through edges
/// that meet the open band). Ring ids index `LayerSection::polygons.rings()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RingLink {
    pub slab_below: u32,
    pub below: u32,
    pub above: u32,
}

/// Simplification summary of one sectioned object.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SimplificationSummary {
    pub requested_mm: f64,
    pub max_measured_mm: f64,
    pub points_before: u64,
    pub points_after: u64,
    pub fallback_layers: Vec<u32>,
}

/// Wall-clock and throughput of one sectioning run (never retained in a
/// product: timings are not deterministic).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SectionProfile {
    pub threads: usize,
    pub layers: usize,
    pub segments: u64,
    pub sweep_s: f64,
    pub slabs_s: f64,
    pub continuity_s: f64,
    pub total_s: f64,
    pub layers_per_s: f64,
    pub segments_per_s: f64,
    /// Summed per-slab worker CPU seconds (segment building + assembly +
    /// simplification + validation).
    pub worker_s: f64,
    pub heaviest_slab_s: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionReport {
    pub layers: Vec<LayerSection>,
    pub repairs: Vec<SectionRepair>,
    pub continuity: Vec<RingLink>,
    pub simplification: SimplificationSummary,
    pub options: SectionOptions,
    #[serde(skip)]
    pub profile: SectionProfile,
}

pub fn fixed_slabs(
    request: &FixedSlabs,
    top_z_mm: f64,
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<Vec<LayerSlab>> {
    let q = Quantizer::new(policy)?;
    if !request.origin_z_mm.is_finite()
        || !request.height_mm.is_finite()
        || request.height_mm <= 0.
        || request.count == 0
        || !top_z_mm.is_finite()
        || top_z_mm <= request.origin_z_mm
    {
        return Err(error(
            "invalid_slabs",
            "Finite positive source extent, height and slab count required.",
        ));
    }
    let extent = request.origin_z_mm + request.height_mm * request.count as f64;
    let source_top_tick = q.tick(top_z_mm)?;
    let source_top_quantized = q.mm(source_top_tick);
    let adjustment = source_top_quantized - top_z_mm;
    if adjustment.abs() > policy.max_boundary_error_mm {
        return Err(error(
            "numeric_uncertainty",
            "Final source-height quantization exceeds the declared accuracy.",
        ));
    }
    if !extent.is_finite() || source_top_tick > q.tick(extent)? {
        return Err(error(
            "slab_extent",
            "Declared fixed slabs do not cover the complete source height.",
        ));
    }
    let mut slabs = Vec::new();
    for index in 0..request.count {
        let bottom_mm = request.origin_z_mm + request.height_mm * index as f64;
        if q.tick(bottom_mm)? >= source_top_tick {
            break;
        }
        let nominal_top = request.origin_z_mm + request.height_mm * (index as f64 + 1.);
        let last = q.tick(nominal_top)? >= source_top_tick;
        let top_mm = if last { top_z_mm } else { nominal_top };
        let (bottom, top) = (q.tick(bottom_mm)?, q.tick(top_mm)?);
        if top - bottom < 2 {
            return Err(error(
                "unresolvable_slab",
                "Positive final/ordinary slab has no interior section tick; no sliver is dropped.",
            ));
        }
        budget.charge(128, 1)?;
        slabs.push(LayerSlab {
            index,
            bottom,
            section: bottom + (top - bottom) / 2,
            top,
            requested_bottom_mm: bottom_mm,
            requested_top_mm: top_mm,
            final_sliver: top < q.tick(nominal_top)?,
            source_top_mm: last.then_some(top_z_mm),
            top_quantization_delta_mm: if last { adjustment } else { q.mm(top) - top_mm },
        });
    }
    if slabs.is_empty() {
        return Err(error("invalid_slabs", "No positive slabs."));
    }
    Ok(slabs)
}

/// Strict FS04 sections under the policy (`SectionOptions::strict_for`):
/// open or non-simple assemblies are refused with located diagnostics.
pub fn section_mesh(
    mesh: &SurfaceMesh,
    slabs: &[LayerSlab],
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<Vec<LayerSection>> {
    section_mesh_with(
        mesh,
        slabs,
        policy,
        &SectionOptions::strict_for(policy),
        budget,
    )
    .map(|report| report.layers)
}

/// Deadline/cancellation observed inside parallel workers.
#[derive(Clone)]
struct Stop {
    deadline: Instant,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Stop {
    fn check(&self) -> Result<()> {
        if self.flag.load(Ordering::Relaxed) {
            return Err(error(
                "cancelled",
                "Section work cancelled; no partial printable region returned.",
            ));
        }
        if Instant::now() >= self.deadline {
            return Err(error(
                "resource_budget",
                "Section wall-time allowance exhausted.",
            ));
        }
        Ok(())
    }
}

/// A worker-local budget for polygon validation inside the parallel stage:
/// the parent's deadline, no separate byte/work allowance (retained output is
/// charged to the parent after the join). Cancellation of the parent is
/// polled between stages through `Stop`.
fn worker_budget(stop: &Stop) -> Result<WorkBudget> {
    let remaining = stop.deadline.saturating_duration_since(Instant::now());
    let resources = ResourceBudget {
        memory_bytes: 1 << 60,
        max_input_bytes: 1,
        wall_time_seconds: remaining.as_secs().saturating_add(2),
        max_candidates: 1,
    };
    let mut budget = WorkBudget::with_work_limit(&resources, 1 << 60)?;
    budget.tighten_deadline(stop.deadline)?;
    Ok(budget)
}

pub fn section_mesh_with(
    mesh: &SurfaceMesh,
    slabs: &[LayerSlab],
    policy: &AccuracyPolicy,
    options: &SectionOptions,
    budget: &mut WorkBudget,
) -> Result<SectionReport> {
    let started = Instant::now();
    let profiling = std::env::var_os("FSLICER_PROFILE_MESH").is_some();
    let q = Quantizer::new(policy)?;
    let base_error = base_section_error(mesh, &q);
    if !options.simplify_deviation_mm.is_finite()
        || options.simplify_deviation_mm < 0.
        || !options.max_stitch_mm.is_finite()
        || options.max_stitch_mm < 0.
        || options.threads == Some(0)
    {
        return Err(error(
            "section_options",
            "Finite nonnegative simplification and stitch bounds and a positive thread count required.",
        ));
    }
    if base_error + options.simplify_deviation_mm > policy.max_boundary_error_mm {
        return Err(error(
            "numeric_uncertainty",
            format!(
                "Mesh construction, rounding and Z-lattice error {base_error:.3e} mm plus the requested simplification {} mm exceed the section policy ceiling {} mm.",
                options.simplify_deviation_mm, policy.max_boundary_error_mm
            ),
        ));
    }
    if slabs.is_empty() {
        return Err(error("invalid_slabs", "Section request has no slabs."));
    }
    for (si, slab) in slabs.iter().enumerate() {
        if !(slab.bottom < slab.section && slab.section < slab.top)
            || (si > 0
                && (slabs[si - 1].section >= slab.section || slabs[si - 1].top != slab.bottom))
        {
            return Err(error(
                "invalid_slabs",
                "Slabs require strict interior planes, ascending contiguous boundaries.",
            ));
        }
        for ticks in [slab.bottom, slab.section, slab.top] {
            q.check_point(Point { x: ticks, y: 0 })?;
        }
        if !slab.requested_bottom_mm.is_finite()
            || !slab.requested_top_mm.is_finite()
            || q.tick(slab.requested_bottom_mm)? != slab.bottom
            || q.tick(slab.requested_top_mm)? != slab.top
        {
            return Err(error(
                "invalid_slabs",
                "Physical requested boundaries disagree with checked ticks.",
            ));
        }
    }
    budget.checkpoint()?;
    budget.charge(
        (mesh.faces.len() as u64 + slabs.len() as u64).saturating_mul(8),
        mesh.faces.len() as u64 + slabs.len() as u64,
    )?;
    // Minetto bucket lists: L[k] = faces whose zmin lies in (s[k-1], s[k]],
    // by one merge traversal of the zmin-sorted intervals; then one sweep with
    // swap_remove, so each face enters and leaves the active set once.
    let sweep_start = Instant::now();
    let mut bucket_of = Vec::with_capacity(mesh.intervals.len());
    let mut k = 0;
    for interval in &mesh.intervals {
        while k < slabs.len() && slabs[k].section < interval.zmin {
            k += 1;
        }
        bucket_of.push(k);
    }
    let mut active: Vec<u32> = Vec::new();
    let mut crossing: Vec<Vec<u32>> = Vec::with_capacity(slabs.len());
    let mut next = 0;
    for (k, slab) in slabs.iter().enumerate() {
        while next < mesh.intervals.len() && bucket_of[next] == k {
            active.push(mesh.intervals[next].face);
            next += 1;
        }
        let mut j = 0;
        while j < active.len() {
            let face = active[j] as usize;
            let zmax = mesh.z_ticks[mesh.faces[face][0]]
                .max(mesh.z_ticks[mesh.faces[face][1]])
                .max(mesh.z_ticks[mesh.faces[face][2]]);
            // Lattice: 2*zmax > 2*section+1  <=>  zmax > section.
            if zmax <= slab.section {
                active.swap_remove(j);
            } else {
                j += 1;
            }
        }
        let mut faces = active.clone();
        faces.sort_unstable();
        crossing.push(faces);
    }
    drop(bucket_of);
    let sweep_s = sweep_start.elapsed().as_secs_f64();
    let total_segments: u64 = crossing.iter().map(|f| f.len() as u64).sum();
    let (_, deadline, flag) = budget.backend_allowance();
    let stop = Stop { deadline, flag };
    let implementation = super::implementation_identity();
    let context = Context {
        mesh,
        policy,
        options,
        q: &q,
        base_error,
        slabs,
        implementation: &implementation,
        stop: &stop,
    };
    // Heaviest-first dynamic schedule: slabs are claimed in descending crossing
    // count so the dense layers start first. Every slab writes only its own
    // result; outputs are assembled in slab order.
    let mut order = (0..slabs.len()).collect::<Vec<_>>();
    order.sort_by_key(|&k| (std::cmp::Reverse(crossing[k].len()), k));
    let results: Vec<Mutex<Option<Result<SlabOutput>>>> =
        (0..slabs.len()).map(|_| Mutex::new(None)).collect();
    let claimed = AtomicUsize::new(0);
    let slabs_start = Instant::now();
    let run = || {
        let workers = rayon::current_num_threads().min(slabs.len()).max(1);
        rayon::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|_| {
                    let mut scratch = Scratch::new(mesh);
                    loop {
                        let i = claimed.fetch_add(1, Ordering::Relaxed);
                        let Some(&k) = order.get(i) else {
                            break;
                        };
                        let output = section_slab(&context, k, &crossing, &mut scratch);
                        *results[k].lock().unwrap_or_else(|p| p.into_inner()) = Some(output);
                    }
                });
            }
        });
        rayon::current_num_threads()
    };
    let threads = match options.threads {
        Some(n) => rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .map_err(|e| error("section_threads", e.to_string()))?
            .install(run),
        None => run(),
    };
    let slabs_s = slabs_start.elapsed().as_secs_f64();
    budget.checkpoint()?;
    let mut outputs = Vec::with_capacity(slabs.len());
    for (k, cell) in results.into_iter().enumerate() {
        let output = cell
            .into_inner()
            .unwrap_or_else(|p| p.into_inner())
            .ok_or_else(|| error("section_internal", format!("Slab {k} was not sectioned.")))?;
        outputs.push(output?);
    }
    // Ring continuity through the surface band between consecutive planes.
    let continuity_start = Instant::now();
    let mut continuity = Vec::new();
    for k in 0..outputs.len().saturating_sub(1) {
        let (lower, upper) = (&outputs[k], &outputs[k + 1]);
        // (component in band k) for rings of layer k+1, via their first face.
        let mut above: Vec<(u32, u32)> = upper
            .ring_faces
            .iter()
            .enumerate()
            .filter_map(|(ring, &face)| {
                let found = lower
                    .band_upper_faces
                    .binary_search_by_key(&face, |&(f, _)| f)
                    .ok()?;
                Some((lower.band_upper_faces[found].1, ring as u32))
            })
            .collect();
        above.sort_unstable();
        for (ring, &component) in lower.ring_components.iter().enumerate() {
            if component == NONE {
                continue;
            }
            let from = above.partition_point(|&(c, _)| c < component);
            for &(c, upper_ring) in &above[from..] {
                if c != component {
                    break;
                }
                continuity.push(RingLink {
                    slab_below: slabs[k].index,
                    below: ring as u32,
                    above: upper_ring,
                });
            }
        }
    }
    let continuity_s = continuity_start.elapsed().as_secs_f64();
    let mut layers = Vec::with_capacity(outputs.len());
    let mut repairs = Vec::new();
    let mut simplification = SimplificationSummary {
        requested_mm: options.simplify_deviation_mm,
        max_measured_mm: 0.,
        points_before: 0,
        points_after: 0,
        fallback_layers: vec![],
    };
    let mut worker_s = 0f64;
    let mut heaviest_slab_s = 0f64;
    let mut retained = 0u64;
    for output in outputs {
        simplification.max_measured_mm = simplification.max_measured_mm.max(output.deviation_mm);
        simplification.points_before += output.points_before;
        simplification.points_after += output.points_after;
        if output.fallback {
            simplification
                .fallback_layers
                .push(output.section.slab.index);
        }
        worker_s += output.elapsed_s;
        heaviest_slab_s = heaviest_slab_s.max(output.elapsed_s);
        retained =
            retained.saturating_add(output.section.polygons.retained_bytes()?.saturating_add(
                (output.section.segments.capacity() * std::mem::size_of::<AttributedSegment>())
                    as u64,
            ));
        repairs.extend(output.repairs);
        layers.push(output.section);
    }
    budget.charge(retained, total_segments)?;
    let total_s = started.elapsed().as_secs_f64();
    let profile = SectionProfile {
        threads,
        layers: layers.len(),
        segments: total_segments,
        sweep_s,
        slabs_s,
        continuity_s,
        total_s,
        layers_per_s: layers.len() as f64 / total_s.max(1e-9),
        segments_per_s: total_segments as f64 / total_s.max(1e-9),
        worker_s,
        heaviest_slab_s,
    };
    if profiling {
        eprintln!(
            "fslicer_section_profile {}",
            serde_json::json!({
                "stage": "sectioning_complete",
                "object": mesh.object.id,
                "threads": profile.threads,
                "layers": profile.layers,
                "segments": profile.segments,
                "points_before_simplification": simplification.points_before,
                "points_after_simplification": simplification.points_after,
                "simplify_deviation_mm": options.simplify_deviation_mm,
                "max_measured_deviation_mm": simplification.max_measured_mm,
                "repairs": repairs.len(),
                "sweep_s": profile.sweep_s,
                "slabs_s": profile.slabs_s,
                "continuity_s": profile.continuity_s,
                "elapsed_s": profile.total_s,
                "worker_cpu_s": profile.worker_s,
                "heaviest_slab_s": profile.heaviest_slab_s,
                "layers_per_s": profile.layers_per_s,
                "segments_per_s": profile.segments_per_s,
            })
        );
    }
    Ok(SectionReport {
        layers,
        repairs,
        continuity,
        simplification,
        options: options.clone(),
        profile,
    })
}

struct Context<'a> {
    mesh: &'a SurfaceMesh,
    policy: &'a AccuracyPolicy,
    options: &'a SectionOptions,
    q: &'a Quantizer,
    base_error: f64,
    slabs: &'a [LayerSlab],
    implementation: &'a super::ImplementationIdentity,
    stop: &'a Stop,
}

/// Per-worker scratch maps indexed by mesh edge / face id, reset through
/// dirty lists so each slab costs O(its segments).
struct Scratch {
    start_of: Vec<u32>,
    end_of: Vec<u32>,
    /// Index into `crossings` of each edge's crossing with the current plane
    /// (NONE until computed): both faces of an edge share one computation.
    edge_slot: Vec<u32>,
    crossings: Vec<Point>,
    dirty_edges: Vec<u32>,
    band_local: Vec<u32>,
    dirty_faces: Vec<u32>,
    budget: Option<WorkBudget>,
}
const MULTI: u32 = u32::MAX - 1;
impl Scratch {
    fn new(mesh: &SurfaceMesh) -> Self {
        Self {
            start_of: vec![NONE; mesh.edges.len()],
            end_of: vec![NONE; mesh.edges.len()],
            edge_slot: vec![NONE; mesh.edges.len()],
            crossings: vec![],
            dirty_edges: vec![],
            band_local: vec![NONE; mesh.faces.len()],
            dirty_faces: vec![],
            budget: None,
        }
    }
    fn reset(&mut self) {
        for &e in &self.dirty_edges {
            self.start_of[e as usize] = NONE;
            self.end_of[e as usize] = NONE;
            self.edge_slot[e as usize] = NONE;
        }
        self.dirty_edges.clear();
        self.crossings.clear();
        for &f in &self.dirty_faces {
            self.band_local[f as usize] = NONE;
        }
        self.dirty_faces.clear();
    }
}

#[derive(Clone, Copy)]
struct Seg {
    start: Point,
    end: Point,
    face: u32,
    start_edge: u32,
    end_edge: u32,
}

struct SlabOutput {
    section: LayerSection,
    repairs: Vec<SectionRepair>,
    deviation_mm: f64,
    points_before: u64,
    points_after: u64,
    fallback: bool,
    elapsed_s: f64,
    /// First source face of each final ring (polygons.rings() order), or NONE.
    ring_faces: Vec<u32>,
    /// Band component (band between this plane and the next) of each final ring.
    ring_components: Vec<u32>,
    /// (face, band component) for faces crossing the next plane, sorted.
    band_upper_faces: Vec<(u32, u32)>,
}

/// XY of the crossing of `edge` with the nominal section plane. The lattice
/// decides which vertex is below; the point is interpolated in f64 from the
/// source coordinates at the nominal plane, in a canonical vertex order, and
/// clamped to the edge (a vertex within ε above the plane that the lattice
/// puts below crosses at itself). Exact endpoints are used at t = 0 / 1.
fn crossing_point(mesh: &SurfaceMesh, edge: u32, z: f64, q: &Quantizer) -> Result<Point> {
    let [a, b] = mesh.edges[edge as usize];
    let (p, r) = (mesh.vertices[a as usize], mesh.vertices[b as usize]);
    let (p, r) = if p.partial_cmp(&r) == Some(std::cmp::Ordering::Greater) {
        (r, p)
    } else {
        (p, r)
    };
    let t = (z - p[2]) / (r[2] - p[2]);
    if !t.is_finite() {
        return Err(error(
            "intersection_uncertainty",
            "Invalid canonical edge parameter.",
        ));
    }
    let xy = if t <= 0. {
        [p[0], p[1]]
    } else if t >= 1. {
        [r[0], r[1]]
    } else {
        [p[0] + t * (r[0] - p[0]), p[1] + t * (r[1] - p[1])]
    };
    q.point(xy)
}

/// Named wall-clock laps inside one slab worker (opt-in profile only).
struct Stamps {
    last: Instant,
    laps: Vec<(&'static str, f64)>,
}
impl Stamps {
    fn new(start: Instant) -> Self {
        Self {
            last: start,
            laps: vec![],
        }
    }
    fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        self.laps.push((name, (now - self.last).as_secs_f64()));
        self.last = now;
    }
    fn laps(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.laps
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect(),
        )
    }
}

/// An open polyline left by Tier 1: its points and the segments at its ends.
struct Open {
    points: Vec<Point>,
    head_seg: usize,
    tail_seg: usize,
    length: f64,
}
/// A closed ring before validation, with its first source segment.
struct Closed {
    points: Vec<Point>,
    first_seg: usize,
}

fn dedup_ring(points: &mut Vec<Point>) {
    points.dedup();
    while points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
}
fn area2(points: &[Point]) -> i128 {
    let n = points.len();
    (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x)
        })
        .sum()
}
fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x) as f64).hypot((a.y - b.y) as f64)
}

fn section_slab(
    ctx: &Context<'_>,
    k: usize,
    crossing: &[Vec<u32>],
    scratch: &mut Scratch,
) -> Result<SlabOutput> {
    let started = Instant::now();
    ctx.stop.check()?;
    if scratch.budget.is_none() {
        scratch.budget = Some(worker_budget(ctx.stop)?);
    }
    scratch.reset();
    let mesh = ctx.mesh;
    let slab = &ctx.slabs[k];
    let z = ctx.q.mm(slab.section);
    let faces = &crossing[k];
    // Segments, directed by face winding: leave (above -> below) to enter.
    let mut segs: Vec<Seg> = Vec::with_capacity(faces.len());
    for &fi in faces {
        let face = mesh.faces[fi as usize];
        let (mut leave, mut enter) = (NONE, NONE);
        for j in 0..3 {
            let above_a = mesh.z_ticks[face[j]] > slab.section;
            let above_b = mesh.z_ticks[face[(j + 1) % 3]] > slab.section;
            if above_a != above_b {
                let edge = mesh.face_edges[fi as usize][j];
                if above_a {
                    leave = edge;
                } else {
                    enter = edge;
                }
            }
        }
        if leave == NONE || enter == NONE {
            return Err(located(
                "section_internal",
                "A crossing face must have one leaving and one entering edge.",
                &mesh.object.id,
                &[fi as usize],
            ));
        }
        let mut point = |edge: u32| -> Result<Point> {
            let e = edge as usize;
            if scratch.edge_slot[e] == NONE {
                let crossing = crossing_point(mesh, edge, z, ctx.q)?;
                scratch.edge_slot[e] = scratch.crossings.len() as u32;
                scratch.crossings.push(crossing);
                scratch.dirty_edges.push(edge);
            }
            Ok(scratch.crossings[scratch.edge_slot[e] as usize])
        };
        segs.push(Seg {
            start: point(leave)?,
            end: point(enter)?,
            face: fi,
            start_edge: leave,
            end_edge: enter,
        });
    }
    let mut stamps = Stamps::new(started);
    stamps.mark("segments");
    // Tier 1: chain by mesh edge id.
    for (i, s) in segs.iter().enumerate() {
        for (map, edge) in [
            (&mut scratch.start_of, s.start_edge),
            (&mut scratch.end_of, s.end_edge),
        ] {
            let slot = &mut map[edge as usize];
            *slot = if *slot == NONE { i as u32 } else { MULTI };
        }
        // Both edges were recorded dirty when their crossing was computed.
    }
    let next_of = |i: usize| -> Option<usize> {
        let n = scratch.start_of[segs[i].end_edge as usize];
        (n != NONE && n != MULTI).then_some(n as usize)
    };
    let prev_of = |i: usize| -> Option<usize> {
        let p = scratch.end_of[segs[i].start_edge as usize];
        (p != NONE && p != MULTI).then_some(p as usize)
    };
    let mut used = vec![false; segs.len()];
    let mut back_seen = vec![false; segs.len()];
    let mut closed: Vec<Closed> = vec![];
    let mut open: Vec<Open> = vec![];
    for s0 in 0..segs.len() {
        if used[s0] {
            continue;
        }
        // Walk back to the chain head (or around a cycle to s0).
        let mut head = s0;
        back_seen[s0] = true;
        let mut walked = vec![s0];
        while let Some(p) = prev_of(head) {
            if used[p] || back_seen[p] {
                break;
            }
            back_seen[p] = true;
            walked.push(p);
            head = p;
        }
        for w in walked {
            back_seen[w] = false;
        }
        let mut chain = vec![head];
        used[head] = true;
        let mut cur = head;
        let mut is_closed = false;
        while let Some(n) = next_of(cur) {
            if n == head {
                is_closed = true;
                break;
            }
            if used[n] {
                break;
            }
            used[n] = true;
            chain.push(n);
            cur = n;
        }
        let mut points: Vec<Point> = chain.iter().map(|&i| segs[i].start).collect();
        if is_closed {
            dedup_ring(&mut points);
            closed.push(Closed {
                points,
                first_seg: head,
            });
        } else {
            points.push(segs[cur].end);
            points.dedup();
            let length = points.windows(2).map(|w| distance(w[0], w[1])).sum();
            open.push(Open {
                points,
                head_seg: head,
                tail_seg: cur,
                length,
            });
        }
    }
    drop(used);
    let mut repairs = vec![];
    let object_id = &mesh.object.id;
    let repair = |kind: &'static str| SectionRepair {
        object_id: object_id.clone(),
        slab_index: slab.index,
        section_tick: slab.section,
        kind,
        band: None,
        gap_mm: 0.,
        reversed: false,
        faces: vec![],
        components: vec![],
        points: vec![],
        detail: String::new(),
    };
    stamps.mark("chain");
    // Tiers 2-3: exact endpoint chaining, then bounded best-first gap closing.
    if !open.is_empty() {
        let joined = close_open_polylines(ctx, &segs, &open, &mut repairs, &repair)?;
        closed.extend(joined);
    }
    ctx.stop.check()?;
    // Degenerate rings (fewer than three distinct points, or zero area) carry
    // no area. The strict contract passes them to validation, which refuses.
    if ctx.options.repair {
        let mut kept = Vec::with_capacity(closed.len());
        for ring in closed {
            if ring.points.len() < 3 || area2(&ring.points) == 0 {
                let seg = segs[ring.first_seg];
                repairs.push(SectionRepair {
                    faces: vec![u64::from(seg.face)],
                    components: vec![mesh.components[seg.face as usize]],
                    points: ring.points.clone(),
                    detail: format!("{} distinct point(s), zero area", ring.points.len()),
                    ..repair("degenerate_ring_dropped")
                });
            } else {
                kept.push(ring);
            }
        }
        closed = kept;
    }
    let points_before = closed.iter().map(|r| r.points.len() as u64).sum::<u64>();
    // Simplify, validate once; on failure validate the exact rings; on failure
    // the fill-rule union (tolerant) or a located refusal (strict).
    let tolerance_ticks = ctx.options.simplify_deviation_mm / ctx.policy.quantum_mm;
    let budget = scratch.budget.as_mut().expect("worker budget");
    let mut deviation_ticks = 0f64;
    let mut fallback = false;
    let unsimplified: Vec<Ring> = closed
        .iter()
        .map(|r| Ring {
            points: r.points.clone(),
        })
        .collect();
    let simplified = if tolerance_ticks > 0. {
        let mut rings = Vec::with_capacity(unsimplified.len());
        for ring in &unsimplified {
            let (points, deviation) = simplify_ring(&ring.points, tolerance_ticks);
            deviation_ticks = deviation_ticks.max(deviation);
            rings.push(Ring { points });
        }
        Some(rings)
    } else {
        None
    };
    stamps.mark("simplify");
    let mut union_used = false;
    let polygons = match simplified.map(|rings| PolygonSet::from_rings(rings, ctx.policy, budget)) {
        Some(Ok(polygons)) => polygons,
        other => {
            if let Some(Err(failure)) = other {
                fallback = true;
                deviation_ticks = 0.;
                repairs.push(SectionRepair {
                    detail: format!(
                        "simplified rings failed validation ({}: {}); exact rings used",
                        failure.code, failure.message
                    ),
                    ..repair("simplification_fallback")
                });
            }
            match PolygonSet::from_rings(unsimplified.clone(), ctx.policy, budget) {
                Ok(polygons) => polygons,
                Err(failure) => {
                    let non_simple = matches!(
                        failure.code.as_str(),
                        "self_intersecting_contour"
                            | "touching_contours"
                            | "collapsed_contour"
                            | "collapsed_edge"
                    );
                    if !ctx.options.repair || !non_simple {
                        return Err(located(
                            &failure.code,
                            format!(
                                "Slab {} (section tick {}): {}",
                                slab.index, slab.section, failure.message
                            ),
                            object_id,
                            &closed
                                .iter()
                                .take(8)
                                .map(|r| segs[r.first_seg].face as usize)
                                .collect::<Vec<_>>(),
                        ));
                    }
                    union_used = true;
                    let polygons =
                        fill_rule_union(&unsimplified, ctx.policy, budget).map_err(|e| {
                            located(
                                &e.code,
                                format!(
                                    "Slab {} fill-rule union after {}: {}",
                                    slab.index, failure.code, e.message
                                ),
                                object_id,
                                &[],
                            )
                        })?;
                    repairs.push(SectionRepair {
                        detail: format!(
                            "NonZero union of {} assembled rings after {}: {}",
                            unsimplified.len(),
                            failure.code,
                            failure.message
                        ),
                        ..repair("fill_rule_union")
                    });
                    polygons
                }
            }
        }
    };
    ctx.stop.check()?;
    let deviation_mm = (deviation_ticks * ctx.policy.quantum_mm).next_up();
    let deviation_mm = if deviation_ticks > 0. {
        deviation_mm
    } else {
        0.
    };
    let error_bound = ctx.base_error + deviation_mm;
    let mut polygons = polygons;
    polygons.boundary_error_bound_mm = error_bound;
    let points_after = polygons.rings().map(|r| r.points.len() as u64).sum::<u64>();
    let rings_after = polygons.rings().count();
    // Map final rings to their first source face by the lexicographic minimum
    // point (never removed by simplification or collinear canonicalization).
    let mut by_min: Vec<(Point, u32)> = if union_used {
        vec![]
    } else {
        closed
            .iter()
            .filter_map(|r| r.points.iter().min().map(|&p| (p, segs[r.first_seg].face)))
            .collect()
    };
    by_min.sort_unstable();
    let ring_faces: Vec<u32> = polygons
        .rings()
        .map(|r| {
            r.points
                .iter()
                .min()
                .and_then(|p| {
                    by_min
                        .binary_search_by_key(p, |&(q, _)| q)
                        .ok()
                        .map(|i| by_min[i].1)
                })
                .unwrap_or(NONE)
        })
        .collect();
    stamps.mark("validate");
    let (ring_components, band_upper_faces) =
        band_components(ctx, k, crossing, &ring_faces, scratch);
    let mut segments: Vec<AttributedSegment> = segs
        .iter()
        .filter(|s| s.start != s.end)
        .map(|s| AttributedSegment {
            start: s.start,
            end: s.end,
            face_index: u64::from(s.face),
            component_id: mesh.components[s.face as usize],
            features: mesh.face_features[s.face as usize].clone(),
            edges: [s.start_edge, s.end_edge],
        })
        .collect();
    segments.sort_by_key(|s| (s.start, s.end, s.face_index));
    stamps.mark("band_and_segments");
    if std::env::var_os("FSLICER_PROFILE_MESH").is_some() {
        eprintln!(
            "fslicer_section_profile {}",
            serde_json::json!({
                "stage": "slab",
                "object": mesh.object.id,
                "layer": slab.index,
                "segments": segs.len(),
                "rings": rings_after,
                "points_before": points_before,
                "points_after": points_after,
                "seconds": stamps.laps(),
            })
        );
    }
    Ok(SlabOutput {
        section: LayerSection {
            implementation: ctx.implementation.clone(),
            object: mesh.object.clone(),
            slab: slab.clone(),
            polygons,
            segments,
            inherited_features: mesh.inherited_features.clone(),
            numerical_error_bound_mm: error_bound,
            source_tessellation_error_mm: mesh.source_tessellation_error_mm,
            half_open_rule: HALF_OPEN_RULE,
        },
        repairs,
        deviation_mm,
        points_before,
        points_after,
        fallback,
        elapsed_s: started.elapsed().as_secs_f64(),
        ring_faces,
        ring_components,
        band_upper_faces,
    })
}

/// Tier 4: NonZero union of the assembled rings, then strict validation.
fn fill_rule_union(
    rings: &[Ring],
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<PolygonSet> {
    let paths: clipper2_rust::Paths64 = rings
        .iter()
        .map(|r| {
            r.points
                .iter()
                .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                .collect()
        })
        .collect();
    let output = PolygonSet::union_generated_paths(&paths, policy, budget)?;
    let rings = output
        .into_iter()
        .map(|path| {
            let mut points: Vec<Point> =
                path.into_iter().map(|p| Point { x: p.x, y: p.y }).collect();
            dedup_ring(&mut points);
            Ring { points }
        })
        .filter(|r| r.points.len() >= 3 && area2(&r.points) != 0)
        .collect();
    PolygonSet::from_rings(rings, policy, budget)
}

/// Connected components of the surface band between plane k and plane k+1
/// (faces meeting the open band, joined across edges that meet it). Returns
/// the component of each final ring of layer k (via its first face) and the
/// sorted (face, component) list of the faces crossing plane k+1.
fn band_components(
    ctx: &Context<'_>,
    k: usize,
    crossing: &[Vec<u32>],
    ring_faces: &[u32],
    scratch: &mut Scratch,
) -> (Vec<u32>, Vec<(u32, u32)>) {
    let Some(next) = ctx.slabs.get(k + 1) else {
        return (vec![NONE; ring_faces.len()], vec![]);
    };
    let mesh = ctx.mesh;
    let (low, high) = (ctx.slabs[k].section, next.section);
    // Band faces: crossing plane k, or with zmin in (low, high].
    let mut band: Vec<u32> = crossing[k].clone();
    let from = mesh.intervals.partition_point(|v| v.zmin <= low);
    let to = mesh.intervals.partition_point(|v| v.zmin <= high);
    band.extend(mesh.intervals[from..to].iter().map(|v| v.face));
    for (local, &f) in band.iter().enumerate() {
        scratch.band_local[f as usize] = local as u32;
        scratch.dirty_faces.push(f);
    }
    let mut parent: Vec<u32> = (0..band.len() as u32).collect();
    fn root(parent: &mut [u32], mut x: u32) -> u32 {
        while parent[x as usize] != x {
            let up = parent[parent[x as usize] as usize];
            parent[x as usize] = up;
            x = up;
        }
        x
    }
    for (local, &f) in band.iter().enumerate() {
        let face = mesh.faces[f as usize];
        for j in 0..3 {
            let g = mesh.face_neighbours[f as usize][j];
            if g == NONE {
                continue;
            }
            let other = scratch.band_local[g as usize];
            if other == NONE {
                continue;
            }
            // The shared edge meets the open band (low, high) on the lattice.
            let (za, zb) = (mesh.z_ticks[face[j]], mesh.z_ticks[face[(j + 1) % 3]]);
            if za.max(zb) <= low || za.min(zb) > high {
                continue;
            }
            let (a, b) = (root(&mut parent, local as u32), root(&mut parent, other));
            if a != b {
                let (lo, hi) = (a.min(b), a.max(b));
                parent[hi as usize] = lo;
            }
        }
    }
    let ring_components = ring_faces
        .iter()
        .map(|&f| {
            if f == NONE || scratch.band_local[f as usize] == NONE {
                NONE
            } else {
                let local = scratch.band_local[f as usize];
                band[root(&mut parent, local) as usize]
            }
        })
        .collect();
    let mut upper = Vec::new();
    for (local, &f) in band.iter().enumerate() {
        let zs = mesh.faces[f as usize].map(|v| mesh.z_ticks[v]);
        let (zmin, zmax) = (zs[0].min(zs[1]).min(zs[2]), zs[0].max(zs[1]).max(zs[2]));
        if zmin <= high && zmax > high {
            upper.push((f, band[root(&mut parent, local as u32) as usize]));
        }
    }
    upper.sort_unstable();
    (ring_components, upper)
}

/// Terminus of an open polyline: `2 * polyline` is its head (first point),
/// `2 * polyline + 1` its tail (last point).
fn terminus_point(open: &[Open], t: usize) -> Point {
    let o = &open[t / 2];
    if t % 2 == 0 {
        o.points[0]
    } else {
        *o.points.last().unwrap()
    }
}

/// Tiers 2 and 3 over the open polylines of one layer: exact endpoint joins
/// (in order, then reversed), then the best-first matcher in bands of 2
/// quanta and 0.02 mm (in order only) and `max_stitch_mm` (reversal
/// allowed). Every join is reported; unmatched ends are a located refusal.
fn close_open_polylines(
    ctx: &Context<'_>,
    segs: &[Seg],
    open: &[Open],
    repairs: &mut Vec<SectionRepair>,
    repair: &dyn Fn(&'static str) -> SectionRepair,
) -> Result<Vec<Closed>> {
    let mesh = ctx.mesh;
    let n = open.len();
    let quantum = ctx.policy.quantum_mm;
    let face_at = |t: usize| {
        let o = &open[t / 2];
        segs[if t % 2 == 0 { o.head_seg } else { o.tail_seg }].face
    };
    // partner[t] = the terminus t is joined to, NONE while free.
    let mut partner = vec![NONE; 2 * n];
    // Union-find over polylines with per-chain reversal flag.
    let mut parent: Vec<u32> = (0..n as u32).collect();
    let mut reversal = vec![false; n];
    let mut closed_chain = vec![false; n];
    fn root(parent: &mut [u32], mut x: u32) -> u32 {
        while parent[x as usize] != x {
            let up = parent[parent[x as usize] as usize];
            parent[x as usize] = up;
            x = up;
        }
        x
    }
    let length_of_chain = |parent: &mut [u32], r: u32| -> f64 {
        (0..n)
            .filter(|&i| root(parent, i as u32) == r)
            .map(|i| open[i].length)
            .sum()
    };
    let bands: [(u8, f64, bool); 5] = [
        (0, 0., false),
        (0, 0., true),
        (1, 2. * quantum, false),
        (2, 0.02, false),
        (3, ctx.options.max_stitch_mm, true),
    ];
    for (band, cap_mm, allow_reversed) in bands {
        if !ctx.options.repair {
            break;
        }
        let cap = cap_mm / quantum;
        // Candidate pairs among free termini within the band cap (grid hash).
        let free: Vec<usize> = (0..2 * n).filter(|&t| partner[t] == NONE).collect();
        if free.is_empty() {
            break;
        }
        let cell = (cap.max(1.)).ceil() as i64;
        let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> =
            std::collections::HashMap::new();
        for &t in &free {
            let p = terminus_point(open, t);
            grid.entry((p.x.div_euclid(cell), p.y.div_euclid(cell)))
                .or_default()
                .push(t);
        }
        let mut candidates: Vec<(i128, bool, usize, usize)> = vec![];
        for &a in &free {
            let p = terminus_point(open, a);
            let (cx, cy) = (p.x.div_euclid(cell), p.y.div_euclid(cell));
            for dx in -1..=1 {
                for dy in -1..=1 {
                    let Some(list) = grid.get(&(cx + dx, cy + dy)) else {
                        continue;
                    };
                    for &b in list {
                        // Each unordered pair once, tail-first for in-order joins.
                        if b == a {
                            continue;
                        }
                        let in_order = (a % 2 == 1) && (b % 2 == 0);
                        let reversed = a % 2 == b % 2;
                        if !(in_order || (reversed && a < b && allow_reversed)) {
                            continue;
                        }
                        let r = terminus_point(open, b);
                        let d2 = i128::from(p.x - r.x).pow(2) + i128::from(p.y - r.y).pow(2);
                        if (d2 as f64) > cap * cap {
                            continue;
                        }
                        candidates.push((d2, reversed, a, b));
                    }
                }
            }
        }
        candidates.sort_unstable();
        for (d2, reversed, a, b) in candidates {
            if partner[a] != NONE || partner[b] != NONE {
                continue;
            }
            let (ra, rb) = (
                root(&mut parent, (a / 2) as u32),
                root(&mut parent, (b / 2) as u32),
            );
            if (band == 1 || band == 2) && (reversal[ra as usize] || reversal[rb as usize]) {
                continue;
            }
            let gap = (d2 as f64).sqrt();
            if ra == rb {
                // Closing a chain on itself: reject when another free terminus
                // is nearer and the gap is not small against the chain.
                let nearer_other = free.iter().any(|&t| {
                    partner[t] == NONE
                        && root(&mut parent, (t / 2) as u32) != ra
                        && [a, b].iter().any(|&own| {
                            distance(terminus_point(open, own), terminus_point(open, t)) < gap
                        })
                });
                if nearer_other && gap >= 0.3 * length_of_chain(&mut parent, ra) {
                    continue;
                }
                closed_chain[ra as usize] = true;
            } else {
                let (lo, hi) = (ra.min(rb), ra.max(rb));
                parent[hi as usize] = lo;
                reversal[lo as usize] |= reversal[hi as usize] || reversed;
                closed_chain[lo as usize] = false;
            }
            partner[a] = b as u32;
            partner[b] = a as u32;
            let (fa, fb) = (face_at(a), face_at(b));
            repairs.push(SectionRepair {
                band: Some(band),
                gap_mm: gap * quantum,
                reversed,
                faces: vec![u64::from(fa), u64::from(fb)],
                components: vec![mesh.components[fa as usize], mesh.components[fb as usize]],
                points: vec![terminus_point(open, a), terminus_point(open, b)],
                detail: format!(
                    "{} {} {}",
                    if band == 0 {
                        "exact endpoint join"
                    } else {
                        "gap closed"
                    },
                    if reversed {
                        "with reversal"
                    } else {
                        "in order"
                    },
                    if ra == rb {
                        "closing its chain"
                    } else {
                        "joining two chains"
                    }
                ),
                ..repair(if band == 0 {
                    "exact_endpoint_join"
                } else {
                    "gap_closed"
                })
            });
        }
    }
    // Unjoined ends: refuse, located, with the smallest remaining gap.
    let free: Vec<usize> = (0..2 * n).filter(|&t| partner[t] == NONE).collect();
    if !free.is_empty() {
        let mut best: Option<(f64, usize, usize)> = None;
        for (i, &a) in free.iter().enumerate() {
            for &b in &free[i + 1..] {
                let d = distance(terminus_point(open, a), terminus_point(open, b));
                if best.is_none_or(|(e, _, _)| d < e) {
                    best = Some((d, a, b));
                }
            }
        }
        let mut faces = free
            .iter()
            .map(|&t| face_at(t) as usize)
            .collect::<Vec<_>>();
        faces.sort_unstable();
        faces.dedup();
        faces.truncate(16);
        return Err(located(
            "open_section",
            match best {
                Some((d, a, b)) => format!(
                    "{} open contour end(s) remain after exact joining and gap closing up to {} mm{}; smallest remaining gap {:.6} mm between faces {} and {} at {:?} / {:?}.",
                    free.len(),
                    ctx.options.max_stitch_mm,
                    if ctx.options.repair {
                        ""
                    } else {
                        " (strict sections: no repair)"
                    },
                    d * quantum,
                    face_at(a),
                    face_at(b),
                    terminus_point(open, a),
                    terminus_point(open, b)
                ),
                None => format!(
                    "One open contour end remains after gap closing up to {} mm.",
                    ctx.options.max_stitch_mm
                ),
            },
            &mesh.object.id,
            &faces,
        ));
    }
    // Materialize each closed chain: start at its lowest polyline, forward.
    let mut visited = vec![false; n];
    let mut rings = vec![];
    for start in 0..n {
        if visited[start] {
            continue;
        }
        let mut points: Vec<Point> = vec![];
        let (mut forward_len, mut reverse_len) = (0f64, 0f64);
        let mut at = start;
        let mut forward = true;
        loop {
            visited[at] = true;
            let o = &open[at];
            if forward {
                points.extend(o.points.iter().copied());
                forward_len += o.length;
            } else {
                points.extend(o.points.iter().rev().copied());
                reverse_len += o.length;
            }
            // Leave through the tail (forward) or the head (reversed).
            let exit = if forward { 2 * at + 1 } else { 2 * at };
            let into = partner[exit] as usize;
            let next = into / 2;
            if next == start && visited[next] {
                break;
            }
            forward = into % 2 == 0;
            at = next;
            if visited[at] {
                break;
            }
        }
        dedup_ring(&mut points);
        if reverse_len > forward_len {
            points.reverse();
            repairs.push(SectionRepair {
                faces: vec![u64::from(segs[open[start].head_seg].face)],
                detail: format!(
                    "ring assembled mostly from reversed pieces ({:.4} of {:.4} mm) restored to the majority face winding",
                    reverse_len * quantum,
                    (forward_len + reverse_len) * quantum
                ),
                ..repair("ring_reoriented")
            });
        }
        rings.push(Closed {
            points,
            first_seg: open[start].head_seg,
        });
    }
    Ok(rings)
}

/// Deviation-bounded simplification of one closed ring (Douglas-Peucker
/// between two retained anchors: the lexicographic minimum vertex and the
/// vertex farthest from it). Returns the retained vertices (a subsequence of
/// the input, so still on the tick grid) and the largest distance of a removed
/// vertex from its retained chord, in ticks. A ring that would drop below
/// three vertices or change orientation is returned unchanged.
pub(crate) fn simplify_ring(points: &[Point], tolerance: f64) -> (Vec<Point>, f64) {
    let n = points.len();
    if n <= 4 || tolerance <= 0. {
        return (points.to_vec(), 0.);
    }
    let a = (0..n).min_by_key(|&i| (points[i], i)).unwrap();
    let pa = points[a];
    let b = (0..n)
        .filter(|&i| i != a)
        .max_by(|&i, &j| {
            let (di, dj) = (distance(points[i], pa), distance(points[j], pa));
            di.total_cmp(&dj).then(j.cmp(&i))
        })
        .unwrap();
    let mut keep = vec![false; n];
    keep[a] = true;
    keep[b] = true;
    let mut deviation = 0f64;
    // Spans are (from, len) in cyclic index space.
    let span = |from: usize, to: usize| (from, (to + n - from) % n);
    let mut stack = vec![span(a, b), span(b, a)];
    while let Some((from, len)) = stack.pop() {
        if len < 2 {
            continue;
        }
        let (p, q) = (points[from], points[(from + len) % n]);
        let (dx, dy) = ((q.x - p.x) as f64, (q.y - p.y) as f64);
        let chord = dx.hypot(dy);
        let mut worst = (0f64, 0usize);
        for step in 1..len {
            let v = points[(from + step) % n];
            let (vx, vy) = ((v.x - p.x) as f64, (v.y - p.y) as f64);
            let d = if chord == 0. {
                vx.hypot(vy)
            } else {
                // Distance to the segment, not the infinite line.
                let t = ((vx * dx + vy * dy) / (chord * chord)).clamp(0., 1.);
                (vx - t * dx).hypot(vy - t * dy)
            };
            if d > worst.0 {
                worst = (d, step);
            }
        }
        if worst.0 > tolerance {
            let mid = (from + worst.1) % n;
            keep[mid] = true;
            stack.push((from, worst.1));
            stack.push((mid, len - worst.1));
        } else {
            deviation = deviation.max(worst.0);
        }
    }
    let retained: Vec<Point> = (0..n).filter(|&i| keep[i]).map(|i| points[i]).collect();
    let (before, after) = (area2(points), area2(&retained));
    if retained.len() < 3 || after == 0 || (before > 0) != (after > 0) {
        return (points.to_vec(), 0.);
    }
    (retained, deviation)
}

#[cfg(test)]
mod simplify_tests {
    use super::*;
    fn p(x: i64, y: i64) -> Point {
        Point { x, y }
    }
    #[test]
    fn simplification_keeps_corners_and_bounds_the_removed_deviation() {
        // A square with near-collinear midpoints bulging 3 ticks off its
        // edges (outward on three sides, inward on the left so the
        // lexicographic minimum stays the corner (0, 0)).
        let ring = vec![
            p(0, 0),
            p(500, -3),
            p(1000, 0),
            p(1003, 500),
            p(1000, 1000),
            p(500, 1003),
            p(0, 1000),
            p(3, 500),
        ];
        let (kept, deviation) = simplify_ring(&ring, 5.);
        assert_eq!(kept, vec![p(0, 0), p(1000, 0), p(1000, 1000), p(0, 1000)]);
        assert!((deviation - 3.).abs() < 1e-9, "{deviation}");
        let (exact, none) = simplify_ring(&ring, 2.);
        assert_eq!(exact, ring);
        assert_eq!(none, 0.);
        // The lexicographic minimum is an anchor (final rings are mapped to
        // their source face through it), so an outward bulge that is itself
        // the minimum is retained even within the tolerance.
        let mut bulge = ring.clone();
        bulge[7] = p(-3, 500);
        let (kept, _) = simplify_ring(&bulge, 5.);
        assert!(kept.contains(&p(-3, 500)), "{kept:?}");
        assert_eq!(kept.len(), 5, "{kept:?}");
    }
    #[test]
    fn simplification_never_collapses_or_reverses_a_small_ring() {
        let sliver = vec![p(0, 0), p(10, 1), p(20, 0), p(10, 2), p(0, 1)];
        let (kept, deviation) = simplify_ring(&sliver, 100.);
        assert_eq!(kept, sliver);
        assert_eq!(deviation, 0.);
    }
}
