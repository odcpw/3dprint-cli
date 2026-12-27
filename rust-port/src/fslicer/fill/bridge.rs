//! Geometric, source-bound anchored bridges. No process/physical qualification.
//! A bridge is not a contact-bottom row: its circular intended section is
//! explicit, its anchors touch actual bed-rooted MODEL beads, and no pin mesh
//! or pending contact ancestry supplies material between the two anchors.
use super::*;
use crate::native_foundation as foundation;
use serde::Deserialize;
use std::collections::BTreeMap;

const BEHAVIOR: &[u8] = include_bytes!("../../../../profiles/fslicer/behavior-spec.json");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgePolicy {
    /// Explicit circular geometric candidate, not the captured non-thick flow.
    pub diameter_mm: f64,
    pub nozzle_diameter_mm: f64,
    pub spacing_mm: f64,
    pub phase_mm: f64,
    pub arc_tolerance_mm: f64,
    pub tool: u32,
    pub accuracy: AccuracyPolicy,
}
#[derive(Debug, Serialize)]
pub struct BridgeLimits {
    pub behavior_sha256: String,
    pub maximum_unsupported_span_mm: f64,
    pub minimum_anchor_width_multiples: f64,
    pub source_pointers: [&'static str; 2],
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeAnchor {
    /// Entire radius-d/2 disk about every centreline point in this interval is
    /// contained in the union of the named actual previous capsules. The length
    /// must be at least the source-bound multiple of the circular bead width.
    pub full_footprint_interval_mm: [[f64; 2]; 2],
    /// Facing end of actual prior capsule support on the centreline. Integer
    /// square-root bounds round inward. This does not establish full-footprint
    /// anchoring; that independent proof uses the interior-rectangle union or
    /// one inward eroded actual diagonal capsule.
    pub facing_contact_mm: [f64; 2],
    pub supporting_paths: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeWitness {
    pub path_id: String,
    pub anchors: [BridgeAnchor; 2],
    /// Complete centreline interval between the facing support components;
    /// intervening islands do not shorten this bound into separate small spans.
    pub unsupported_interval_mm: [[f64; 2]; 2],
    pub unsupported_span_mm: f64,
    pub previous_top_z_mm: f64,
    pub bead_bottom_z_mm: f64,
}
/// A fully prior-supported circular seam bead. This is not an anchored bridge
/// span and must never be counted among BridgeResult.paths/witnesses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SupportedJunction {
    pub path_id: String,
    pub source_edge_mm: [[f64; 2]; 2],
    pub full_footprint_interval_mm: [[f64; 2]; 2],
    pub supporting_paths: Vec<String>,
    pub previous_top_z_mm: f64,
    pub bead_bottom_z_mm: f64,
}
#[derive(Debug, Serialize)]
pub struct BridgeUnsupported {
    pub code: &'static str,
    pub row_mm: [[f64; 2]; 2],
    pub span_mm: Option<f64>,
}
#[derive(Debug, Serialize)]
pub struct BridgeAttempt {
    pub axis: Axis,
    pub accepted_rows: usize,
    pub accepted_length_mm: f64,
    /// Length of clipped rows not generated, including located refusals. This
    /// is a candidate direction score, not a swept coverage or area claim.
    pub uncovered_row_length_mm: f64,
    pub minimum_anchor_length_mm: f64,
    pub largest_unsupported_span_mm: f64,
    pub unsupported: Vec<BridgeUnsupported>,
}
#[derive(Debug, Serialize)]
pub struct BridgeResult {
    pub sha256: String,
    pub implementation_sha256: String,
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub previous_deposition_sha256: String,
    pub foundation_sha256: String,
    pub source_sha256: String,
    pub section_sha256: String,
    pub object_id: String,
    pub layer_index: u32,
    pub policy: BridgePolicy,
    pub limits: BridgeLimits,
    pub target: PolygonSet,
    pub selected_axis: Axis,
    pub attempts: Vec<BridgeAttempt>,
    pub paths: Vec<d::NativePath>,
    pub witnesses: Vec<BridgeWitness>,
    /// Fully supported seam beads, separate from unsupported-span rows.
    pub junction_paths: Vec<d::NativePath>,
    pub junction_certificates: Vec<SupportedJunction>,
    pub junction_unsupported: Vec<BridgeUnsupported>,
    /// Prior report edges PLUS each used anchor-before-bridge prerequisite.
    pub dependencies: Vec<d::Dependency>,
    pub coverage: PolygonSet,
    /// Actual J0-only sweep, separate from unsupported-span row coverage.
    pub junction_coverage: PolygonSet,
    /// Explicit internal row/junction double-deposition footprint.
    pub junction_overlap: PolygonSet,
    pub junction_overlap_area_mm2: f64,
    pub junction_overlap_area_height_proxy_mm3: f64,
    pub unfilled: PolygonSet,
    pub excess: PolygonSet,
    pub topology: Vec<StageTopology>,
    pub desired_volume_mm3: f64,
    /// Area * stratum height is a nominal footprint proxy, NOT line volume.
    pub nominal_coverage_area_height_proxy_mm3: f64,
    pub centerline_error_bound_mm: f64,
    pub process_assumptions: &'static str,
    pub process_pending: bool,
}

/// Only independently regenerated evidence escapes bridge recipe replay.
/// Row witnesses and fully supported junction certificates remain distinct.
#[derive(Debug)]
pub(crate) struct ReplayedBridgeFoundations {
    pub row_witnesses: BTreeMap<String, BridgeWitness>,
    pub junction_certificates: BTreeMap<String, SupportedJunction>,
    /// One compact owner for each exact regenerated circular path.
    pub bridge_recipe_origins: BTreeMap<String, foundation::BridgeRecipeOrigin>,
    pub dependencies: Vec<d::Dependency>,
}

/// Recipe retained by a foundation report, not a caller-supplied eligibility
/// flag. Replaying it rebuilds actual prior native intent and both anchor proofs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeFoundation {
    pub previous_path_ids: Vec<String>,
    pub previous_dependencies: Vec<d::Dependency>,
    pub previous_purposes: Option<d::NativePurposeBinding>,
    pub previous_foundation_selection: Vec<String>,
    pub previous_deposition_sha256: String,
    pub previous_foundation_sha256: String,
    pub object_id: String,
    pub layer_index: u32,
    pub target: PolygonSet,
    pub policy: BridgePolicy,
    pub generation_sha256: String,
}
impl BridgeFoundation {
    pub fn new(
        previous: &d::DepositionPlan,
        report: &foundation::FoundationReport,
        generated: &BridgeResult,
        limits: &d::Limits,
        b: &mut WorkBudget,
    ) -> p::Result<Self> {
        b.charge(0, previous.paths.len() as u64 + 1)?;
        if previous.auxiliary.is_some()
            || previous
                .paths
                .values()
                .any(|p| p.role == d::ExtrusionRole::Bridge)
        {
            return Err(p::error(
                "bridge_prior_scope",
                "This bridge recipe requires original nonauxiliary, nonbridge predecessor intent",
            ));
        }
        verify_bridges(previous, report, generated, limits, b)?;
        b.metadata(&(
            &previous.paths,
            &previous.dependencies,
            &previous.purposes,
            &report.models,
            generated,
        ))?;
        Ok(Self {
            previous_path_ids: previous.paths.keys().cloned().collect(),
            previous_dependencies: previous.dependencies.clone(),
            previous_purposes: previous.purposes.clone(),
            previous_foundation_selection: report
                .models
                .iter()
                .map(|m| m.path_id.clone())
                .collect(),
            previous_deposition_sha256: previous.sha256.clone(),
            previous_foundation_sha256: report.sha256.clone(),
            object_id: generated.object_id.clone(),
            layer_index: generated.layer_index,
            target: generated.target.clone(),
            policy: generated.policy.clone(),
            generation_sha256: generated.sha256.clone(),
        })
    }
}

/// Called only after current FS02 intent validation. Every selected previous
/// path is cloned from that same intent; there is no embedded alternative path
/// geometry, material, artificial root or recursively trusted foundation.
pub(crate) fn replay_bridge_foundations(
    plan: &d::DepositionPlan,
    bindings: &[BridgeFoundation],
    limits: &d::Limits,
    b: &mut WorkBudget,
) -> p::Result<ReplayedBridgeFoundations> {
    let mut witnesses = BTreeMap::new();
    let mut junctions = BTreeMap::new();
    let mut origins = BTreeMap::new();
    let mut dependencies = Vec::new();
    for (recipe_index, binding) in bindings.iter().enumerate() {
        b.checkpoint()?;
        let generated = b.temporary(|b| {
            b.charge(0, binding.previous_path_ids.len() as u64 + 1)?;
            if binding.previous_path_ids.is_empty()
                || binding.previous_path_ids.windows(2).any(|s| s[0] >= s[1])
            {
                return Err(p::error(
                    "bridge_provenance",
                    "Previous paths must be nonempty, unique and sorted",
                ));
            }
            b.metadata(&(
                &plan.manufacturing,
                &plan.features,
                &plan.objects,
                &binding.previous_dependencies,
                &binding.previous_purposes,
            ))?;
            let mut paths = BTreeMap::new();
            for id in &binding.previous_path_ids {
                b.charge(
                    512 + id.len() as u64,
                    16 * (plan.paths.len().max(1).ilog2() as u64 + 1),
                )?;
                let path = plan
                    .paths
                    .get(id)
                    .ok_or_else(|| p::error("bridge_provenance", "Missing actual prior path"))?;
                if path.role == d::ExtrusionRole::Bridge || path.role == d::ExtrusionRole::Auxiliary
                {
                    return Err(p::error(
                        "bridge_prior_scope",
                        "Bridge/auxiliary cannot recursively supply a bed-rooted bridge recipe",
                    ));
                }
                b.metadata(path)?;
                paths.insert(id.clone(), path.clone());
            }
            let source_ids = plan
                .manufacturing
                .single()
                .map_err(|e| p::error(&e.code, e.message))?
                .candidate()
                .objects();
            b.charge(0, plan.objects.len() as u64 * (source_ids.len() as u64 + 1))?;
            let mut previous = d::DepositionPlan {
                schema: "3dp/deposition-plan/1".into(),
                sha256: String::new(),
                manufacturing_request_sha256: plan.manufacturing_request_sha256.clone(),
                manufacturing: plan.manufacturing.clone(),
                plate_bindings: None,
                objects: plan
                    .objects
                    .iter()
                    .filter(|o| source_ids.iter().any(|s| s.id == o.id))
                    .cloned()
                    .collect(),
                features: plan.features.clone(),
                paths,
                dependencies: binding.previous_dependencies.clone(),
                auxiliary: None,
                purposes: binding.previous_purposes.clone(),
            };
            previous.sha256 = b.temporary(|b| {
                b.canonical_json_scratch(&previous)?;
                b.charge(128, 1)?;
                let h = previous
                    .content_hash()
                    .map_err(|e| p::error(&e.code, e.message))?;
                let retained = h.capacity() as u64;
                Ok((h, retained))
            })?;
            if previous.sha256 != binding.previous_deposition_sha256 {
                return Err(p::error(
                    "bridge_provenance",
                    "Current prior path/material/dependencies differ from bridge recipe",
                ));
            }
            let report = foundation::classify(
                &previous,
                &binding.previous_foundation_selection,
                &binding.policy.accuracy,
                limits,
                b,
            )?;
            if report.sha256 != binding.previous_foundation_sha256 {
                return Err(p::error(
                    "bridge_provenance",
                    "Replayed previous foundation differs",
                ));
            }
            // The report was derived immediately above from these exact paths.
            // Do not revalidate it or open a fresh source allowance.
            let generated = generate_bridges_from_verified_foundation(
                &previous,
                &report,
                &binding.object_id,
                binding.layer_index,
                &binding.target,
                &binding.policy,
                b,
            )?;
            if generated.paths.is_empty() || generated.sha256 != binding.generation_sha256 {
                return Err(p::error(
                    "bridge_provenance",
                    "Bridge generation differs or supplies no paths",
                ));
            }
            for path in &generated.paths {
                b.charge(0, 16 * (plan.paths.len().max(1).ilog2() as u64 + 1))?;
                if plan.paths.get(&path.id) != Some(path) {
                    return Err(p::error(
                        "bridge_provenance",
                        "Current bridge geometry/material/volume differs from regenerated path",
                    ));
                }
            }
            if generated.junction_paths.len() != generated.junction_certificates.len() {
                return Err(p::error(
                    "bridge_provenance",
                    "Junction certificates differ from paths",
                ));
            }
            for (path, certificate) in generated
                .junction_paths
                .iter()
                .zip(&generated.junction_certificates)
            {
                b.charge(0, 16 * (plan.paths.len().max(1).ilog2() as u64 + 1))?;
                if certificate.path_id != path.id || plan.paths.get(&path.id) != Some(path) {
                    return Err(p::error(
                        "bridge_provenance",
                        "Current supported junction differs from regenerated path",
                    ));
                }
            }
            // Only actual anchor witnesses and edges escape this replay. Their
            // exact Vec/String capacities are retained; meshes, sections, prior
            // report and all unused regenerated nominal coverage die here.
            let (w, j, edges) = (
                generated.witnesses,
                generated.junction_certificates,
                generated.dependencies,
            );
            let retained = w.capacity() as u64 * std::mem::size_of::<BridgeWitness>() as u64
                + w.iter()
                    .map(|w| {
                        w.path_id.capacity() as u64
                            + w.anchors
                                .iter()
                                .map(|a| {
                                    a.supporting_paths.capacity() as u64
                                        * std::mem::size_of::<String>() as u64
                                        + a.supporting_paths
                                            .iter()
                                            .map(|s| s.capacity() as u64)
                                            .sum::<u64>()
                                })
                                .sum::<u64>()
                    })
                    .sum::<u64>()
                + edges.capacity() as u64 * std::mem::size_of::<d::Dependency>() as u64
                + edges
                    .iter()
                    .map(|e| {
                        (e.before.capacity() + e.after.capacity() + e.reason.capacity()) as u64
                    })
                    .sum::<u64>()
                + j.capacity() as u64 * std::mem::size_of::<SupportedJunction>() as u64
                + j.iter()
                    .map(|c| {
                        c.path_id.capacity() as u64
                            + c.supporting_paths.capacity() as u64
                                * std::mem::size_of::<String>() as u64
                            + c.supporting_paths
                                .iter()
                                .map(|s| s.capacity() as u64)
                                .sum::<u64>()
                    })
                    .sum::<u64>();
            Ok(((w, j, edges), retained))
        })?;
        for witness in generated.0 {
            let entry = 512u64
                .checked_add(witness.path_id.len() as u64)
                .ok_or_else(|| p::error("resource_budget", "Bridge origin storage overflow"))?;
            b.charge(entry, 16 * (witnesses.len().max(1).ilog2() as u64 + 1))?;
            b.charge(entry, 16 * (origins.len().max(1).ilog2() as u64 + 1))?;
            let origin_id = witness.path_id.clone();
            if witnesses.insert(witness.path_id.clone(), witness).is_some() {
                return Err(p::error(
                    "bridge_provenance",
                    "Bridge path has multiple generation bindings",
                ));
            }
            if origins
                .insert(
                    origin_id,
                    foundation::BridgeRecipeOrigin {
                        recipe_index,
                        seed_kind: foundation::CircularSeedKind::AnchoredRow,
                    },
                )
                .is_some()
            {
                return Err(p::error(
                    "bridge_provenance",
                    "Circular path has multiple recipe owners",
                ));
            }
        }
        for junction in generated.1 {
            let entry = 512u64
                .checked_add(junction.path_id.len() as u64)
                .ok_or_else(|| p::error("resource_budget", "Bridge origin storage overflow"))?;
            b.charge(entry, 16 * (junctions.len().max(1).ilog2() as u64 + 1))?;
            b.charge(entry, 16 * (origins.len().max(1).ilog2() as u64 + 1))?;
            let origin_id = junction.path_id.clone();
            if junctions
                .insert(junction.path_id.clone(), junction)
                .is_some()
            {
                return Err(p::error(
                    "bridge_provenance",
                    "Junction has multiple generation bindings",
                ));
            }
            if origins
                .insert(
                    origin_id,
                    foundation::BridgeRecipeOrigin {
                        recipe_index,
                        seed_kind: foundation::CircularSeedKind::SupportedJunction,
                    },
                )
                .is_some()
            {
                return Err(p::error(
                    "bridge_provenance",
                    "Circular path has multiple recipe owners",
                ));
            }
        }
        for edge in generated.2 {
            grow(&mut dependencies, b)?;
            dependencies.push(edge);
        }
    }
    Ok(ReplayedBridgeFoundations {
        row_witnesses: witnesses,
        junction_certificates: junctions,
        bridge_recipe_origins: origins,
        dependencies,
    })
}


fn limits(b: &mut WorkBudget) -> p::Result<BridgeLimits> {
    b.temporary(|b| {
        b.charge(BEHAVIOR.len() as u64 * 128 + 1024, 1)?;
        let v: serde_json::Value = serde_json::from_slice(BEHAVIOR)
            .map_err(|e| p::error("behavior_spec", e.to_string()))?;
        let pointers = [
            "/initial_geometric_policy/bridge_max_unsupported_span_mm",
            "/initial_geometric_policy/bridge_anchor_min_width_multiples",
        ];
        let number = |key| {
            v.pointer(key)
                .and_then(serde_json::Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.)
                .ok_or_else(|| p::error("behavior_spec", "Missing positive bridge limit"))
        };
        let result = BridgeLimits {
            behavior_sha256: crate::evidence::digest_bytes(BEHAVIOR),
            maximum_unsupported_span_mm: number(pointers[0])?,
            minimum_anchor_width_multiples: number(pointers[1])?,
            source_pointers: pointers,
        };
        Ok((result, 64))
    })
}
/// Representation-only grid check, never move a previous deposited point.
fn exact_tick(value: f64, q: &Quantizer) -> p::Result<Option<i64>> {
    let t = q.tick(value)?;
    Ok(
        ((value - q.mm(t)).abs() <= 4. * f64::EPSILON * value.abs().max(q.mm(t).abs()).max(1.))
            .then_some(t),
    )
}
/// Largest represented width no greater than an actual deposited bead width.
/// Fill can derive a continuous flow width even though path coordinates are
/// grid points. Rounding that width outward would invent anchor material;
/// requiring an exact width silently discards those real bed-rooted rows.
fn inward_width_tick(value: f64, q: &Quantizer) -> p::Result<Option<i64>> {
    let nearest = q.tick(value)?;
    let inside = if q.mm(nearest) > value {
        nearest - 1
    } else {
        nearest
    };
    Ok((inside > 0).then_some(inside))
}
/// The source-boundary guard is a lower bound, so nearest-grid rounding could
/// admit a footprint closer than the caller's declared accuracy permits.
fn outward_guard_tick(value: f64, q: &Quantizer) -> p::Result<i64> {
    let nearest = q.tick(value)?;
    if q.mm(nearest) < value {
        nearest
            .checked_add(1)
            .ok_or_else(|| p::error("coordinate_range", "Guard tick overflow"))
    } else {
        Ok(nearest)
    }
}
fn within_guarded_source(
    source: [[i64; 2]; 2],
    along: usize,
    across: usize,
    start: i64,
    end: i64,
    row: i64,
    radius: i64,
    guard: i64,
) -> bool {
    start < end
        && row - radius >= source[0][across] + guard
        && row + radius <= source[1][across] - guard
        && start - radius >= source[0][along] + guard
        && end + radius <= source[1][along] - guard
}
fn uv(axis: Axis, point: p::Point) -> (i64, i64) {
    match axis {
        Axis::X => (point.x, point.y),
        Axis::Y => (point.y, point.x),
    }
}
fn xy(axis: Axis, u2: i64, v: i64, q: &Quantizer) -> [f64; 2] {
    let u = q.mm(u2) / 2.;
    let v = q.mm(v);
    match axis {
        Axis::X => [u, v],
        Axis::Y => [v, u],
    }
}
#[derive(Debug, Clone, Copy)]
struct Interval<'a> {
    lo: i64,
    hi: i64,
    path: &'a str,
}

/// A rectangle INSIDE an actual axial bead capsule, in integer half-ticks.
/// Endcaps are not enlarged into boxes. A box is usable only after its complete
/// source path has a real bed-rooted model ancestry at the exact previous top.
#[derive(Clone, Copy)]
struct CoreBox<'a> {
    lo: [i64; 2],
    hi: [i64; 2],
    path: &'a str,
}
/// Four rectangles certainly inside a diagonal segment's actual circular
/// width: two strips following the segment's coordinate projections and one
/// square inside each round end cap. At every U in the horizontal strip,
/// the segment has that U and its V lies between the two endpoint V values;
/// the strip's common V range is within radius of that point. The vertical
/// strip is symmetric. Each cap square has half-side floor(radius/sqrt(2)).
/// Invalid/empty strips are ignored by the caller. Coordinates are half-ticks.
/// `intervals` supplies endpoints through `exact_tick` and a positive width
/// through `inward_width_tick`; `Quantizer::new` limits each to 1e9 ticks.
/// Thus every 2*coordinate +/- width is within 3e9 (i64) and width² is at
/// most 1e18 (u128). The caller charges 128 work for this bounded square root.
fn diagonal_core_boxes<'a>(
    u0: i64,
    v0: i64,
    u1: i64,
    v1: i64,
    width: i64,
    path: &'a str,
) -> [CoreBox<'a>; 4] {
    let (umin, umax) = (u0.min(u1), u0.max(u1));
    let (vmin, vmax) = (v0.min(v1), v0.max(v1));
    let square = ((width as u128 * width as u128) / 2).isqrt() as i64;
    [
        CoreBox {
            lo: [2 * umin, 2 * vmax - width],
            hi: [2 * umax, 2 * vmin + width],
            path,
        },
        CoreBox {
            lo: [2 * umax - width, 2 * vmin],
            hi: [2 * umin + width, 2 * vmax],
            path,
        },
        CoreBox {
            lo: [2 * u0 - square, 2 * v0 - square],
            hi: [2 * u0 + square, 2 * v0 + square],
            path,
        },
        CoreBox {
            lo: [2 * u1 - square, 2 * v1 - square],
            hi: [2 * u1 + square, 2 * v1 + square],
            path,
        },
    ]
}
fn merge_ranges(mut ranges: Vec<[i64; 2]>, b: &mut WorkBudget) -> p::Result<Vec<[i64; 2]>> {
    b.charge(
        0,
        ranges.len() as u64 * (ranges.len().max(1).ilog2() as u64 + 1),
    )?;
    ranges.sort_unstable();
    let mut n = 0;
    for i in 0..ranges.len() {
        if n != 0 && ranges[i][0] <= ranges[n - 1][1] {
            ranges[n - 1][1] = ranges[n - 1][1].max(ranges[i][1]);
        } else {
            ranges[n] = ranges[i];
            n += 1;
        }
    }
    ranges.truncate(n);
    Ok(ranges)
}

/// Intersect the rectangle union's horizontal intervals over EVERY y cell in
/// [row-r,row+r]. Subtract r on both X ends afterward. The resulting square
/// corridor contains the entire radius-r disk, including transitions between
/// prior beads: unlike erosion of individual capsules, this proves support
/// jointly supplied by adjacent actual rows. Cell cuts are exact source bounds.
fn core_intervals<'a>(
    boxes: &[CoreBox<'a>],
    row: i64,
    diameter: i64,
    b: &mut WorkBudget,
) -> p::Result<(Vec<Interval<'a>>, Vec<Interval<'a>>)> {
    let (y0, y1) = (2 * row - diameter, 2 * row + diameter);
    let count = boxes
        .len()
        .checked_mul(2)
        .and_then(|n| n.checked_add(2))
        .ok_or_else(|| p::error("resource_budget", "Anchor subdivision count overflow"))?;
    reserve::<i64>(count, b)?;
    let mut cuts = Vec::with_capacity(count);
    cuts.extend([y0, y1]);
    let mut raw = Vec::new();
    for c in boxes {
        b.charge(0, 1)?;
        if c.lo[1] <= 2 * row && 2 * row <= c.hi[1] {
            grow(&mut raw, b)?;
            raw.push(Interval {
                lo: c.lo[0],
                hi: c.hi[0],
                path: c.path,
            });
        }
        for y in [c.lo[1], c.hi[1]] {
            if y0 < y && y < y1 {
                cuts.push(y);
            }
        }
    }
    b.charge(
        0,
        cuts.len() as u64 * (cuts.len().max(1).ilog2() as u64 + 1),
    )?;
    cuts.sort_unstable();
    cuts.dedup();
    let mut common: Option<Vec<[i64; 2]>> = None;
    for cut in cuts.windows(2) {
        let mut spans = Vec::new();
        for c in boxes {
            b.charge(0, 1)?;
            if c.lo[1] <= cut[0] && cut[1] <= c.hi[1] {
                grow(&mut spans, b)?;
                spans.push([c.lo[0], c.hi[0]]);
            }
        }
        let spans = merge_ranges(spans, b)?;
        common = Some(if let Some(old) = common {
            let (mut i, mut j) = (0, 0);
            let mut next = Vec::new();
            while i < old.len() && j < spans.len() {
                b.charge(0, 1)?;
                let lo = old[i][0].max(spans[j][0]);
                let hi = old[i][1].min(spans[j][1]);
                if lo < hi {
                    grow(&mut next, b)?;
                    next.push([lo, hi]);
                }
                if old[i][1] < spans[j][1] {
                    i += 1;
                } else {
                    j += 1;
                }
            }
            next
        } else {
            spans
        });
        if common.as_ref().is_some_and(Vec::is_empty) {
            break;
        }
    }
    let mut full = Vec::new();
    for [lo, hi] in common.unwrap_or_default() {
        let (a, z) = (lo + diameter, hi - diameter);
        if a > z {
            continue;
        }
        for c in boxes {
            b.charge(0, 1)?;
            if c.lo[0] < hi && lo < c.hi[0] && c.lo[1] < y1 && y0 < c.hi[1] {
                grow(&mut full, b)?;
                // Every listed contributor is actual material used by the
                // union proof; dependencies conservatively retain all of them.
                full.push(Interval {
                    lo: a,
                    hi: z,
                    path: c.path,
                });
            }
        }
    }
    for list in [&mut full, &mut raw] {
        b.charge(
            0,
            list.len() as u64 * (list.len().max(1).ilog2() as u64 + 1),
        )?;
        list.sort_unstable_by(|a, z| (a.lo, a.hi, a.path).cmp(&(z.lo, z.hi, z.path)));
    }
    Ok((full, raw))
}

/// Exact inward integer bound on an axial capsule's intersection with a row,
/// in half-ticks. Caps affect the unsupported centreline span only; they never
/// supply the separate full-footprint anchor proof through an inflated box.
fn capsule_row<'a>(
    u0: i64,
    v0: i64,
    u1: i64,
    v1: i64,
    width: i64,
    row: i64,
    path: &'a str,
    b: &mut WorkBudget,
) -> p::Result<Option<Interval<'a>>> {
    b.charge(0, 128)?; // fixed-size integer square root, at most 128 input bits
    let y = 2 * row;
    let (lo, hi, dy) = if v0 == v1 && u0 != u1 {
        (2 * u0.min(u1), 2 * u0.max(u1), (y - 2 * v0).abs())
    } else if u0 == u1 && v0 != v1 {
        let y0 = 2 * v0.min(v1);
        let y1 = 2 * v0.max(v1);
        (
            2 * u0,
            2 * u0,
            if y < y0 {
                y0 - y
            } else if y > y1 {
                y - y1
            } else {
                0
            },
        )
    } else {
        return Ok(None);
    };
    if dy > width {
        return Ok(None);
    }
    let square = (width as i128).pow(2) - (dy as i128).pow(2);
    let radial = (square as u128).isqrt() as i64;
    Ok(Some(Interval {
        lo: lo - radial,
        hi: hi + radial,
        path,
    }))
}

/// Exact represented row intersection with ONE actual diagonal capsule.
/// Coordinates and radius are integer half-ticks. Convexity makes the admitted
/// integer X positions an interval. A centreline crossing has an integer seed
/// within radius >= 1; for zero radius only an exact grid crossing qualifies.
/// Outside the endpoint Y range the nearest endpoint is the only possible cap
/// seed. Every returned endpoint passes the exact dot/cross or cap predicate.
fn diagonal_capsule_row<'a>(
    u0: i64,
    v0: i64,
    u1: i64,
    v1: i64,
    radius: i64,
    row: i64,
    path: &'a str,
    b: &mut WorkBudget,
) -> p::Result<Option<Interval<'a>>> {
    if radius < 0 {
        return Ok(None);
    }
    // Quantizer bounds endpoints to +/- 1e9 ticks and radius to <= 1e9
    // half-ticks. The search spans <= 6e9 half-ticks: at most 33 predicate
    // steps per side plus two seeds. Charge that fixed upper bound up front.
    b.charge(0, 68)?;
    let (ax, ay, zx, zy, y, r) = (
        2 * u0 as i128,
        2 * v0 as i128,
        2 * u1 as i128,
        2 * v1 as i128,
        2 * row as i128,
        radius as i128,
    );
    let (dx, dy) = (zx - ax, zy - ay);
    let len2 = (dx * dx + dy * dy) as u128;
    if len2 == 0 || dy == 0 {
        return Err(p::error("bridge_anchor_proof", "Expected a nonzero diagonal segment"));
    }
    let r2 = (r * r) as u128;
    let rhs = r2.checked_mul(len2).ok_or_else(|| {
        p::error("coordinate_range", "Diagonal capsule predicate bound overflow")
    })?;
    let inside = |x: i128| -> bool {
        let (vx, vy) = (x - ax, y - ay);
        let dot = vx * dx + vy * dy;
        if dot <= 0 {
            return (vx * vx + vy * vy) as u128 <= r2;
        }
        if dot >= len2 as i128 {
            let (ex, ey) = (x - zx, y - zy);
            return (ex * ex + ey * ey) as u128 <= r2;
        }
        let cross = vx * dy - vy * dx;
        // An overflowing square is necessarily greater than the finite RHS.
        cross.unsigned_abs().checked_mul(cross.unsigned_abs()).is_some_and(|v| v <= rhs)
    };
    let (seed0, seed1) = if y <= ay.min(zy) {
        let x = if ay < zy { ax } else { zx };
        (x, x)
    } else if y >= ay.max(zy) {
        let x = if ay > zy { ax } else { zx };
        (x, x)
    } else {
        let (low_x, low_y, high_x, high_y) = if ay < zy {
            (ax, ay, zx, zy)
        } else {
            (zx, zy, ax, ay)
        };
        let numerator = (high_x - low_x) * (y - low_y);
        let span = high_y - low_y;
        let floor = low_x + numerator.div_euclid(span);
        (floor, floor + i128::from(numerator.rem_euclid(span) != 0))
    };
    let seed = if inside(seed0) {
        seed0
    } else if seed1 != seed0 && inside(seed1) {
        seed1
    } else {
        return Ok(None);
    };
    let (mut left, mut right) = (ax.min(zx) - r, ax.max(zx) + r);
    let (mut left_hi, mut right_lo) = (seed, seed);
    while left < left_hi {
        let mid = left + (left_hi - left) / 2;
        if inside(mid) {
            left_hi = mid;
        } else {
            left = mid + 1;
        }
    }
    while right_lo < right {
        let mid = right_lo + (right - right_lo + 1) / 2;
        if inside(mid) {
            right_lo = mid;
        } else {
            right = mid - 1;
        }
    }
    Ok(Some(Interval {
        lo: i64::try_from(left).map_err(|_| p::error("coordinate_range", "Capsule interval overflow"))?,
        hi: i64::try_from(right).map_err(|_| p::error("coordinate_range", "Capsule interval overflow"))?,
        path,
    }))
}

fn intervals<'a>(
    previous: &'a d::DepositionPlan,
    report: &'a foundation::FoundationReport,
    object: &str,
    axis: Axis,
    row: i64,
    bottom: i64,
    diameter: i64,
    q: &Quantizer,
    b: &mut WorkBudget,
) -> p::Result<(Vec<Interval<'a>>, Vec<Interval<'a>>)> {
    let mut boxes = Vec::new();
    let mut raw_capsules = Vec::new();
    let mut individual_full = Vec::new();
    for root in &report.model_roots {
        b.charge(0, 1)?;
        if root.object_id != object
            || !matches!(
                root.root,
                foundation::ModelRoot::BedPlane
                    | foundation::ModelRoot::PriorModelDeposition { .. }
            )
        {
            continue;
        }
        let path = previous
            .paths
            .get(&root.path_id)
            .ok_or_else(|| p::error("bridge_foundation_identity", "Root path absent"))?;
        if path.role != d::ExtrusionRole::Model
            || !matches!(path.bead.cross_section, d::CrossSection::RoundedRectangle)
            || exact_tick(path.stratum.top_z_mm, q)? != Some(bottom)
        {
            continue;
        }
        let Some(width) = inward_width_tick(path.bead.width_mm, q)? else {
            continue;
        };
        for pair in path.points.windows(2) {
            b.charge(0, 1)?;
            let mut pts = [p::Point { x: 0, y: 0 }; 2];
            let mut grid = true;
            for i in 0..2 {
                let (Some(x), Some(y)) =
                    (exact_tick(pair[i].0[0], q)?, exact_tick(pair[i].0[1], q)?)
                else {
                    grid = false;
                    break;
                };
                pts[i] = p::Point { x, y };
            }
            if !grid {
                continue;
            }
            let (u0, v0) = uv(axis, pts[0]);
            let (u1, v1) = uv(axis, pts[1]);
            if u0 != u1 && v0 != v1 {
                if let Some(interval) =
                    diagonal_capsule_row(u0, v0, u1, v1, width, row, &path.id, b)?
                {
                    grow(&mut raw_capsules, b)?;
                    raw_capsules.push(interval);
                }
                if width >= diameter {
                    if let Some(interval) = diagonal_capsule_row(
                        u0, v0, u1, v1, width - diameter, row, &path.id, b,
                    )? {
                        grow(&mut individual_full, b)?;
                        individual_full.push(interval);
                    }
                }
                b.charge(0, 128)?; // one bounded integer square root in the boxes
                for core in diagonal_core_boxes(u0, v0, u1, v1, width, &path.id) {
                    if core.lo[0] > core.hi[0]
                        || core.lo[1] > core.hi[1]
                        || core.hi[1] < 2 * row - diameter
                        || core.lo[1] > 2 * row + diameter
                    {
                        continue;
                    }
                    grow(&mut boxes, b)?;
                    boxes.push(core);
                }
                continue;
            }
            if let Some(interval) = capsule_row(u0, v0, u1, v1, width, row, &path.id, b)? {
                grow(&mut raw_capsules, b)?;
                raw_capsules.push(interval);
            }
            let (lo, hi) = if v0 == v1 && u0 != u1 {
                (
                    [2 * u0.min(u1), 2 * v0 - width],
                    [2 * u0.max(u1), 2 * v0 + width],
                )
            } else if u0 == u1 && v0 != v1 {
                (
                    [2 * u0 - width, 2 * v0.min(v1)],
                    [2 * u0 + width, 2 * v0.max(v1)],
                )
            } else {
                continue;
            };
            if hi[1] < 2 * row - diameter || lo[1] > 2 * row + diameter {
                continue;
            }
            grow(&mut boxes, b)?;
            boxes.push(CoreBox {
                lo,
                hi,
                path: &path.id,
            });
        }
    }
    let (mut full, core_raw) = core_intervals(&boxes, row, diameter, b)?;
    for interval in individual_full {
        grow(&mut full, b)?;
        full.push(interval);
    }
    // The rectangle union retains its joint proof. Individual diagonal
    // eroded capsules add support that those four inscribed boxes miss.
    // Contributing boxes also give conservative same-row raw contact.
    for interval in core_raw {
        grow(&mut raw_capsules, b)?;
        raw_capsules.push(interval);
    }
    for list in [&mut full, &mut raw_capsules] {
        b.charge(0, list.len() as u64 * (list.len().max(1).ilog2() as u64 + 1))?;
        list.sort_unstable_by(|a, z| (a.lo, a.hi, a.path).cmp(&(z.lo, z.hi, z.path)));
    }
    Ok((full, raw_capsules))
}
fn component<'a>(
    list: &[Interval<'a>],
    point: i64,
    b: &mut WorkBudget,
) -> p::Result<Option<(i64, i64, Vec<&'a str>)>> {
    let mut i = 0;
    while i < list.len() {
        let lo = list[i].lo;
        let mut hi = list[i].hi;
        let first = i;
        i += 1;
        while i < list.len() && list[i].lo <= hi {
            b.charge(0, 1)?;
            hi = hi.max(list[i].hi);
            i += 1;
        }
        b.charge(0, 1)?;
        if lo <= point && point <= hi {
            reserve::<&str>(i - first, b)?;
            let mut paths = Vec::with_capacity(i - first);
            for v in &list[first..i] {
                b.charge(0, 1)?;
                paths.push(v.path);
            }
            b.charge(
                0,
                paths.len() as u64 * (paths.len().max(1).ilog2() as u64 + 1),
            )?;
            paths.sort_unstable();
            paths.dedup();
            return Ok(Some((lo, hi, paths)));
        }
    }
    Ok(None)
}
fn strings(ids: &[&str], b: &mut WorkBudget) -> p::Result<Vec<String>> {
    reserve::<String>(ids.len(), b)?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        b.charge(id.len() as u64, 1)?;
        out.push((*id).into());
    }
    Ok(out)
}
fn blocked_feature(
    previous: &d::DepositionPlan,
    object: &str,
    a: [f64; 2],
    z: [f64; 2],
    bottom: f64,
    top: f64,
    radius: f64,
    b: &mut WorkBudget,
) -> p::Result<Option<&'static str>> {
    for f in previous
        .features
        .features
        .iter()
        .filter(|f| f.object_id == object)
    {
        b.charge(0, 1)?;
        let contact = previous
            .manufacturing
            .single()
            .map_err(|e| p::error(&e.code, e.message))?
            .candidate()
            .objects()
            .iter()
            .any(|o| o.pin_contacts.iter().any(|c| c.model_feature == f.id));
        let empty = matches!(&f.rule,d::CoverageRule::Empty{forbidden_roles}
            if forbidden_roles.contains(&d::ObjectRole::FinishedModel));
        if !contact && !empty {
            continue;
        }
        // Conservative swept AABB rejection only: may leave a row unresolved,
        // never claims an overlap is safe. All paths here are axial segments.
        if top >= f.bounds.min.0[2]
            && bottom <= f.bounds.max.0[2]
            && (0..2).all(|k| {
                a[k].min(z[k]) - radius <= f.bounds.max.0[k]
                    && a[k].max(z[k]) + radius >= f.bounds.min.0[k]
            })
        {
            return Ok(Some(if contact {
                "contact_region_requires_distinct_process"
            } else {
                "protected_opening"
            }));
        }
    }
    Ok(None)
}
struct Candidate {
    attempt: BridgeAttempt,
    paths: Vec<d::NativePath>,
    witnesses: Vec<BridgeWitness>,
    edges: Vec<d::Dependency>,
}
struct Junctions {
    paths: Vec<d::NativePath>,
    certificates: Vec<SupportedJunction>,
    unsupported: Vec<BridgeUnsupported>,
    edges: Vec<d::Dependency>,
}

/// A bounded rectangular subclass of the internal-edge construction. The
/// source and target must both be exact single rectangles; holes, partial
/// edges and oblique contours produce no junction. Quality remains decisive
/// for those unhandled shapes. The candidate rows keep their original guarded
/// centre domain; only a fully rooted seam line may touch an internal target
/// ownership boundary. Its complete sweep must still pass bridge_excess.
fn supported_junctions(
    previous: &d::DepositionPlan,
    report: &foundation::FoundationReport,
    s: &LayerSection,
    target: &PolygonSet,
    center: &PolygonSet,
    policy: &BridgePolicy,
    namespace: &str,
    selected: &Candidate,
    b: &mut WorkBudget,
) -> p::Result<Junctions> {
    let mut out = Junctions {
        paths: vec![],
        certificates: vec![],
        unsupported: vec![],
        edges: vec![],
    };
    if selected.paths.is_empty() {
        return Ok(out);
    }
    let (Some(target_box), Some(source_box), Some(center_box)) = (
        solid::rectangular_bounds(target, b)?,
        solid::rectangular_bounds(&s.polygons, b)?,
        solid::rectangular_bounds(center, b)?,
    ) else {
        return Ok(out);
    };
    let q = Quantizer::new(&policy.accuracy)?;
    let diameter = exact_tick(policy.diameter_mm, &q)?
        .ok_or_else(|| p::error("bridge_policy", "Junction diameter must be on grid"))?;
    // A centre exactly one radius from the ownership edge must be representable.
    if diameter <= 0 || diameter % 2 != 0 {
        return Ok(out);
    }
    let radius = diameter / 2;
    let guard = outward_guard_tick(policy.accuracy.max_boundary_error_mm, &q)?;
    let along = match selected.attempt.axis {
        Axis::X => Axis::Y,
        Axis::Y => Axis::X,
    };
    let (u, v) = match along {
        Axis::X => (0, 1),
        Axis::Y => (1, 0),
    };
    let start = center_box[0][u];
    let end = center_box[1][u];
    for side in 0..2 {
        b.checkpoint()?;
        let edge = target_box[side][v];
        let interior = if side == 0 {
            edge > source_box[0][v]
        } else {
            edge < source_box[1][v]
        };
        if !interior {
            continue;
        }
        let row = if side == 0 {
            edge + radius
        } else {
            edge - radius
        };
        let edge_mm = [
            xy(along, 2 * target_box[0][u], edge, &q),
            xy(along, 2 * target_box[1][u], edge, &q),
        ];
        let endpoints = [xy(along, 2 * start, row, &q), xy(along, 2 * end, row, &q)];
        let refusal = if start >= end
            || row - radius < target_box[0][v]
            || row + radius > target_box[1][v]
            || !within_guarded_source(source_box, u, v, start, end, row, radius, guard)
        {
            Some("junction_source_guard")
        } else {
            blocked_feature(
                previous,
                &s.object.id,
                endpoints[0],
                endpoints[1],
                q.mm(s.slab.bottom),
                q.mm(s.slab.top),
                policy.diameter_mm / 2.,
                b,
            )?
        };
        if let Some(code) = refusal {
            grow(&mut out.unsupported, b)?;
            out.unsupported.push(BridgeUnsupported {
                code,
                row_mm: edge_mm,
                span_mm: None,
            });
            continue;
        }
        let proof = b.temporary(|b| {
            let (full, _) = intervals(
                previous,
                report,
                &s.object.id,
                along,
                row,
                s.slab.bottom,
                diameter,
                &q,
                b,
            )?;
            let Some((lo, hi, ids)) = component(&full, 2 * start, b)? else {
                return Ok((None, 0));
            };
            if lo > 2 * start || hi < 2 * end || ids.is_empty() {
                return Ok((None, 0));
            }
            let ids = strings(&ids, b)?;
            let retained = ids.capacity() as u64 * std::mem::size_of::<String>() as u64
                + ids.iter().map(|s| s.capacity() as u64).sum::<u64>();
            Ok((Some((lo, hi, ids)), retained))
        })?;
        let Some((lo, hi, ids)) = proof else {
            grow(&mut out.unsupported, b)?;
            out.unsupported.push(BridgeUnsupported {
                code: "junction_missing_full_rooted_footprint",
                row_mm: edge_mm,
                span_mm: None,
            });
            continue;
        };
        b.charge(namespace.len() as u64 + s.object.id.len() as u64 + 128, 1)?;
        let id = format!(
            "bridge-junction:{}:{}:{namespace}:{along:?}:{side}",
            s.object.id, s.slab.index,
        );
        let bead = d::DesiredBead {
            width_mm: policy.diameter_mm,
            height_mm: policy.diameter_mm,
            cross_section: d::CrossSection::DeclaredArea {
                area_mm2: std::f64::consts::PI * policy.diameter_mm * policy.diameter_mm / 4.,
            },
        };
        let area = d::bead_area(&bead).map_err(|e| p::error(&e.code, e.message))?;
        reserve::<d::PointMm>(2, b)?;
        let points = endpoints
            .map(|xy| d::PointMm([xy[0], xy[1], q.mm(s.slab.top)]))
            .to_vec();
        let emitted_length_mm =
            (points[1].0[0] - points[0].0[0]).hypot(points[1].0[1] - points[0].0[1]);
        let members = memberships(&points, &s.object.id, &previous.features, b)?;
        for before in &ids {
            grow(&mut out.edges, b)?;
            b.charge(id.len() as u64 + before.len() as u64 + 72, 1)?;
            out.edges.push(d::Dependency {
                before: before.clone(),
                after: id.clone(),
                reason: "actual bed-rooted model before fully supported bridge junction".into(),
            });
        }
        grow(&mut out.certificates, b)?;
        out.certificates.push(SupportedJunction {
            path_id: id.clone(),
            source_edge_mm: edge_mm,
            full_footprint_interval_mm: [xy(along, lo, row, &q), xy(along, hi, row, &q)],
            supporting_paths: ids,
            previous_top_z_mm: q.mm(s.slab.bottom),
            bead_bottom_z_mm: q.mm(s.slab.bottom),
        });
        grow(&mut out.paths, b)?;
        out.paths.push(d::NativePath {
            id,
            object_id: s.object.id.clone(),
            material_id: s.object.material_id.clone(),
            tool: policy.tool,
            role: d::ExtrusionRole::Bridge,
            stratum: d::Stratum {
                id: format!("layer:{}", s.slab.index),
                top_z_mm: q.mm(s.slab.top),
                height_mm: q.mm(s.slab.top - s.slab.bottom),
            },
            points,
            bead,
            desired_volume_mm3: emitted_length_mm * area,
            memberships: members,
        });
    }
    Ok(out)
}
fn candidate(
    previous: &d::DepositionPlan,
    report: &foundation::FoundationReport,
    s: &LayerSection,
    center: &PolygonSet,
    policy: &BridgePolicy,
    bound: &BridgeLimits,
    namespace: &str,
    axis: Axis,
    b: &mut WorkBudget,
) -> p::Result<Candidate> {
    let q = Quantizer::new(&policy.accuracy)?;
    let diameter = exact_tick(policy.diameter_mm, &q)?
        .ok_or_else(|| p::error("bridge_policy", "Diameter must be on grid"))?;
    let pitch = exact_tick(policy.spacing_mm, &q)?
        .ok_or_else(|| p::error("bridge_policy", "Spacing must be on grid"))?;
    if diameter <= 0 || pitch <= 0 {
        return Err(p::error(
            "bridge_policy",
            "Diameter and spacing must remain positive on the grid",
        ));
    }
    let minimum = 2. * diameter as f64 * bound.minimum_anchor_width_multiples;
    if !minimum.is_finite() || minimum > i64::MAX as f64 {
        return Err(p::error("coordinate_range", "Anchor length overflow"));
    }
    let minimum = minimum.ceil() as i64;
    let max_gap = exact_tick(bound.maximum_unsupported_span_mm, &q)?
        .ok_or_else(|| p::error("bridge_policy", "Span limit must be on grid"))?
        * 2;
    // Generation has checked circular diameter against this actual FS04 slab.
    let bottom = s.slab.bottom;
    let rows = clip::rows(center, axis, pitch, q.tick(policy.phase_mm)?, b)?;
    let mut out = Candidate {
        attempt: BridgeAttempt {
            axis,
            accepted_rows: 0,
            accepted_length_mm: 0.,
            uncovered_row_length_mm: 0.,
            minimum_anchor_length_mm: 0.,
            largest_unsupported_span_mm: 0.,
            unsupported: vec![],
        },
        paths: vec![],
        witnesses: vec![],
        edges: vec![],
    };
    for pair in rows.collapsed {
        grow(&mut out.attempt.unsupported, b)?;
        out.attempt.unsupported.push(BridgeUnsupported {
            code: "collapsed_row",
            row_mm: pair.map(|p| [q.mm(p.x), q.mm(p.y)]),
            span_mm: None,
        });
    }
    for [a, z] in rows.spans {
        b.charge(0, 1)?;
        let (lo, row) = uv(axis, a);
        let (hi, _) = uv(axis, z);
        let (lo, hi) = (2 * lo, 2 * hi);
        let endpoints = [xy(axis, lo, row, &q), xy(axis, hi, row, &q)];
        let proof = b.temporary(|b| {
            let (full, raw) = intervals(
                previous,
                report,
                &s.object.id,
                axis,
                row,
                bottom,
                diameter,
                &q,
                b,
            )?;
            let fail = |code, span| Ok((Err((code, span)), 0));
            let (Some(left), Some(right)) = (component(&full, lo, b)?, component(&full, hi, b)?)
            else {
                return fail("missing_rooted_anchor", None);
            };
            if left.1.min(hi) - lo < minimum || hi - right.0.max(lo) < minimum {
                return fail("short_anchor", None);
            }
            let (Some(raw_left), Some(raw_right)) =
                (component(&raw, lo, b)?, component(&raw, hi, b)?)
            else {
                return Err(p::error(
                    "bridge_anchor_proof",
                    "Full support lost its original deposited core",
                ));
            };
            let gap = raw_right.0 - raw_left.1;
            if gap <= 0 {
                return fail("already_supported", None);
            }
            let span = q.mm(gap) / 2.;
            if gap > max_gap {
                return fail("bridge_span_limit", Some(span));
            }
            if let Some(code) = blocked_feature(
                previous,
                &s.object.id,
                endpoints[0],
                endpoints[1],
                q.mm(bottom),
                q.mm(s.slab.top),
                policy.diameter_mm / 2.,
                b,
            )? {
                return fail(code, Some(span));
            }
            let count = left
                .2
                .len()
                .checked_add(right.2.len())
                .and_then(|n| n.checked_add(raw_left.2.len()))
                .and_then(|n| n.checked_add(raw_right.2.len()))
                .ok_or_else(|| p::error("resource_budget", "Anchor dependency count overflow"))?;
            reserve::<&str>(count, b)?;
            let mut ids = Vec::with_capacity(count);
            ids.extend(left.2.iter().copied());
            ids.extend(right.2.iter().copied());
            ids.extend(raw_left.2.iter().copied());
            ids.extend(raw_right.2.iter().copied());
            b.charge(0, ids.len() as u64 * (ids.len().max(1).ilog2() as u64 + 1))?;
            ids.sort_unstable();
            ids.dedup();
            let ids = strings(&ids, b)?;
            let anchors = [
                BridgeAnchor {
                    full_footprint_interval_mm: [endpoints[0], xy(axis, left.1.min(hi), row, &q)],
                    facing_contact_mm: xy(axis, raw_left.1, row, &q),
                    supporting_paths: strings(&left.2, b)?,
                },
                BridgeAnchor {
                    full_footprint_interval_mm: [xy(axis, right.0.max(lo), row, &q), endpoints[1]],
                    facing_contact_mm: xy(axis, raw_right.0, row, &q),
                    supporting_paths: strings(&right.2, b)?,
                },
            ];
            let retained = ids.capacity() as u64 * std::mem::size_of::<String>() as u64
                + ids.iter().map(|s| s.capacity() as u64).sum::<u64>()
                + anchors
                    .iter()
                    .map(|a| {
                        a.supporting_paths.capacity() as u64 * std::mem::size_of::<String>() as u64
                            + a.supporting_paths
                                .iter()
                                .map(|s| s.capacity() as u64)
                                .sum::<u64>()
                    })
                    .sum::<u64>();
            Ok((Ok((anchors, ids, span)), retained))
        })?;
        let (anchors, ids, span) = match proof {
            Ok(p) => p,
            Err((code, span)) => {
                out.attempt.uncovered_row_length_mm += q.mm(hi - lo) / 2.;
                grow(&mut out.attempt.unsupported, b)?;
                out.attempt.unsupported.push(BridgeUnsupported {
                    code,
                    row_mm: endpoints,
                    span_mm: span,
                });
                continue;
            }
        };
        let anchor_length = anchors
            .iter()
            .map(|a| {
                let [x, z] = a.full_footprint_interval_mm;
                (z[0] - x[0]).hypot(z[1] - x[1])
            })
            .fold(f64::INFINITY, f64::min);
        out.attempt.minimum_anchor_length_mm = if out.paths.is_empty() {
            anchor_length
        } else {
            out.attempt.minimum_anchor_length_mm.min(anchor_length)
        };
        b.charge(namespace.len() as u64 + s.object.id.len() as u64 + 128, 1)?;
        let id = format!(
            "bridge:{}:{}:{namespace}:{axis:?}:{}",
            s.object.id,
            s.slab.index,
            out.paths.len()
        );
        let length = q.mm(hi - lo) / 2.;
        let bead = d::DesiredBead {
            width_mm: policy.diameter_mm,
            height_mm: policy.diameter_mm,
            cross_section: d::CrossSection::DeclaredArea {
                area_mm2: std::f64::consts::PI * policy.diameter_mm * policy.diameter_mm / 4.,
            },
        };
        let area = d::bead_area(&bead).map_err(|e| p::error(&e.code, e.message))?;
        reserve::<d::PointMm>(2, b)?;
        let points = endpoints
            .map(|v| d::PointMm([v[0], v[1], q.mm(s.slab.top)]))
            .to_vec();
        let members = memberships(&points, &s.object.id, &previous.features, b)?;
        for before in ids {
            grow(&mut out.edges, b)?;
            b.charge(id.len() as u64 + 64, 1)?;
            out.edges.push(d::Dependency {
                before,
                after: id.clone(),
                reason: "actual bed-rooted bridge anchor before circular bridge".into(),
            });
        }
        b.metadata(&(&s.object.id, &s.object.material_id))?;
        b.charge(id.len() as u64 + 32, 1)?;
        grow(&mut out.witnesses, b)?;
        out.witnesses.push(BridgeWitness {
            path_id: id.clone(),
            unsupported_interval_mm: [anchors[0].facing_contact_mm, anchors[1].facing_contact_mm],
            anchors,
            unsupported_span_mm: span,
            previous_top_z_mm: q.mm(bottom),
            bead_bottom_z_mm: q.mm(bottom),
        });
        grow(&mut out.paths, b)?;
        out.paths.push(d::NativePath {
            id,
            object_id: s.object.id.clone(),
            material_id: s.object.material_id.clone(),
            tool: policy.tool,
            role: d::ExtrusionRole::Bridge,
            stratum: d::Stratum {
                id: format!("layer:{}", s.slab.index),
                top_z_mm: q.mm(s.slab.top),
                height_mm: q.mm(s.slab.top - s.slab.bottom),
            },
            points,
            bead,
            desired_volume_mm3: length * area,
            memberships: members,
        });
        out.attempt.accepted_rows += 1;
        out.attempt.accepted_length_mm += length;
        out.attempt.largest_unsupported_span_mm = out.attempt.largest_unsupported_span_mm.max(span);
    }
    Ok(out)
}

fn sweep_bridge_paths(
    paths: &[d::NativePath],
    center_error: f64,
    policy: &BridgePolicy,
    axis: Axis,
    stage: &str,
    topology: &mut Vec<StageTopology>,
    b: &mut WorkBudget,
) -> p::Result<PolygonSet> {
    if paths.is_empty() {
        return Ok(empty(&policy.accuracy));
    }
    let fill_policy = FillPolicy {
        width_mm: policy.diameter_mm,
        nozzle_diameter_mm: policy.nozzle_diameter_mm,
        arc_tolerance_mm: policy.arc_tolerance_mm,
        wall_overlap_mm: 0.,
        phase_mm: policy.phase_mm,
        overlap_check_step_mm: policy.accuracy.quantum_mm,
        axis,
        tool: policy.tool,
        accuracy: policy.accuracy.clone(),
    };
    let construction = path_sweep_construction(center_error, paths, &fill_policy, b)?;
    let mut accuracy = policy.accuracy.clone();
    accuracy.max_boundary_error_mm = construction.per_cohort_error_limit_mm;
    let wall = walls::WallPolicy {
        width_mm: policy.diameter_mm,
        nozzle_diameter_mm: policy.nozzle_diameter_mm,
        count: 1,
        spacing_mm: policy.diameter_mm,
        order: walls::WallOrder::OuterFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: construction.arc_tolerance_mm,
        max_boundary_deviation_mm: policy.accuracy.max_boundary_error_mm,
        boundary_sample_step_mm: policy.accuracy.quantum_mm,
        tool: policy.tool,
        accuracy,
    };
    let (sweep, report) =
        walls::sweep_fixed_width(paths, &wall, center_error, b).map_err(failure)?;
    grow(topology, b)?;
    b.charge(stage.len() as u64, 1)?;
    topology.push(StageTopology {
        stage: stage.into(),
        topology: report,
    });
    Ok(sweep)
}

/// Generate only geometrically anchored circular rows. Reopens real FS04
/// sections under the supplied shared budget. Caller target is checked against
/// that section; previous foundation is rederived, never trusted by hash alone.
pub fn generate_bridges(
    previous: &d::DepositionPlan,
    report: &foundation::FoundationReport,
    object_id: &str,
    layer_index: u32,
    target: &PolygonSet,
    policy: &BridgePolicy,
    limits_arg: &d::Limits,
    b: &mut WorkBudget,
) -> p::Result<BridgeResult> {
    m::validation_reads::with_budget(previous.manufacturing.resources().max_input_bytes, b, |b| {
        b.temporary(|b| {
            foundation::verify(report, previous, limits_arg, b)?;
            Ok(((), 0))
        })?;
        generate_bridges_from_verified_foundation(
            previous,
            report,
            object_id,
            layer_index,
            target,
            policy,
            b,
        )
    })
}

// Private same-operation seam. Callers above either rederive the supplied
// foundation or just classified these exact previous paths under the enclosing
// aggregate read allowance. A guard alone is never verification authority.
fn generate_bridges_from_verified_foundation(
    previous: &d::DepositionPlan,
    report: &foundation::FoundationReport,
    object_id: &str,
    layer_index: u32,
    target: &PolygonSet,
    policy: &BridgePolicy,
    b: &mut WorkBudget,
) -> p::Result<BridgeResult> {
    b.checkpoint()?;
    let q = Quantizer::new(&policy.accuracy)?;
    if !policy.diameter_mm.is_finite()
        || policy.diameter_mm <= 0.
        || !policy.nozzle_diameter_mm.is_finite()
        || policy.nozzle_diameter_mm <= 0.
        || !policy.spacing_mm.is_finite()
        || policy.spacing_mm <= 0.
        || !policy.phase_mm.is_finite()
        || !policy.arc_tolerance_mm.is_finite()
        || policy.arc_tolerance_mm < policy.accuracy.quantum_mm
        || policy.arc_tolerance_mm >= policy.diameter_mm / 2.
        || report.policy.accuracy != policy.accuracy
    {
        return Err(p::error(
            "bridge_policy",
            "Positive bounded circular geometry and exact foundation accuracy required",
        ));
    }
    let sections = m::validation_reads::without_source_reads(|| {
        p::section_plan_policy_verified(
            previous
                .manufacturing
                .single()
                .map_err(|e| p::error(&e.code, e.message))?,
            &policy.accuracy,
            p::SectionPolicy::Profile,
            b,
        )
    })?;
    if sections.layer_policy.is_none() {
        return Err(p::error(
            "layer_policy",
            "Bridges require actual profile-bound source slabs",
        ));
    }
    let s = sections
        .objects
        .iter()
        .flatten()
        .find(|s| s.object.id == object_id && s.slab.index == layer_index)
        .ok_or_else(|| {
            p::error(
                "bridge_selection",
                "Missing actual requested source section",
            )
        })?;
    if exact_tick(policy.diameter_mm, &q)? != Some(s.slab.top - s.slab.bottom) {
        return Err(p::error(
            "bridge_policy",
            "Circular bridge diameter must equal its actual profile-bound source slab height",
        ));
    }
    if s.object.role != m::ObjectRole::FinishedModel || q.mm(s.slab.top) <= policy.diameter_mm {
        return Err(p::error(
            "bridge_selection",
            "A circular bridge needs a non-bed model layer",
        ));
    }
    target.validate(&policy.accuracy, b)?;
    validate_features(s, &previous.features, b)?;
    let bound = limits(b)?;
    let mut topology = Vec::new();
    let outside = boolean(
        target,
        &s.polygons,
        BooleanOp::Difference,
        "bridge_target_outside_source",
        &policy.accuracy,
        &mut topology,
        b,
    )?;
    if !outside.regions.is_empty() {
        return Err(p::error(
            "bridge_target",
            "Bridge target is not contained in the actual source section",
        ));
    }
    let section_sha256 = hash(s, b)?;
    b.charge(128, 1)?;
    let implementation_sha256 = implementation_identity();
    let namespace = hash(
        &(
            "anchored-bridge/1",
            &implementation_sha256,
            &previous.sha256,
            &report.sha256,
            &section_sha256,
            target,
            policy,
            &bound,
        ),
        b,
    )?;
    // Inset nominal radius plus the fixed global accuracy keeps the sweep off
    // source edges. This guard changes generated candidates only, never source.
    let mut domain = copy_polygon(target, b)?;
    domain.boundary_error_bound_mm = domain
        .boundary_error_bound_mm
        .max(s.numerical_error_bound_mm);
    let center = record(
        domain.offset(
            -(policy.diameter_mm / 2. + policy.accuracy.max_boundary_error_mm),
            p::OffsetJoin::Miter { limit: 2. },
            &policy.accuracy,
            b,
        )?,
        "bridge_center",
        &mut topology,
        b,
    )?;
    let x = candidate(
        previous,
        report,
        s,
        &center,
        policy,
        &bound,
        &namespace,
        Axis::X,
        b,
    )?;
    let y = candidate(
        previous,
        report,
        s,
        &center,
        policy,
        &bound,
        &namespace,
        Axis::Y,
        b,
    )?;
    // Useful paths first; then missing clipped row length, stronger minimum
    // full-footprint anchors, and shorter accepted line length. Exact swept
    // residual/excess still follows; this ordering is not an area oracle.
    let score = |c: &Candidate| {
        (
            c.paths.is_empty(),
            c.attempt.uncovered_row_length_mm,
            -c.attempt.minimum_anchor_length_mm,
            c.attempt.accepted_length_mm,
        )
    };
    let choose_y = score(&y) < score(&x);
    let (selected, other) = if choose_y { (y, x) } else { (x, y) };
    let axis = selected.attempt.axis;
    let junctions = supported_junctions(
        previous, report, s, target, &center, policy, &namespace, &selected, b,
    )?;
    reserve::<BridgeAttempt>(2, b)?;
    let attempts = vec![selected.attempt, other.attempt];
    let paths = selected.paths;
    let mut edges = selected.edges;
    for edge in junctions.edges {
        grow(&mut edges, b)?;
        edges.push(edge);
    }
    b.metadata(&report.dependencies)?;
    edges.extend(report.dependencies.iter().cloned());
    let row_coverage = sweep_bridge_paths(
        &paths,
        center.boundary_error_bound_mm,
        policy,
        axis,
        "bridge_sweep",
        &mut topology,
        b,
    )?;
    let junction_coverage = sweep_bridge_paths(
        &junctions.paths,
        center.boundary_error_bound_mm,
        policy,
        axis,
        "bridge_junction_sweep",
        &mut topology,
        b,
    )?;
    let (junction_overlap, coverage) = if junctions.paths.is_empty() {
        (empty(&policy.accuracy), row_coverage)
    } else {
        let overlap = boolean(
            &row_coverage,
            &junction_coverage,
            BooleanOp::Intersection,
            "bridge_junction_overlap",
            &policy.accuracy,
            &mut topology,
            b,
        )?;
        let union = boolean(
            &row_coverage,
            &junction_coverage,
            BooleanOp::Union,
            "bridge_union_junction",
            &policy.accuracy,
            &mut topology,
            b,
        )?;
        (overlap, union)
    };
    let junction_overlap_area_mm2 = junction_overlap.area_mm2(&policy.accuracy)?;
    let unfilled = boolean(
        target,
        &coverage,
        BooleanOp::Difference,
        "bridge_unfilled",
        &policy.accuracy,
        &mut topology,
        b,
    )?;
    let excess = boolean(
        &coverage,
        target,
        BooleanOp::Difference,
        "bridge_excess",
        &policy.accuracy,
        &mut topology,
        b,
    )?;
    if !excess.regions.is_empty() {
        return Err(p::error(
            "bridge_excess",
            "Circular bridge footprint escapes target",
        ));
    }
    let desired_volume_mm3 = paths
        .iter()
        .chain(&junctions.paths)
        .map(|p| p.desired_volume_mm3)
        .sum::<f64>();
    if !desired_volume_mm3.is_finite() {
        return Err(p::error("numeric_overflow", "Bridge volume overflow"));
    }
    b.metadata(&(
        &previous.manufacturing.request_sha256(),
        &previous.manufacturing.candidate_sha256(),
        &previous.sha256,
        &report.sha256,
        &s.object.geometry.artifact.sha256,
        &object_id,
    ))?;
    let mut result = BridgeResult {
        sha256: String::new(),
        implementation_sha256,
        request_sha256: previous.manufacturing.request_sha256().into(),
        candidate_sha256: previous.manufacturing.candidate_sha256().into(),
        previous_deposition_sha256: previous.sha256.clone(),
        foundation_sha256: report.sha256.clone(),
        source_sha256: s.object.geometry.artifact.sha256.clone(),
        section_sha256,
        object_id: object_id.into(),
        layer_index,
        policy: policy.clone(),
        limits: bound,
        target: copy_polygon(target, b)?,
        selected_axis: axis,
        attempts,
        paths,
        witnesses: selected.witnesses,
        junction_paths: junctions.paths,
        junction_certificates: junctions.certificates,
        junction_unsupported: junctions.unsupported,
        dependencies: edges,
        coverage,
        junction_coverage,
        junction_overlap,
        junction_overlap_area_mm2,
        junction_overlap_area_height_proxy_mm3: junction_overlap_area_mm2
            * q.mm(s.slab.top - s.slab.bottom),
        unfilled,
        excess,
        topology,
        desired_volume_mm3,
        nominal_coverage_area_height_proxy_mm3: 0.,
        centerline_error_bound_mm: center.boundary_error_bound_mm,
        process_assumptions: "Circular pi*d^2/4 intended area, exact previous-top/new-bead-bottom adjacency. Rows have two actual bed-rooted model anchors; distinct junction paths are fully supported by prior rooted model deposition. Stratum height is separate. Candidate diameter/spacing do not establish captured QIDI non-thick flow, nozzle compatibility, command feed/fans, sag, strength or physical qualification. No contact-gap promotion.",
        process_pending: true,
    };
    result.nominal_coverage_area_height_proxy_mm3 =
        result.coverage.area_mm2(&policy.accuracy)? * q.mm(s.slab.top - s.slab.bottom);
    result.sha256 = hash(&result, b)?;
    Ok(result)
}

/// Reconstruct geometry and both anchor proofs. A consistently rehashed caller
/// record cannot forge foundation or bridge-generation provenance.
pub fn verify_bridges(
    previous: &d::DepositionPlan,
    report: &foundation::FoundationReport,
    result: &BridgeResult,
    limits: &d::Limits,
    b: &mut WorkBudget,
) -> p::Result<()> {
    let actual = generate_bridges(
        previous,
        report,
        &result.object_id,
        result.layer_index,
        &result.target,
        &result.policy,
        limits,
        b,
    )?;
    if hash(&actual, b)? != hash(result, b)? {
        return Err(p::error(
            "bridge_identity",
            "Replayed bridge result differs",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn budget(work: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &m::ResourceBudget {
                memory_bytes: 4 * 1024 * 1024,
                wall_time_seconds: 30,
                max_input_bytes: 1024,
                max_candidates: 1,
            },
            work,
        )
        .unwrap()
    }
    fn box_at(lo: [i64; 2], hi: [i64; 2], path: &'static str) -> CoreBox<'static> {
        CoreBox { lo, hi, path }
    }
    #[test]
    fn actual_flow_widths_admit_only_inward_anchor_material() {
        let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
        for (actual, expected) in [
            (0.42, 42_000),
            (0.4397662938564083, 43_976),
            (0.43975629385640835, 43_975),
            (0.000011, 1),
        ] {
            let ticks = inward_width_tick(actual, &q).unwrap().unwrap();
            assert_eq!(ticks, expected);
            assert!(q.mm(ticks) <= actual);
            assert!(q.mm(ticks + 1) > actual);
        }
        assert_eq!(inward_width_tick(0.000009, &q).unwrap(), None);
        assert_eq!(inward_width_tick(0., &q).unwrap(), None);
        assert_eq!(inward_width_tick(-0.42, &q).unwrap(), None);

        // Two actual off-grid rows have a two-half-tick slit. Rounding their
        // width outward by one tick would falsely close it at the bridge row.
        let w = inward_width_tick(0.43975629385640835, &q).unwrap().unwrap();
        let center = w + 1;
        let rows = [
            box_at([0, -center - w], [200_000, -center + w], "lower"),
            box_at([0, center - w], [200_000, center + w], "upper"),
        ];
        let (full, _) = core_intervals(&rows, 0, 16_000, &mut budget(10_000)).unwrap();
        assert!(full.is_empty(), "an actual slit cannot be a rooted anchor");
        let rounded_outward = [
            box_at([0, -center - w - 1], [200_000, -center + w + 1], "lower"),
            box_at([0, center - w - 1], [200_000, center + w + 1], "upper"),
        ];
        let (false_full, _) =
            core_intervals(&rounded_outward, 0, 16_000, &mut budget(10_000)).unwrap();
        assert!(!false_full.is_empty());
    }
    #[test]
    fn non_grid_source_guard_rounds_outward_and_refuses_a_sub_margin_junction() {
        let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
        let declared = 0.005000001;
        let nearest = q.tick(declared).unwrap();
        let required = outward_guard_tick(declared, &q).unwrap();
        assert_eq!(required, nearest + 1);
        assert!(q.mm(nearest) < declared);
        assert!(q.mm(required) >= declared);
        assert_eq!(outward_guard_tick(q.mm(nearest), &q).unwrap(), nearest);
        let source = [[0, 0], [100_000, 100_000]];
        let radius = 8_000;
        let start = radius + required;
        let end = 100_000 - radius - required;
        let sub_margin_row = radius + nearest;
        assert!(within_guarded_source(
            source,
            1,
            0,
            start,
            end,
            sub_margin_row,
            radius,
            nearest
        ));
        assert!(!within_guarded_source(
            source,
            1,
            0,
            start,
            end,
            sub_margin_row,
            radius,
            required
        ));
        let full_margin_row = radius + required;
        assert!(within_guarded_source(
            source,
            1,
            0,
            start,
            end,
            full_margin_row,
            radius,
            required
        ));
    }
    #[test]
    fn diagonal_capsule_core_connects_real_material_but_preserves_a_slit() {
        let mut boxes = diagonal_core_boxes(0, 0, 20, 1, 20, "diagonal").to_vec();
        boxes.retain(|c| c.lo[0] < c.hi[0] && c.lo[1] < c.hi[1]);
        assert_eq!(boxes.len(), 3); // the narrow vertical strip is empty
        let square = ((20_u128 * 20) / 2).isqrt() as i64;
        assert_eq!(square, 14);
        assert!(2 * square * square <= 20 * 20);
        boxes.push(box_at([50, -10], [70, 10], "neighbor"));
        let mut b = budget(10_000);
        let (full, raw) = core_intervals(&boxes, 0, 8, &mut b).unwrap();
        let support = component(&full, 50, &mut b).unwrap().unwrap();
        assert!(support.2.contains(&"diagonal") && support.2.contains(&"neighbor"));
        assert!(component(&raw, 50, &mut b).unwrap().is_some());
        // The diagonal segment's last centre is (40,2) half-ticks and its
        // actual radius is 20, so no actual capsule point has U > 60.
        // A vertical neighbor beginning at 61 leaves a real one-half-tick
        // gap, not just a gap in the inscribed-square approximation.
        boxes.last_mut().unwrap().lo[0] = 61;
        boxes.last_mut().unwrap().hi[0] = 81;
        let (slit, _) = core_intervals(&boxes, 0, 8, &mut b).unwrap();
        assert!(component(&slit, 50, &mut b).unwrap().is_none());
    }
    #[test]
    fn inscribed_cap_and_strip_refuse_real_gaps_that_natural_bounding_boxes_close() {
        let mut b = budget(10_000);
        // This segment runs away from the neighbour. At V in [14,18] and
        // U >= 16, even its nearest endpoint is farther than radius 20:
        // sqrt(16² + 14²) > 20. The gap is in actual deposited material.
        let mut cap = diagonal_core_boxes(0, 0, -20, -1, 20, "cap").to_vec();
        cap.retain(|c| c.lo[0] <= c.hi[0] && c.lo[1] <= c.hi[1]);
        let neighbor = box_at([16, 10], [60, 30], "neighbor");
        let mut inscribed = cap.clone();
        inscribed.push(neighbor);
        let (full, _) = core_intervals(&inscribed, 8, 2, &mut b).unwrap();
        assert!(component(&full, 10, &mut b).unwrap().is_none());
        // The cap's exact circumscribed square would close that real gap.
        let mut circumscribed = cap;
        circumscribed.push(box_at([-20, -20], [20, 20], "circumscribed-cap"));
        circumscribed.push(neighbor);
        let (false_full, _) = core_intervals(&circumscribed, 8, 2, &mut b).unwrap();
        assert!(component(&false_full, 10, &mut b).unwrap().is_some());

        // Steep diagonal: at V in [6,10], the actual capsule reaches no
        // farther than U ≈ 21.1; the neighbour starts at 22.
        let mut steep = diagonal_core_boxes(0, 0, 2, 20, 20, "steep").to_vec();
        steep.retain(|c| c.lo[0] <= c.hi[0] && c.lo[1] <= c.hi[1]);
        let right = box_at([22, 0], [60, 20], "right");
        let mut inscribed = steep.clone();
        inscribed.push(right);
        let (full, _) = core_intervals(&inscribed, 4, 2, &mut b).unwrap();
        assert!(component(&full, 21, &mut b).unwrap().is_none());
        // The exact axis bounding box of the same capsule invents contact.
        let mut bounded = steep;
        bounded.push(box_at([-20, -20], [24, 60], "capsule-bbox"));
        bounded.push(right);
        let (false_full, _) = core_intervals(&bounded, 4, 2, &mut b).unwrap();
        assert!(component(&false_full, 21, &mut b).unwrap().is_some());
    }
    #[test]
    fn anchor_core_union_proves_adjacent_rows_without_boxing_caps() {
        // Half-ticks: two width-4 actual rectangular bead cores meet at y=0.
        // Neither alone supports the complete diameter-4 bridge disk there.
        let two = [
            box_at([0, -4], [40, 0], "lower"),
            box_at([0, 0], [40, 4], "upper"),
        ];
        let mut b = budget(10000);
        let (full, raw) = core_intervals(&two, 0, 4, &mut b).unwrap();
        let c = component(&full, 4, &mut b).unwrap().unwrap();
        assert_eq!((c.0, c.1), (4, 36));
        assert_eq!(c.2, ["lower", "upper"]);
        assert_eq!(component(&raw, 0, &mut b).unwrap().unwrap().1, 40);
        assert!(component(&full, 3, &mut b).unwrap().is_none());
        // Removing an actual row creates unsupported area; its old envelope
        // does not remain an authority for an anchor.
        let (one, _) = core_intervals(&two[..1], 0, 4, &mut b).unwrap();
        assert!(one.is_empty());
    }
    #[test]
    fn anchor_core_union_keeps_slits_and_requires_every_transverse_cell() {
        let mut b = budget(10000);
        let slit = [
            box_at([0, -4], [40, -1], "lower"),
            box_at([0, 1], [40, 4], "upper"),
        ];
        let (full, _) = core_intervals(&slit, 0, 4, &mut b).unwrap();
        assert!(full.is_empty(), "a two-half-tick real slit is not support");
        let step = [
            box_at([0, -4], [40, 0], "lower"),
            box_at([8, 0], [48, 4], "upper"),
        ];
        let (full, _) = core_intervals(&step, 0, 4, &mut b).unwrap();
        let c = component(&full, 12, &mut b).unwrap().unwrap();
        assert_eq!((c.0, c.1), (12, 36));
        assert!(component(&full, 11, &mut b).unwrap().is_none());
        assert!(component(&full, 37, &mut b).unwrap().is_none());
    }
    #[test]
    fn anchor_core_union_does_not_shorten_whole_gap_at_an_intervening_island() {
        let mut b = budget(10000);
        let boxes = [
            box_at([0, -5], [40, 5], "left"),
            box_at([50, -5], [54, 5], "island"),
            box_at([64, -5], [104, 5], "right"),
        ];
        let (full, raw) = core_intervals(&boxes, 0, 4, &mut b).unwrap();
        let a = component(&raw, 8, &mut b).unwrap().unwrap();
        let z = component(&raw, 96, &mut b).unwrap().unwrap();
        assert_eq!(
            z.0 - a.1,
            24,
            "the full unsupported interval remains twelve ticks"
        );
        assert_eq!(component(&full, 8, &mut b).unwrap().unwrap().2, ["left"]);
        assert_eq!(component(&full, 96, &mut b).unwrap().unwrap().2, ["right"]);
        assert!(component(&full, 52, &mut b).unwrap().is_none());
    }
    #[test]
    fn actual_cap_row_intersection_is_inward_and_never_the_cap_aabb() {
        let mut b = budget(10000);
        let centered = capsule_row(0, 0, 0, 20, 10, 0, "vertical", &mut b)
            .unwrap()
            .unwrap();
        assert_eq!((centered.lo, centered.hi), (-10, 10));
        // y=-3 ticks => dy=6 half-ticks, sqrt(10²-6²)=8 exactly.
        let off = capsule_row(0, 0, 0, 20, 10, -3, "vertical", &mut b)
            .unwrap()
            .unwrap();
        assert_eq!((off.lo, off.hi), (-8, 8));
        let irrational = capsule_row(0, 0, 0, 20, 10, -1, "vertical", &mut b)
            .unwrap()
            .unwrap();
        assert_eq!((irrational.lo, irrational.hi), (-9, 9));
        assert!(
            capsule_row(0, 0, 0, 20, 10, -6, "vertical", &mut b)
                .unwrap()
                .is_none()
        );
        let horizontal = capsule_row(0, 0, 20, 0, 10, 3, "horizontal", &mut b)
            .unwrap()
            .unwrap();
        assert_eq!((horizontal.lo, horizontal.hi), (-8, 48));
    }
    #[test]
    fn long_diagonal_has_individual_full_footprint_interior_beyond_four_boxes() {
        let mut b = budget(100_000);
        let boxes = diagonal_core_boxes(0, -100, 200, 100, 20, "actual");
        let (old_full, _) = core_intervals(&boxes, 0, 8, &mut b).unwrap();
        assert!(old_full.is_empty(), "four inscribed boxes miss the middle");
        let raw = diagonal_capsule_row(0, -100, 200, 100, 20, 0, "actual", &mut b)
            .unwrap()
            .unwrap();
        let full = diagonal_capsule_row(0, -100, 200, 100, 12, 0, "actual", &mut b)
            .unwrap()
            .unwrap();
        // At this row the 45-degree centreline crosses U=200 half-ticks.
        // Its perpendicular distance is |U-200|/sqrt(2), so squared
        // admission is (U-200)^2 <= 2*radius^2, independently of the search.
        assert_eq!((raw.lo, raw.hi), (172, 228));
        assert_eq!((full.lo, full.hi), (184, 216));
        assert!(raw.lo <= full.lo && full.hi <= raw.hi);
        for radius in [20_i64, 12] {
            let interval = if radius == 20 { raw } else { full };
            for x in [interval.lo, interval.hi] {
                assert!((x - 200).pow(2) <= 2 * radius.pow(2));
            }
            for x in [interval.lo - 1, interval.hi + 1] {
                assert!((x - 200).pow(2) > 2 * radius.pow(2));
            }
        }
        let proved = [full];
        assert_eq!(component(&proved, 200, &mut b).unwrap().unwrap().2, ["actual"]);
    }
    #[test]
    fn diagonal_capsule_reverses_reflects_and_translates_without_expanding() {
        let mut b = budget(100_000);
        let base = diagonal_capsule_row(0, -100, 200, 100, 12, 0, "p", &mut b)
            .unwrap().unwrap();
        let reverse = diagonal_capsule_row(200, 100, 0, -100, 12, 0, "p", &mut b)
            .unwrap().unwrap();
        let reflected = diagonal_capsule_row(0, -100, -200, 100, 12, 0, "p", &mut b)
            .unwrap().unwrap();
        let reflected_y = diagonal_capsule_row(0, 100, 200, -100, 12, 0, "p", &mut b)
            .unwrap().unwrap();
        let translated = diagonal_capsule_row(333, 111, 533, 311, 12, 211, "p", &mut b)
            .unwrap().unwrap();
        assert_eq!((reverse.lo, reverse.hi), (base.lo, base.hi));
        assert_eq!((reflected.lo, reflected.hi), (-base.hi, -base.lo));
        assert_eq!((reflected_y.lo, reflected_y.hi), (base.lo, base.hi));
        assert_eq!((translated.lo, translated.hi), (base.lo + 666, base.hi + 666));
    }
    #[test]
    fn diagonal_endcap_tangent_zero_radius_and_real_slit_stay_finite() {
        let mut b = budget(100_000);
        let tangent = diagonal_capsule_row(0, 0, 20, 20, 10, 25, "cap", &mut b)
            .unwrap().unwrap();
        assert_eq!((tangent.lo, tangent.hi), (40, 40));
        assert!(diagonal_capsule_row(0, 0, 20, 20, 10, 26, "cap", &mut b)
            .unwrap().is_none());
        let exact = diagonal_capsule_row(0, 0, 20, 20, 0, 10, "line", &mut b)
            .unwrap().unwrap();
        assert_eq!((exact.lo, exact.hi), (20, 20));
        assert!(diagonal_capsule_row(0, 0, 20, 19, 0, 10, "off-grid", &mut b)
            .unwrap().is_none());
        let left = diagonal_capsule_row(0, -100, 200, 100, 12, 0, "left", &mut b)
            .unwrap().unwrap();
        let right = diagonal_capsule_row(30, -100, 230, 100, 12, 0, "right", &mut b)
            .unwrap().unwrap();
        assert!(left.hi + 1 < right.lo);
        assert!(component(&[left, right], (left.hi + right.lo)/2, &mut b)
            .unwrap().is_none(), "a real missing anchor cannot be merged");
    }
    #[test]
    fn diagonal_capsule_extreme_coordinates_cancel_and_charge_work() {
        let mut b = budget(100_000);
        let extreme = diagonal_capsule_row(
            -1_000_000_000, -1_000_000_000,
             1_000_000_000,  1_000_000_000,
            1_000_000_000, 0, "extreme", &mut b,
        ).unwrap().unwrap();
        assert_eq!((extreme.lo, extreme.hi), (-1_414_213_562, 1_414_213_562));
        let mut cancelled = budget(100_000);
        cancelled.cancel();
        assert_eq!(diagonal_capsule_row(0, 0, 20, 20, 10, 10, "p", &mut cancelled)
            .unwrap_err().code, "cancelled");
    }
    #[test]
    fn anchor_proof_obeys_cancellation_and_work_before_returning_geometry() {
        let boxes = [box_at([0, -4], [40, 4], "actual")];
        let mut cancelled = budget(10000);
        cancelled.cancel();
        assert_eq!(
            core_intervals(&boxes, 0, 4, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
}

#[cfg(test)]
mod source_read_tests {
    use crate::{
        deposition as d, evidence, fill, manufacturing as m, native_foundation as f, planar as p,
        walls,
    };
    #[allow(dead_code)]
    mod fixture {
        include!("../../../tests/fixtures/fslicer_bridge.rs");
    }
    use fixture::*;

    #[test]
    fn actual_rectangular_roof_junctions_keep_rows_distinct_and_full_rooted_contact() {
        let case = fixture(8., false);
        let (prior, roots, _) = previous(&case, false, false);
        let generated = generate(&case, &prior, &roots);
        assert_eq!(generated.selected_axis, fill::Axis::X);
        assert!(!generated.paths.is_empty());
        assert_eq!(generated.paths.len(), generated.witnesses.len());
        assert_eq!(generated.junction_paths.len(), 2);
        assert_eq!(generated.junction_certificates.len(), 2);
        assert!(generated.junction_unsupported.is_empty());
        assert!(generated.excess.regions.is_empty());
        assert!(generated.junction_overlap_area_mm2 > 0.);
        assert!(generated.junction_overlap_area_height_proxy_mm3 > 0.);
        let q = p::Quantizer::new(&generated.policy.accuracy).unwrap();
        let mut edges = vec![];
        for (path, certificate) in generated
            .junction_paths
            .iter()
            .zip(&generated.junction_certificates)
        {
            assert_eq!(path.id, certificate.path_id);
            assert_eq!(path.role, d::ExtrusionRole::Bridge);
            assert_eq!(path.points.len(), 2);
            assert_eq!(path.points[0].0[0], path.points[1].0[0]);
            let area = d::bead_area(&path.bead).unwrap();
            let emitted_length = (path.points[1].0[0] - path.points[0].0[0])
                .hypot(path.points[1].0[1] - path.points[0].0[1]);
            assert_eq!(path.desired_volume_mm3, emitted_length * area);
            assert_eq!(certificate.previous_top_z_mm, certificate.bead_bottom_z_mm);
            assert!(!certificate.supporting_paths.is_empty());
            assert!(
                certificate
                    .supporting_paths
                    .iter()
                    .all(|id| prior.paths.contains_key(id))
            );
            let y = [path.points[0].0[1], path.points[1].0[1]];
            let supported = certificate.full_footprint_interval_mm;
            assert!(supported[0][1] <= y[0] && supported[1][1] >= y[1]);
            assert_eq!(
                certificate.source_edge_mm[0][0],
                certificate.source_edge_mm[1][0]
            );
            let center = q.tick(path.points[0].0[0]).unwrap();
            let radius = q.tick(path.bead.width_mm / 2.).unwrap();
            let contact = if path.points[0].0[0] < 108. {
                center - radius
            } else {
                center + radius
            };
            assert_eq!(contact, q.tick(certificate.source_edge_mm[0][0]).unwrap());
            edges.push(contact);
        }
        edges.sort_unstable();
        assert_eq!(edges, [q.tick(103.).unwrap(), q.tick(113.).unwrap()]);
        let line_volume = generated
            .paths
            .iter()
            .chain(&generated.junction_paths)
            .map(|p| p.desired_volume_mm3)
            .sum::<f64>();
        assert_eq!(generated.desired_volume_mm3, line_volume);
        fill::verify_bridges(
            &prior,
            &roots,
            &generated,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap();
    }

    #[test]
    fn missing_actual_right_pillar_cannot_supply_a_supported_right_junction() {
        let case = fixture(8., false);
        let (prior, roots, _) = previous(&case, true, false);
        let generated = generate(&case, &prior, &roots);
        assert!(generated.paths.is_empty());
        assert!(generated.junction_paths.is_empty());
        assert!(
            generated
                .junction_paths
                .iter()
                .all(|p| p.points[0].0[0] < 112.92)
        );
        assert_eq!(generated.paths.len(), generated.witnesses.len());
        assert_eq!(
            generated.junction_paths.len(),
            generated.junction_certificates.len()
        );
        assert!(generated.excess.regions.is_empty());
    }

    #[test]
    fn local_real_gap_refuses_only_unproved_right_junction_with_rows_still_accepted() {
        let case = fixture(8., false);
        let (complete, complete_roots, _) = previous(&case, false, false);
        let control = generate(&case, &complete, &complete_roots);
        let q = p::Quantizer::new(&control.policy.accuracy).unwrap();
        let right_edge = q.tick(113.).unwrap();
        let left_edge = q.tick(103.).unwrap();
        assert_eq!(control.selected_axis, fill::Axis::X);
        assert!(control.paths.len() > 1);
        assert_eq!(control.junction_certificates.len(), 2);
        assert!(
            control
                .junction_certificates
                .iter()
                .any(|c| { q.tick(c.source_edge_mm[0][0]).unwrap() == right_edge })
        );

        // Split only one actual right-pillar model bead on the preceding top
        // slab. Both deposited halves remain in the prior plan, and both
        // pillars, the complete STL/source section and all other rows remain.
        // The 0.4 mm centreline break leaves a real 0.08 mm capsule gap after
        // the two 0.16 mm end caps. The neighbouring X rows do not cover the
        // entire circular footprint at the proposed right junction centre.
        let mut paths = complete.paths.clone();
        let id = format!("right:{}:row:2", case.bridge_layer - 1);
        let original = paths.get(&id).unwrap().clone();
        assert_eq!(original.role, d::ExtrusionRole::Model);
        assert_eq!(original.points.len(), 2);
        assert_eq!(original.points[0].0[0], 113.);
        assert_eq!(original.points[1].0[0], 113.);
        assert_eq!(original.points[0].0[1], 100.16);
        assert_eq!(original.points[1].0[1], 105.84);
        let area = d::bead_area(&original.bead).unwrap();
        let mut lower = original.clone();
        lower.points[1].0[1] = 102.8;
        lower.desired_volume_mm3 = (102.8 - 100.16) * area;
        let mut upper = original;
        upper.id = format!("{id}:upper");
        upper.points[0].0[1] = 103.2;
        upper.desired_volume_mm3 = (105.84 - 103.2) * area;
        assert!(
            lower.points[1].0[1] + lower.bead.width_mm / 2.
                < upper.points[0].0[1] - upper.bead.width_mm / 2.
        );
        paths.insert(id, lower);
        assert!(paths.insert(upper.id.clone(), upper).is_none());
        let changed =
            d::DepositionPlan::new(&case.frozen, paths, vec![], &d::Limits::default()).unwrap();
        assert_ne!(changed.sha256, complete.sha256);
        let selected = changed.paths.keys().cloned().collect::<Vec<_>>();
        let changed_roots = f::classify(
            &changed,
            &selected,
            &control.policy.accuracy,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap();
        assert_ne!(changed_roots.sha256, complete_roots.sha256);
        let result = generate(&case, &changed, &changed_roots);
        assert_eq!(result.selected_axis, fill::Axis::X);
        assert!(!result.paths.is_empty(), "the row product must still exist");
        assert!(
            result.paths.len() < control.paths.len(),
            "only local rooted coverage was removed"
        );
        assert!(
            result
                .junction_certificates
                .iter()
                .any(|c| { q.tick(c.source_edge_mm[0][0]).unwrap() == left_edge })
        );
        assert!(
            !result
                .junction_certificates
                .iter()
                .any(|c| { q.tick(c.source_edge_mm[0][0]).unwrap() == right_edge })
        );
        assert!(result.junction_unsupported.iter().any(|u| {
            u.code == "junction_missing_full_rooted_footprint"
                && q.tick(u.row_mm[0][0]).unwrap() == right_edge
                && q.tick(u.row_mm[1][0]).unwrap() == right_edge
        }));
        assert!(result.excess.regions.is_empty());
    }

    #[test]
    fn actual_outer_row_removal_retains_the_unbacked_source_wall_band() {
        let case = fixture(8., false);
        let (prior, roots, sections) = previous(&case, false, false);
        let generated = generate(&case, &prior, &roots);
        assert_eq!(generated.selected_axis, fill::Axis::X);
        let section = sections
            .objects
            .iter()
            .flatten()
            .find(|s| s.object.id == "model" && s.slab.index == case.bridge_layer)
            .unwrap();
        let wall_policy = walls::WallPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            count: 1,
            spacing_mm: 0.42,
            order: walls::WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        };
        let wall =
            walls::generate_layer_walls(section, &prior.features, &wall_policy, &mut budget())
                .unwrap();
        assert!(!wall.paths.is_empty());
        let mut sorted = generated
            .paths
            .iter()
            .filter(|p| p.points.len() == 2 && p.points[0].0[1] == p.points[1].0[1])
            .collect::<Vec<_>>();
        sorted.sort_by(|a, z| a.points[0].0[1].total_cmp(&z.points[0].0[1]));
        let front = sorted.first().expect("accepted actual front row");
        let back = sorted.last().expect("accepted actual back row");
        assert_ne!(front.id, back.id);
        let selected = [(**front).clone(), (**back).clone()];
        let forward = fill::partition_bridge_wall_paths(
            &wall,
            section,
            &generated.target,
            &selected,
            &generated.sha256,
            &prior.features,
            &wall_policy.accuracy,
            &mut budget(),
        )
        .unwrap();
        let reversed = fill::partition_bridge_wall_paths(
            &wall,
            section,
            &generated.target,
            &[selected[1].clone(), selected[0].clone()],
            &generated.sha256,
            &prior.features,
            &wall_policy.accuracy,
            &mut budget(),
        )
        .unwrap();
        assert_eq!(
            forward.sha256, reversed.sha256,
            "row order cannot change recorded volume or partition identity"
        );
        let missing_front = fill::partition_bridge_wall_paths(
            &wall,
            section,
            &generated.target,
            std::slice::from_ref(&selected[1]),
            &generated.sha256,
            &prior.features,
            &wall_policy.accuracy,
            &mut budget(),
        )
        .unwrap();
        let front_y = wall
            .paths
            .values()
            .flat_map(|p| p.points.windows(2))
            .filter(|v| v[0].0[1] == v[1].0[1])
            .map(|v| v[0].0[1])
            .min_by(f64::total_cmp)
            .unwrap();
        let front_owned = |part: &fill::BridgeWallPartition| {
            part.pieces
                .iter()
                .filter(|piece| {
                    let parent = &wall.paths[&piece.original_path_id];
                    let span = &parent.points[piece.original_span..=piece.original_span + 1];
                    span[0].0[1] == front_y
                        && span[1].0[1] == front_y
                        && piece.retained_path_id.is_none()
                })
                .count()
        };
        assert!(
            front_owned(&forward) > 0,
            "front row owns some actual front wall"
        );
        assert_eq!(
            front_owned(&missing_front),
            0,
            "without the accepted front row its wall band must stay ordinary"
        );
        assert!(missing_front.retained_wall_volume_mm3 > forward.retained_wall_volume_mm3);
    }

    #[test]
    fn bridge_replay_respects_callers_aggregate_source_read_allowance() {
        let c = fixture(8., false);
        let (prior, roots, sections) = previous(&c, false, false);
        let generated = generate(&c, &prior, &roots);
        let binding = fill::BridgeFoundation::new(
            &prior,
            &roots,
            &generated,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap();
        let whole = whole_intent(&c, &prior, &sections, &generated);
        let selected = whole.paths.keys().cloned().collect::<Vec<_>>();
        let positive = f::classify_with_bridges(
            &whole,
            &selected,
            &policy().accuracy,
            std::slice::from_ref(&binding),
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap();
        assert!(positive.models.iter().any(|p| matches!(
            p.classification,
            f::FoundationClass::AnchoredBridgePendingProcess { .. }
        )));

        // Keep the genuine frozen request: its unique source sum is larger
        // than the documents read by one FS02 validation. Measure that actual
        // pass, then let an existing caller impose the smaller aggregate scope
        // across the whole public classification, including bridge replay.
        // This checks propagation of an existing caller scope, not whether
        // the public classification wrapper creates its own source-read scope.
        let (result, one_validation) = m::validation_reads::with_limit(
            c.frozen.request().declaration().resources.max_input_bytes,
            || prior.validate_with_budget(&d::Limits::default(), &mut budget()),
        )
        .unwrap();
        result.unwrap();
        assert!(one_validation > 0);
        assert!(one_validation < c.frozen.request().declaration().resources.max_input_bytes);
        whole
            .validate_with_budget(&d::Limits::default(), &mut budget())
            .unwrap();
        let limited = m::validation_reads::with_limit(one_validation, || {
            let error = f::classify_with_bridges(
                &whole,
                &selected,
                &policy().accuracy,
                std::slice::from_ref(&binding),
                &d::Limits::default(),
                &mut budget(),
            )
            .unwrap_err();
            assert_eq!(error.code, "resource_budget");
        });
        // The bridge replay's source reads exhaust the caller's smaller
        // aggregate scope; the scope reports that exhaustion and the guard is
        // released afterwards.
        assert_eq!(
            limited.unwrap_err().kind(),
            std::io::ErrorKind::OutOfMemory
        );
        assert!(!m::validation_reads::is_active());
    }
}
