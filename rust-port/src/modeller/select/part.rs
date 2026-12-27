//! Part selection: from one seed face, the whole protrusion up to the neck where it joins the
//! rest of the surface (a horn, an ear, a leg, a flower head on its stalk).
//!
//! Method (shape, not semantics; every threshold is data in `part-profile.toml`):
//! 1. Geodesic sweep. Dijkstra over the welded vertex graph (the query's connectivity policy)
//!    from the seed face's corners gives a piecewise-linear distance field. For levels t spaced
//!    `bin` apart, the exact level curve {dist = t} is measured face by face: its length L, the
//!    enclosed area A (partial triangles exactly) and its number of closed loops.
//! 2. Necks. The score s = L^2 / (4 pi A) is 1 for a flat disc and falls along a tube or cone.
//!    A *flare neck* is a minimum of s on single-loop levels that later rises by `flare_ratio`
//!    while L rises by `flare_length_ratio` (where a protrusion meets the body its level curve
//!    flares). A *constriction neck* is a level where L has fallen to `constriction_ratio` of
//!    the widest level before it and stopped falling (a flower head on its stalk). Necks are
//!    ordered by level: each encloses the previous one (petal, flower head, stalk).
//! 3. Refinement. Each level-curve cut is moved to the cheapest closed cut in a band around it:
//!    an s-t minimum cut on the face graph whose edges cost length / (1 + l_c x concave
//!    curvature), with an area reward found by Dinkelbach iterations on L^2/A so the cut does
//!    not shrink the part. Curvature uses smoothed vertex normals (noise is not a crease).
//! 4. Probes (fallback). When no level-curve part contains the seed, the seed sweep is probed at
//!    levels spaced by a fraction of the level-curve radius: each probe is refined as in 3 and
//!    its cut is scored itself. A broad, rolled or tilted protrusion (a cup ear set into a mane)
//!    never shows a level-curve neck from its tip, but the refined cut around its root does.
//! 5. Seeds and junctions. Distance maxima near the seed with enough persistence are protrusion
//!    tips; each is swept again. A seed inside exactly one part, away from its neck, gets that
//!    part (larger enclosing parts are listed). A seed on or beside a neck, or touching a part
//!    it is not inside, gets ranked alternatives and no selection; a seed in no part gets none.
//!
//! Nothing here names anatomy: a geometric part is not the user's semantic intent.
use super::graph::{Connectivity, identities};
use super::{
    Ctx, FaceRef, FaceSet, apply, budget_error, cross, dot, error, invalid, norm, sub, try_filled,
};
use crate::modeller::mesh::{ModelError, ModelResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};

pub const PART_PROFILE_SCHEMA: &str = "3dp/model-part-profile/1";
pub const DEFAULT_PART_PROFILE: &str = include_str!("part-profile.toml");
pub const PART_METHOD: &str = "Geodesic sweep from the seed over the welded vertex graph; exact level-curve length L and \
enclosed area A per level; flare necks are prominent minima of L^2/(4 pi A) on single-loop levels, constriction \
necks are levels where L fell to a declared fraction of the widest level before; each cut is refined by an s-t \
minimum cut with concave-crease discounts and an area reward; persistent distance maxima near the seed are swept \
again to detect junctions; when no level-curve part contains the seed, refined probes along the seed sweep score \
the minimum cut itself (single loop, low L^2/(4 pi A), later flare). A geometric part is not semantic intent.";
const NONE: u32 = u32::MAX;
/// Peak working bytes of a part query beyond the cached object graph: three distance fields and
/// the tip union-find per vertex; sweep order, level-curve pairs, keys and region flags per face.
const PEAK_BYTES_PER_VERTEX: u64 = 40;
const PEAK_BYTES_PER_FACE: u64 = 64;

// ------------------------------------------------------------------ profile

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepOptions {
    pub bin_area_scale: f64,
    pub max_bins: usize,
    pub min_part_bins: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeckOptions {
    pub flare_ratio: f64,
    pub flare_length_ratio: f64,
    pub max_neck_score: f64,
    pub plateau_tolerance: f64,
    pub constriction_ratio: f64,
    pub constriction_settle: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedOptions {
    pub max_global_tips: usize,
    pub junction_resweep: bool,
    pub junction_tips: usize,
    pub junction_min_area_ratio: f64,
    pub junction_neck_radii: f64,
    pub junction_length_fraction: f64,
    pub tip_persistence_area_scale: f64,
    pub max_tips: usize,
    pub near_tip_persistence_area_scale: f64,
    pub near_tip_radius_area_scale: f64,
    pub max_near_tips: usize,
    pub dedupe_jaccard: f64,
    pub max_candidates: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefineOptions {
    pub enabled: bool,
    pub band_neck_radii: f64,
    pub crease_length_mm: f64,
    pub normal_smoothing_iterations: usize,
    pub sharp_crease_degrees: f64,
    pub sharp_crease_weight: f64,
    pub area_reward_iterations: usize,
    pub max_band_faces: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeOptions {
    pub enabled: bool,
    pub start_area_scale: f64,
    pub step_neck_radii: f64,
    pub max_probes: usize,
    pub max_band_faces: usize,
    pub refine_rounds: usize,
    pub refine_below_score: f64,
    pub max_score: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleOptions {
    pub enabled: bool,
    pub direct_tip_area_scale: f64,
    pub tip_snap_neck_radii: f64,
    pub passes: usize,
    pub recentre_rounds: usize,
    pub max_work_steps: u64,
    pub match_overlap: f64,
    pub taper: bool,
    pub taper_max_area_ratio: f64,
    pub taper_max_score_ratio: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartProfile {
    pub schema: String,
    pub max_part_area_fraction: f64,
    pub sweep: SweepOptions,
    pub necks: NeckOptions,
    pub seeds: SeedOptions,
    pub refine: RefineOptions,
    pub probe: ProbeOptions,
    pub settle: SettleOptions,
}

fn profile_error(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = invalid(&format!("profile.{field}"), message);
    e.code = "selection_part_invalid_profile".into();
    e
}
fn positive(field: &str, v: f64) -> ModelResult<()> {
    if v.is_finite() && v > 0.0 {
        Ok(())
    } else {
        Err(profile_error(field, "must be finite and positive"))
    }
}
fn fraction(field: &str, v: f64) -> ModelResult<()> {
    if v.is_finite() && v > 0.0 && v <= 1.0 {
        Ok(())
    } else {
        Err(profile_error(field, "must lie in (0, 1]"))
    }
}

impl PartProfile {
    pub fn parse(text: &str) -> ModelResult<Self> {
        let p: Self = toml::from_str(text)
            .map_err(|e| profile_error("toml", format!("invalid part profile: {e}")))?;
        p.validate()?;
        Ok(p)
    }
    pub fn default_profile() -> Self {
        Self::parse(DEFAULT_PART_PROFILE).expect("embedded part profile is valid")
    }
    pub fn validate(&self) -> ModelResult<()> {
        if self.schema != PART_PROFILE_SCHEMA {
            return Err(profile_error("schema", format!("expected {PART_PROFILE_SCHEMA}")));
        }
        fraction("max_part_area_fraction", self.max_part_area_fraction)?;
        positive("sweep.bin_area_scale", self.sweep.bin_area_scale)?;
        if !(8..=100_000).contains(&self.sweep.max_bins) {
            return Err(profile_error("sweep.max_bins", "must lie in 8..=100000"));
        }
        if self.sweep.min_part_bins > 1000 {
            return Err(profile_error("sweep.min_part_bins", "must be at most 1000"));
        }
        let n = &self.necks;
        for (f, v) in [
            ("necks.flare_ratio", n.flare_ratio),
            ("necks.flare_length_ratio", n.flare_length_ratio),
        ] {
            if !(v.is_finite() && v >= 1.0) {
                return Err(profile_error(f, "must be finite and at least 1"));
            }
        }
        positive("necks.max_neck_score", n.max_neck_score)?;
        if !(n.plateau_tolerance.is_finite() && n.plateau_tolerance >= 0.0) {
            return Err(profile_error("necks.plateau_tolerance", "must be finite and >= 0"));
        }
        fraction("necks.constriction_ratio", n.constriction_ratio)?;
        fraction("necks.constriction_settle", n.constriction_settle)?;
        let s = &self.seeds;
        positive("seeds.junction_neck_radii", s.junction_neck_radii)?;
        fraction("seeds.junction_length_fraction", s.junction_length_fraction)?;
        positive("seeds.tip_persistence_area_scale", s.tip_persistence_area_scale)?;
        positive("seeds.junction_min_area_ratio", s.junction_min_area_ratio)?;
        if s.junction_tips > 16 {
            return Err(profile_error("seeds.junction_tips", "must be at most 16"));
        }
        if s.max_tips > 64 || s.max_near_tips > 64 || s.max_global_tips > 64 {
            return Err(profile_error("seeds.max_tips", "max_tips and max_near_tips must be at most 64"));
        }
        positive("seeds.near_tip_persistence_area_scale", s.near_tip_persistence_area_scale)?;
        positive("seeds.near_tip_radius_area_scale", s.near_tip_radius_area_scale)?;
        fraction("seeds.dedupe_jaccard", s.dedupe_jaccard)?;
        if !(1..=256).contains(&s.max_candidates) {
            return Err(profile_error("seeds.max_candidates", "must lie in 1..=256"));
        }
        let r = &self.refine;
        positive("refine.band_neck_radii", r.band_neck_radii)?;
        if !(r.crease_length_mm.is_finite() && r.crease_length_mm >= 0.0) {
            return Err(profile_error("refine.crease_length_mm", "must be finite and >= 0"));
        }
        if r.normal_smoothing_iterations > 64 {
            return Err(profile_error("refine.normal_smoothing_iterations", "must be at most 64"));
        }
        if !(r.sharp_crease_degrees.is_finite() && (0.0..=180.0).contains(&r.sharp_crease_degrees)) {
            return Err(profile_error("refine.sharp_crease_degrees", "must lie in [0, 180]"));
        }
        fraction("refine.sharp_crease_weight", r.sharp_crease_weight)?;
        if r.area_reward_iterations > 16 {
            return Err(profile_error("refine.area_reward_iterations", "must be at most 16"));
        }
        if r.max_band_faces == 0 {
            return Err(profile_error("refine.max_band_faces", "must be positive"));
        }
        let q = &self.probe;
        positive("probe.start_area_scale", q.start_area_scale)?;
        positive("probe.step_neck_radii", q.step_neck_radii)?;
        if q.max_probes > 256 {
            return Err(profile_error("probe.max_probes", "must be at most 256"));
        }
        if q.max_band_faces == 0 {
            return Err(profile_error("probe.max_band_faces", "must be positive"));
        }
        if q.refine_rounds > 8 {
            return Err(profile_error("probe.refine_rounds", "must be at most 8"));
        }
        positive("probe.refine_below_score", q.refine_below_score)?;
        positive("probe.max_score", q.max_score)?;
        let t = &self.settle;
        fraction("settle.match_overlap", t.match_overlap)?;
        if !(t.direct_tip_area_scale.is_finite() && t.direct_tip_area_scale >= 0.0) {
            return Err(profile_error("settle.direct_tip_area_scale", "must be finite and >= 0"));
        }
        if !(t.tip_snap_neck_radii.is_finite() && t.tip_snap_neck_radii >= 0.0) {
            return Err(profile_error("settle.tip_snap_neck_radii", "must be finite and >= 0"));
        }
        if !(1..=8).contains(&t.passes) {
            return Err(profile_error("settle.passes", "must lie in 1..=8"));
        }
        if t.max_work_steps == 0 {
            return Err(profile_error("settle.max_work_steps", "must be positive"));
        }
        if t.recentre_rounds > 8 {
            return Err(profile_error("settle.recentre_rounds", "must be at most 8"));
        }
        if !(t.taper_max_area_ratio.is_finite() && t.taper_max_area_ratio >= 1.0) {
            return Err(profile_error("settle.taper_max_area_ratio", "must be finite and at least 1"));
        }
        positive("settle.taper_max_score_ratio", t.taper_max_score_ratio)?;
        Ok(())
    }
}

// ------------------------------------------------------------------ reports

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RefineSummary {
    pub band_faces: u64,
    pub band_mm: f64,
    pub area_reward_per_mm: f64,
    pub moved_faces: u64,
    pub weighted_perimeter_mm: f64,
    pub skipped: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Neck {
    /// Geodesic level of the unrefined cut, measured from the sweep source.
    pub level_mm: f64,
    pub perimeter_mm: f64,
    /// |vector area| of the closed cut: the area of the opening where the part joins.
    pub cross_section_mm2: f64,
    pub equivalent_diameter_mm: f64,
    /// perimeter / 2 pi.
    pub radius_mm: f64,
    pub centroid_mm: [f64; 3],
    pub normal: Option<[f64; 3]>,
    pub bounds_mm: Option<[[f64; 3]; 2]>,
    pub loops: u64,
    pub refine: RefineSummary,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PartCandidate {
    pub rank: usize,
    /// "seed", "tip" (a persistent maximum of the seed's distance swept again), "global_tip"
    /// (a persistent maximum of the distance from the object's centre) or "seed_blocked" (the
    /// seed swept again with the parts beside it blocked).
    pub origin: &'static str,
    pub source_mm: [f64; 3],
    /// Position in its sweep's chain of nested necks (0 = innermost).
    pub level: usize,
    /// "flare" (protrusion root), "constriction" (cross-section minimum) or "probe" (refined
    /// cut found by probing when no level curve formed a neck).
    pub method: &'static str,
    pub faces: u64,
    pub area_mm2: f64,
    pub bounds_mm: Option<[[f64; 3]; 2]>,
    pub contains_seed: bool,
    pub seed_to_neck_mm: Option<f64>,
    pub seed_at_junction: bool,
    /// 1 - 1/rise for flare necks, 1 - L_neck/L_widest for constrictions: 0 is no contrast.
    pub confidence: f64,
    pub score: f64,
    pub rise: f64,
    pub length_mm: f64,
    pub neck: Neck,
    /// The query that selects exactly this candidate from the same seed.
    pub query: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SweepSummary {
    pub origin: &'static str,
    pub source_mm: [f64; 3],
    pub bin_mm: f64,
    pub levels: u64,
    pub explored_mm: f64,
    pub component_area_mm2: f64,
    pub necks: u64,
    /// Refined probes of this sweep (only the seed sweep, and only when no level-curve part
    /// contained the seed).
    pub probes: Option<ProbeSummary>,
}

/// One refined probe: the level curve at `level_mm` moved to the cheapest closed cut nearby.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProbeRow {
    pub level_mm: f64,
    pub band_faces: u64,
    pub faces: u64,
    pub area_mm2: f64,
    pub perimeter_mm: f64,
    pub loops: u64,
    /// perimeter^2 / (4 pi area) of the refined cut.
    pub score: f64,
    /// Highest later level-curve score over this probe's score (0 when not a neck candidate).
    pub rise: f64,
    pub neck: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProbeSummary {
    pub rows: Vec<ProbeRow>,
    /// Why probing stopped: levels (sweep exhausted), max_area, max_probes, band (a probe band
    /// exceeded probe.max_band_faces after narrowing) or past_neck (a probe flared again past the
    /// best neck or the lowest single-loop probe).
    pub stopped: String,
    pub neck_level_mm: Option<f64>,
}

/// One refined part of the canonical sweep's chain (innermost first).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettleRow {
    pub method: &'static str,
    pub faces: u64,
    pub area_mm2: f64,
    pub perimeter_mm: f64,
    /// perimeter^2 / (4 pi area) of the refined cut.
    pub score: f64,
    /// The same with the crease-weighted cut length the refinement minimises (a cut along a
    /// concave crease costs less): the taper rule compares these.
    pub weighted_score: f64,
    pub contains_seed: bool,
}

/// The canonical analysis of the part the seed landed in (`[settle]` in the profile).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettleSummary {
    /// The canonical source of the last pass: the part's apex (the vertex farthest from its cut)
    /// or the most persistent global tip near it.
    pub source_mm: [f64; 3],
    /// Passes run: each starts from the apex of the previous pass's part and stops when that
    /// apex repeats (a fixed point) or after settle.passes.
    pub passes: usize,
    /// Whether the taper rule moved a pass outward.
    pub tapered: bool,
    /// Necks of the canonical sweep, each cut refined; probe rows when it had none.
    pub chain: Vec<SettleRow>,
    pub probes: Option<ProbeSummary>,
    /// Chain index overlapping the seed's part best, and the index finally chosen.
    pub matched: Option<usize>,
    pub chosen: Option<usize>,
    /// Shared faces over the larger of the matched member and the seed's part.
    pub match_overlap: Option<f64>,
    /// Why the taper rule stopped (or why settling kept the seed's part).
    pub outcome: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PartReport {
    pub seed: FaceRef,
    /// "part" (selected), "ambiguous" or "none" (refused; no selection).
    pub status: &'static str,
    pub chosen: Option<usize>,
    pub chosen_by: &'static str,
    pub candidates: Vec<PartCandidate>,
    pub candidates_truncated: bool,
    pub sweeps: Vec<SweepSummary>,
    /// Canonical analysis of the seed's part (absent for ambiguous seeds, seeds in no part, or
    /// when the profile disables it).
    pub settle: Option<SettleSummary>,
    pub profile: &'static str,
    /// Elapsed milliseconds per phase: graph, sweeps, regions (level-curve parts), refine.
    pub timings_ms: std::collections::BTreeMap<String, f64>,
    pub method: &'static str,
    pub not_claimed: &'static str,
}

const NOT_CLAIMED: &str = "A geometric part is the shape of a protrusion, not the user's semantic intent: confirm the name with the user's words and the highlight image.";

// ------------------------------------------------------------------ object graph

/// Welded vertex graph and face/edge incidence of one object, in world millimetres.
pub(super) struct ObjectGraph {
    pub object: usize,
    pub mesh: usize,
    pos: Vec<[f64; 3]>,
    tri: Vec<[u32; 3]>,
    /// Edge of corner k is (tri[k], tri[k+1]); NONE for repeated-vertex faces.
    face_edges: Vec<[u32; 3]>,
    edge_verts: Vec<[u32; 2]>,
    /// The two faces of a manifold edge; NONE where absent. Non-manifold edges keep NONE twice.
    edge_faces: Vec<[u32; 2]>,
    edge_len: Vec<f64>,
    adj_start: Vec<u32>,
    adj: Vec<(u32, u32)>, // (neighbour vertex, edge)
    vf_start: Vec<u32>,
    vf: Vec<u32>,
    area: Vec<f64>,
    vec_area: Vec<[f64; 3]>,
    degenerate: Vec<bool>,
    smoothed: std::cell::OnceCell<Vec<[f64; 3]>>,
}

impl ObjectGraph {
    pub(super) fn build(ctx: &mut Ctx<'_>, object: usize, policy: Connectivity) -> ModelResult<Self> {
        let asset = ctx.asset;
        let o = &asset.objects[object];
        let mesh = &asset.meshes[o.mesh];
        let n = mesh.triangles.len();
        if n >= NONE as usize / 3 {
            return Err(budget_error("max_faces"));
        }
        ctx.budget.charge((n as u64).saturating_mul(320), "max_bytes")?;
        let ids = identities(mesh, policy, &mut ctx.budget)?;
        let nv = ids.iter().flatten().copied().max().map_or(0, |m| m as usize + 1);
        let mut pos = try_filled(nv, [f64::NAN; 3])?;
        for (f, t) in mesh.triangles.iter().enumerate() {
            for k in 0..3 {
                let id = ids[f][k] as usize;
                if pos[id][0].is_nan() {
                    pos[id] = apply(&o.transform, mesh.positions[t[k] as usize]);
                }
            }
        }
        let mut degenerate = try_filled(n, false)?;
        let mut uses: Vec<(u32, u32, u32, u8)> = Vec::new();
        uses.try_reserve_exact(n * 3).map_err(|_| budget_error("allocation"))?;
        for (f, c) in ids.iter().enumerate() {
            ctx.budget.step(1)?;
            if c[0] == c[1] || c[1] == c[2] || c[0] == c[2] {
                degenerate[f] = true;
                continue;
            }
            for k in 0..3 {
                let (u, v) = (c[k], c[(k + 1) % 3]);
                uses.push((u.min(v), u.max(v), f as u32, k as u8));
            }
        }
        uses.sort_unstable();
        ctx.budget.check()?;
        let mut face_edges = try_filled(n, [NONE; 3])?;
        let mut edge_verts = Vec::new();
        let mut edge_faces = Vec::new();
        let mut edge_len = Vec::new();
        let mut start = 0;
        while start < uses.len() {
            ctx.budget.step(1)?;
            let mut end = start + 1;
            while end < uses.len() && (uses[end].0, uses[end].1) == (uses[start].0, uses[start].1)
            {
                end += 1;
            }
            let e = edge_verts.len() as u32;
            let (u, v) = (uses[start].0, uses[start].1);
            edge_verts.push([u, v]);
            edge_len.push(norm(sub(pos[u as usize], pos[v as usize])));
            let mut faces = [NONE; 2];
            if end - start <= 2 {
                for (i, u) in uses[start..end].iter().enumerate() {
                    faces[i] = u.2;
                }
            }
            edge_faces.push(faces);
            for u in &uses[start..end] {
                face_edges[u.2 as usize][u.3 as usize] = e;
            }
            start = end;
        }
        drop(uses);
        // Vertex adjacency (CSR) and vertex-face incidence.
        let mut deg = try_filled(nv + 1, 0_u32)?;
        for ev in &edge_verts {
            deg[ev[0] as usize + 1] += 1;
            deg[ev[1] as usize + 1] += 1;
        }
        for i in 0..nv {
            deg[i + 1] += deg[i];
        }
        let adj_start = deg.clone();
        let mut fill = deg;
        let mut adj = try_filled(edge_verts.len() * 2, (0_u32, 0_u32))?;
        for (e, ev) in edge_verts.iter().enumerate() {
            for (a, b) in [(ev[0], ev[1]), (ev[1], ev[0])] {
                adj[fill[a as usize] as usize] = (b, e as u32);
                fill[a as usize] += 1;
            }
        }
        let mut vdeg = try_filled(nv + 1, 0_u32)?;
        for (f, t) in ids.iter().enumerate() {
            if degenerate[f] {
                continue;
            }
            for &v in t {
                vdeg[v as usize + 1] += 1;
            }
        }
        for i in 0..nv {
            vdeg[i + 1] += vdeg[i];
        }
        let vf_start = vdeg.clone();
        let mut vfill = vdeg;
        let mut vf = try_filled(vf_start[nv] as usize, 0_u32)?;
        for (f, t) in ids.iter().enumerate() {
            if degenerate[f] {
                continue;
            }
            for &v in t {
                vf[vfill[v as usize] as usize] = f as u32;
                vfill[v as usize] += 1;
            }
        }
        let mut area = try_filled(n, 0.0)?;
        let mut vec_area = try_filled(n, [0.0; 3])?;
        for f in 0..n {
            if degenerate[f] {
                continue;
            }
            let p = ids[f].map(|v| pos[v as usize]);
            let c = cross(sub(p[1], p[0]), sub(p[2], p[0])).map(|x| 0.5 * x);
            let a = norm(c);
            if !a.is_finite() {
                return Err(invalid("part", "nonfinite face area in the seed object"));
            }
            area[f] = a;
            vec_area[f] = c;
        }
        Ok(Self {
            object,
            mesh: o.mesh,
            pos,
            tri: ids,
            face_edges,
            edge_verts,
            edge_faces,
            edge_len,
            adj_start,
            adj,
            vf_start,
            vf,
            area,
            vec_area,
            degenerate,
            smoothed: std::cell::OnceCell::new(),
        })
    }

    fn faces(&self) -> usize {
        self.tri.len()
    }
    fn neighbours(&self, v: u32) -> &[(u32, u32)] {
        &self.adj[self.adj_start[v as usize] as usize..self.adj_start[v as usize + 1] as usize]
    }
    fn vertex_faces(&self, v: u32) -> &[u32] {
        &self.vf[self.vf_start[v as usize] as usize..self.vf_start[v as usize + 1] as usize]
    }
    /// The face across corner-edge k of f, when that edge is manifold.
    fn across(&self, f: u32, k: usize) -> Option<u32> {
        let e = self.face_edges[f as usize][k];
        if e == NONE {
            return None;
        }
        let [a, b] = self.edge_faces[e as usize];
        if a == NONE || b == NONE {
            return None;
        }
        Some(if a == f { b } else { a })
    }
    fn centroid(&self, f: u32) -> [f64; 3] {
        let p = self.tri[f as usize].map(|v| self.pos[v as usize]);
        std::array::from_fn(|k| (p[0][k] + p[1][k] + p[2][k]) / 3.0)
    }
    fn unit_normal(&self, f: u32) -> Option<[f64; 3]> {
        let a = self.area[f as usize];
        (a > 0.0).then(|| self.vec_area[f as usize].map(|x| x / a))
    }
    /// Vertex normals (area weighted) smoothed `k` times over the vertex graph.
    fn smoothed_normals(&self, k: usize) -> &Vec<[f64; 3]> {
        self.smoothed.get_or_init(|| {
            let nv = self.pos.len();
            let mut n = vec![[0.0; 3]; nv];
            for f in 0..self.faces() {
                if self.degenerate[f] {
                    continue;
                }
                for &v in &self.tri[f] {
                    for c in 0..3 {
                        n[v as usize][c] += self.vec_area[f][c];
                    }
                }
            }
            let unit = |v: [f64; 3]| {
                let l = norm(v);
                if l > 0.0 { v.map(|x| x / l) } else { v }
            };
            for v in n.iter_mut() {
                *v = unit(*v);
            }
            for _ in 0..k {
                let prev = n.clone();
                for v in 0..nv {
                    let mut s = prev[v];
                    for &(u, _) in self.neighbours(v as u32) {
                        for c in 0..3 {
                            s[c] += prev[u as usize][c];
                        }
                    }
                    n[v] = unit(s);
                }
            }
            n
        })
    }
}

// ------------------------------------------------------------------ sweep

#[derive(Copy, Clone, PartialEq)]
struct HeapItem(f64, u32);
impl Eq for HeapItem {}
impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.total_cmp(&self.0).then(other.1.cmp(&self.1))
    }
}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, Debug)]
struct Level {
    t: f64,
    area: f64,
    length: f64,
    loops: u32,
}
impl Level {
    fn score(&self) -> f64 {
        if self.area > 0.0 {
            self.length * self.length / (4.0 * std::f64::consts::PI * self.area)
        } else {
            f64::INFINITY
        }
    }
}

struct Sweep {
    origin: &'static str,
    source_face: u32,
    source_mm: [f64; 3],
    dist: Vec<f64>,
    component_area: f64,
    max_area: f64,
    bin: f64,
    dmax: f64,
    levels: Vec<Level>,
    /// Per-face mean corner distance (the region key), computed once per sweep.
    keys: std::cell::OnceCell<Vec<f64>>,
}

impl Sweep {
    fn keys(&self, g: &ObjectGraph) -> &[f64] {
        self.keys.get_or_init(|| {
            (0..g.faces())
                .map(|f| if g.degenerate[f] { f64::INFINITY } else { key(g, &self.dist, f) })
                .collect()
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct NeckAt {
    level: usize,
    method: &'static str,
    score: f64,
    rise: f64,
    confidence: f64,
}

fn face_dists(g: &ObjectGraph, dist: &[f64], f: usize) -> [f64; 3] {
    g.tri[f].map(|v| dist[v as usize])
}

/// Fraction of a triangle's area where the linear field is below t (corner values d).
fn below_fraction(d: [f64; 3], t: f64) -> f64 {
    let mut s = d;
    s.sort_by(f64::total_cmp);
    let [a, b, c] = s;
    if t <= a {
        0.0
    } else if t >= c {
        1.0
    } else if t <= b {
        if b > a && c > a {
            ((t - a) / (b - a)) * ((t - a) / (c - a))
        } else {
            0.0
        }
    } else if c > b && c > a {
        1.0 - ((c - t) / (c - a)) * ((c - t) / (c - b))
    } else {
        1.0
    }
}

/// Geodesic (vertex-graph) distances from the given sources.
fn distances(ctx: &mut Ctx<'_>, g: &ObjectGraph, sources: &[(u32, f64)]) -> ModelResult<Vec<f64>> {
    distances_blocked(ctx, g, sources, None)
}

/// Geodesic distances up to `limit` (farther vertices stay infinite).
fn distances_within(ctx: &mut Ctx<'_>, g: &ObjectGraph, sources: &[(u32, f64)], limit: f64) -> ModelResult<Vec<f64>> {
    let nv = g.pos.len();
    let mut dist = try_filled(nv, f64::INFINITY)?;
    let mut heap = BinaryHeap::new();
    for &(v, d0) in sources {
        if d0 < dist[v as usize] {
            dist[v as usize] = d0;
            heap.push(HeapItem(d0, v));
        }
    }
    while let Some(HeapItem(d, v)) = heap.pop() {
        ctx.budget.step(1)?;
        if d > dist[v as usize] {
            continue;
        }
        for &(u, e) in g.neighbours(v) {
            let nd = d + g.edge_len[e as usize];
            if nd <= limit && nd < dist[u as usize] {
                dist[u as usize] = nd;
                heap.push(HeapItem(nd, u));
            }
        }
    }
    Ok(dist)
}

/// Geodesic distances that never enter a `blocked` vertex (those stay infinite).
fn distances_blocked(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    sources: &[(u32, f64)],
    blocked: Option<&[bool]>,
) -> ModelResult<Vec<f64>> {
    let nv = g.pos.len();
    let open = |v: u32| blocked.is_none_or(|b| !b[v as usize]);
    let mut dist = try_filled(nv, f64::INFINITY)?;
    let mut heap = BinaryHeap::new();
    for &(v, d0) in sources {
        if open(v) && d0 < dist[v as usize] {
            dist[v as usize] = d0;
            heap.push(HeapItem(d0, v));
        }
    }
    while let Some(HeapItem(d, v)) = heap.pop() {
        ctx.budget.step(1)?;
        if d > dist[v as usize] {
            continue;
        }
        for &(u, e) in g.neighbours(v) {
            let nd = d + g.edge_len[e as usize];
            if nd < dist[u as usize] && open(u) {
                dist[u as usize] = nd;
                heap.push(HeapItem(nd, u));
            }
        }
    }
    Ok(dist)
}

fn sweep(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    origin: &'static str,
    source_face: u32,
    sources: &[(u32, f64)],
    profile: &PartProfile,
) -> ModelResult<Sweep> {
    let start = std::time::Instant::now();
    let out = sweep_inner(ctx, g, origin, source_face, sources, profile, None);
    *ctx.part_timings.entry("sweeps").or_default() += start.elapsed().as_secs_f64() * 1e3;
    out
}

fn sweep_inner(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    origin: &'static str,
    source_face: u32,
    sources: &[(u32, f64)],
    profile: &PartProfile,
    blocked: Option<&[bool]>,
) -> ModelResult<Sweep> {
    let nf = g.faces();
    let dist = distances_blocked(ctx, g, sources, blocked)?;
    // Component faces ordered by their highest corner distance.
    let mut order: Vec<(f64, u32)> = Vec::new();
    let mut component_area = 0.0;
    for f in 0..nf {
        if g.degenerate[f] {
            continue;
        }
        let d = face_dists(g, &dist, f);
        if d.iter().all(|x| x.is_finite()) {
            order.push((d[0].max(d[1]).max(d[2]), f as u32));
            component_area += g.area[f];
        }
    }
    ctx.budget.step(order.len() as u64)?;
    order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let max_area = profile.max_part_area_fraction * component_area;
    let mut acc = 0.0;
    let mut dmax = order.last().map_or(0.0, |x| x.0);
    for &(hi, f) in &order {
        acc += g.area[f as usize];
        if acc >= max_area {
            dmax = hi;
            break;
        }
    }
    let mut bin = profile.sweep.bin_area_scale * component_area.sqrt();
    let mut nb = if bin > 0.0 { (dmax / bin).floor() as usize } else { 0 };
    if nb > profile.sweep.max_bins {
        nb = profile.sweep.max_bins;
        bin = dmax / nb as f64;
    }
    let source_mm = g.centroid(source_face);
    if nb == 0 || !(bin > 0.0) {
        return Ok(Sweep {
            origin,
            source_face,
            source_mm,
            dist,
            component_area,
            max_area,
            bin,
            dmax,
            levels: Vec::new(),
            keys: std::cell::OnceCell::new(),
        });
    }
    let mut area = vec![0.0; nb + 1];
    let mut partial = vec![0.0; nb];
    let mut length = vec![0.0; nb];
    let mut pairs: Vec<(u32, u32, u32)> = Vec::new();
    for &(hi, f) in &order {
        ctx.budget.step(1)?;
        let fi = f as usize;
        let d = face_dists(g, &dist, fi);
        let lo = d[0].min(d[1]).min(d[2]);
        if lo >= dmax {
            continue;
        }
        let full = ((hi / bin).ceil() as usize).saturating_sub(1);
        if full < nb {
            area[full] += g.area[fi];
        }
        let first = (lo / bin).floor() as usize;
        for b in first..nb {
            let t = (b + 1) as f64 * bin;
            if t <= lo {
                continue;
            }
            if t >= hi {
                break;
            }
            ctx.budget.step(1)?;
            let p = g.tri[fi].map(|v| g.pos[v as usize]);
            let mut pts = [[0.0; 3]; 2];
            let mut eds = [NONE; 2];
            let mut m = 0;
            for k in 0..3 {
                let (a, c) = (k, (k + 1) % 3);
                if (d[a] < t) != (d[c] < t) && m < 2 {
                    let w = (t - d[a]) / (d[c] - d[a]);
                    pts[m] = std::array::from_fn(|i| p[a][i] + w * (p[c][i] - p[a][i]));
                    eds[m] = g.face_edges[fi][k];
                    m += 1;
                }
            }
            if m == 2 {
                length[b] += norm(sub(pts[1], pts[0]));
                pairs.push((b as u32, eds[0], eds[1]));
            }
            partial[b] += g.area[fi] * below_fraction(d, t);
        }
    }
    // `area` holds each full face at its first full level; `partial` the crossing faces.
    let levels = assemble_levels(ctx, g, &area, &partial, &length, &pairs, nb, bin)?;
    Ok(Sweep {
        origin,
        source_face,
        source_mm,
        dist,
        component_area,
        max_area,
        bin,
        dmax,
        levels,
        keys: std::cell::OnceCell::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn assemble_levels(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    full: &[f64],
    partial: &[f64],
    length: &[f64],
    pairs: &[(u32, u32, u32)],
    nb: usize,
    bin: f64,
) -> ModelResult<Vec<Level>> {
    let mut levels = Vec::with_capacity(nb);
    let mut acc = 0.0;
    // Loops per level: union-find over the crossed edges of that level.
    let mut sorted: Vec<(u32, u32, u32)> = pairs.to_vec();
    sorted.sort_unstable();
    let ne = g.edge_verts.len();
    let mut parent = try_filled(ne, NONE)?;
    let mut touched: Vec<u32> = Vec::new();
    let mut i = 0;
    for b in 0..nb {
        acc += full[b];
        let a = acc + partial[b];
        for &e in &touched {
            parent[e as usize] = NONE;
        }
        touched.clear();
        while i < sorted.len() && sorted[i].0 as usize == b {
            ctx.budget.step(1)?;
            let (_, x, y) = sorted[i];
            for e in [x, y] {
                if parent[e as usize] == NONE {
                    parent[e as usize] = e;
                    touched.push(e);
                }
            }
            let (rx, ry) = (find(&mut parent, x), find(&mut parent, y));
            if rx != ry {
                parent[rx as usize] = ry;
            }
            i += 1;
        }
        let mut loops = 0;
        for &e in &touched {
            if find(&mut parent, e) == e {
                loops += 1;
            }
        }
        levels.push(Level {
            t: (b + 1) as f64 * bin,
            area: a,
            length: length[b],
            loops,
        });
    }
    Ok(levels)
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let p = parent[x as usize];
        parent[x as usize] = parent[p as usize];
        x = p;
    }
    x
}

// ------------------------------------------------------------------ necks

fn valid_level(s: &Sweep, profile: &PartProfile, j: usize) -> bool {
    let l = &s.levels[j];
    l.loops == 1 && l.area <= s.max_area && j >= profile.sweep.min_part_bins
}

/// The first flare neck of a sweep searched from level `start`, and the level that confirmed it.
fn flare_from(s: &Sweep, profile: &PartProfile, start: usize) -> Option<(NeckAt, usize)> {
    let n = &profile.necks;
    let lv = &s.levels;
    let valid = |j: usize| valid_level(s, profile, j);
    let mut jmin: Option<usize> = None;
    for j in start..lv.len() {
        if !valid(j) {
            continue;
        }
        let sj = lv[j].score();
        match jmin {
            None => {
                jmin = Some(j);
                continue;
            }
            Some(m) if sj < lv[m].score() => {
                jmin = Some(j);
                continue;
            }
            _ => {}
        }
        let m = jmin.expect("set above");
        let sm = lv[m].score();
        if sj >= n.flare_ratio * sm
            && lv[j].length >= n.flare_length_ratio * lv[m].length
            && sm <= n.max_neck_score
        {
            let cut = (m..j)
                .filter(|&k| valid(k) && lv[k].score() <= sm * (1.0 + n.plateau_tolerance))
                .last()
                .unwrap_or(m);
            // Rise: the highest score before it falls back below the minimum.
            let mut peak = sj;
            for k in j..lv.len() {
                if !valid(k) {
                    continue;
                }
                if lv[k].score() < sm {
                    break;
                }
                peak = peak.max(lv[k].score());
            }
            let rise = peak / sm;
            let at = NeckAt {
                level: cut,
                method: "flare",
                score: sm,
                rise,
                confidence: (1.0 - 1.0 / rise).clamp(0.0, 1.0),
            };
            return Some((at, j));
        }
    }
    None
}

/// Flare necks that continue a flare neck outward along the same protrusion (used by the
/// canonical sweep of `settle`). A groove or ridge on a tapering protrusion (a spiral horn) is a
/// minimum of the level-curve score whose flare test is passed only by the protrusion's root
/// further on, so `necks` resumes beyond the root and never cuts there. After each flare cut,
/// once the score has fallen more than `necks.plateau_tolerance` below its running maximum (a
/// new descent, not noise on a rising flare), the flare search runs again from that level.
fn continuations(s: &Sweep, profile: &PartProfile, found: &[NeckAt]) -> Vec<NeckAt> {
    let n = &profile.necks;
    let lv = &s.levels;
    let mut out: Vec<NeckAt> = Vec::new();
    let mut queue: Vec<usize> = found.iter().filter(|x| x.method == "flare").map(|x| x.level).collect();
    let mut seen: std::collections::BTreeSet<usize> = found.iter().map(|x| x.level).collect();
    while let Some(cut) = queue.pop() {
        let mut peak = f64::NEG_INFINITY;
        let mut start = None;
        for k in cut + 1..lv.len() {
            if !valid_level(s, profile, k) {
                continue;
            }
            let sk = lv[k].score();
            if sk > peak {
                peak = sk;
            } else if sk < peak * (1.0 - n.plateau_tolerance) {
                start = Some(k);
                break;
            }
        }
        let Some(k0) = start else { continue };
        if let Some((at, _)) = flare_from(s, profile, k0) {
            if seen.insert(at.level) {
                out.push(at);
                queue.push(at.level);
            }
        }
    }
    out.sort_by_key(|x| x.level);
    out
}

fn necks(s: &Sweep, profile: &PartProfile) -> Vec<NeckAt> {
    let n = &profile.necks;
    let lv = &s.levels;
    let valid = |j: usize| valid_level(s, profile, j);
    let mut out: Vec<NeckAt> = Vec::new();
    // Flare necks: each search resumes past the level that confirmed the previous neck.
    let mut start = 0;
    while let Some((at, j)) = flare_from(s, profile, start) {
        out.push(at);
        start = j + 1;
    }
    // Constriction necks.
    let mut widest = 0.0_f64;
    let mut j = 0;
    while j < lv.len() {
        widest = widest.max(lv[j].length);
        if valid(j) && widest > 0.0 && lv[j].length <= n.constriction_ratio * widest {
            let next = (j + 1..lv.len()).find(|&k| lv[k].loops == 1);
            let settled = next.is_none_or(|k| lv[k].length >= lv[j].length * (1.0 - n.constriction_settle));
            if settled {
                // Kept even beside a flare neck: near-identical parts are merged later by Jaccard.
                out.push(NeckAt {
                    level: j,
                    method: "constriction",
                    score: lv[j].score(),
                    rise: widest / lv[j].length.max(f64::MIN_POSITIVE),
                    confidence: (1.0 - lv[j].length / widest).clamp(0.0, 1.0),
                });
                widest = lv[j].length;
            }
        }
        j += 1;
    }
    out.sort_by_key(|x| x.level);
    out
}

// ------------------------------------------------------------------ regions and refinement

#[derive(Clone)]
struct Region {
    faces: Vec<u32>,
    neck: Neck,
    contains: Vec<bool>,
}

fn key(g: &ObjectGraph, dist: &[f64], f: usize) -> f64 {
    let d = face_dists(g, dist, f);
    (d[0] + d[1] + d[2]) / 3.0
}

/// Faces reachable from `start` through manifold edges among faces where `inside` holds.
fn flood(g: &ObjectGraph, start: u32, inside: &[bool]) -> Vec<bool> {
    let mut seen = vec![false; g.faces()];
    if !inside[start as usize] {
        return seen;
    }
    let mut queue = VecDeque::from([start]);
    seen[start as usize] = true;
    while let Some(f) = queue.pop_front() {
        for k in 0..3 {
            if let Some(h) = g.across(f, k) {
                if inside[h as usize] && !seen[h as usize] {
                    seen[h as usize] = true;
                    queue.push_back(h);
                }
            }
        }
    }
    seen
}

fn edge_weight(g: &ObjectGraph, e: u32, profile: &RefineOptions) -> f64 {
    let len = g.edge_len[e as usize];
    let [f, h] = g.edge_faces[e as usize];
    if f == NONE || h == NONE {
        return len;
    }
    let ns = g.smoothed_normals(profile.normal_smoothing_iterations);
    let face_n = |x: u32| {
        let mut s = [0.0; 3];
        for &v in &g.tri[x as usize] {
            for c in 0..3 {
                s[c] += ns[v as usize][c];
            }
        }
        let l = norm(s);
        if l > 0.0 { s.map(|x| x / l) } else { s }
    };
    let (nf, nh) = (face_n(f), face_n(h));
    let (cf, ch) = (g.centroid(f), g.centroid(h));
    let dc = sub(cf, ch);
    let dd = dot(dc, dc);
    let kappa = if dd > 0.0 { dot(sub(nf, nh), dc) / dd } else { 0.0 };
    let mut w = 1.0 / (1.0 + profile.crease_length_mm * (-kappa).max(0.0));
    if kappa < 0.0 {
        if let (Some(rf), Some(rh)) = (g.unit_normal(f), g.unit_normal(h)) {
            let angle = dot(rf, rh).clamp(-1.0, 1.0).acos().to_degrees();
            if angle >= profile.sharp_crease_degrees {
                w *= profile.sharp_crease_weight;
            }
        }
    }
    len * w
}

fn region_metrics(g: &ObjectGraph, inside: &[bool], faces: &[u32]) -> (f64, [f64; 3], f64, [f64; 3], Option<[[f64; 3]; 2]>, u64, Vec<u32>) {
    // (area, vector area, perimeter, cut centroid, cut bounds, loops, cut vertices)
    let mut area = 0.0;
    let mut va = [0.0; 3];
    let mut per = 0.0;
    let mut cen = [0.0; 3];
    let mut bounds: Option<[[f64; 3]; 2]> = None;
    let mut cut_edges: Vec<u32> = Vec::new();
    for &f in faces {
        area += g.area[f as usize];
        for c in 0..3 {
            va[c] += g.vec_area[f as usize][c];
        }
        for k in 0..3 {
            if let Some(h) = g.across(f, k) {
                if !inside[h as usize] {
                    cut_edges.push(g.face_edges[f as usize][k]);
                }
            }
        }
    }
    let mut verts = Vec::new();
    for &e in &cut_edges {
        let [a, b] = g.edge_verts[e as usize];
        let (pa, pb) = (g.pos[a as usize], g.pos[b as usize]);
        let l = g.edge_len[e as usize];
        per += l;
        for c in 0..3 {
            cen[c] += l * 0.5 * (pa[c] + pb[c]);
        }
        for p in [pa, pb] {
            let bb = bounds.get_or_insert([p, p]);
            for c in 0..3 {
                bb[0][c] = bb[0][c].min(p[c]);
                bb[1][c] = bb[1][c].max(p[c]);
            }
        }
        verts.push(a);
        verts.push(b);
    }
    if per > 0.0 {
        cen = cen.map(|x| x / per);
    }
    verts.sort_unstable();
    verts.dedup();
    // Loops: components of cut edges over their vertices.
    let loops = {
        let mut idx = std::collections::HashMap::new();
        for (i, v) in verts.iter().enumerate() {
            idx.insert(*v, i as u32);
        }
        let mut parent: Vec<u32> = (0..verts.len() as u32).collect();
        for &e in &cut_edges {
            let [a, b] = g.edge_verts[e as usize];
            let (x, y) = (find(&mut parent, idx[&a]), find(&mut parent, idx[&b]));
            if x != y {
                parent[x as usize] = y;
            }
        }
        (0..verts.len() as u32).filter(|&i| find(&mut parent, i) == i).count() as u64
    };
    (area, va, per, cen, bounds, loops, verts)
}

#[allow(clippy::too_many_arguments)]
fn region_at(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    s: &Sweep,
    at: &NeckAt,
    profile: &PartProfile,
    refine_cut: bool,
) -> ModelResult<Option<Region>> {
    region_at_with(ctx, g, s, at, profile, refine_cut, profile.refine.max_band_faces, true)
}

#[allow(clippy::too_many_arguments)]
fn region_at_with(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    s: &Sweep,
    at: &NeckAt,
    profile: &PartProfile,
    refine_cut: bool,
    max_band_faces: usize,
    narrow: bool,
) -> ModelResult<Option<Region>> {
    let level = s.levels[at.level];
    let t = level.t;
    let nf = g.faces();
    let keys = s.keys(g);
    ctx.budget.step(nf as u64)?;
    let below: Vec<bool> = keys.iter().map(|k| *k <= t).collect();
    let start = s.source_face;
    if !below[start as usize] {
        return Ok(None);
    }
    let mut inside = flood(g, start, &below);
    let r_n = level.length / (2.0 * std::f64::consts::PI);
    let mut summary = RefineSummary {
        band_faces: 0,
        band_mm: 0.0,
        area_reward_per_mm: 0.0,
        moved_faces: 0,
        weighted_perimeter_mm: 0.0,
        skipped: None,
    };
    let rp = &profile.refine;
    if !refine_cut {
        summary.skipped = Some("level-curve cut (not yet refined)".into());
    } else if rp.enabled && r_n > 0.0 {
        let delta = rp.band_neck_radii * r_n;
        summary.band_mm = delta;
        let clock = std::time::Instant::now();
        let refined = refine(ctx, g, keys, &inside, start, t, delta, rp, max_band_faces, narrow);
        *ctx.part_timings.entry("refine").or_default() += clock.elapsed().as_secs_f64() * 1e3;
        match refined? {
            Refined::Done { inside: next, band, band_mm, lambda, weighted } => {
                summary.band_faces = band;
                summary.band_mm = band_mm;
                summary.area_reward_per_mm = lambda;
                summary.weighted_perimeter_mm = weighted;
                summary.moved_faces = inside
                    .iter()
                    .zip(&next)
                    .filter(|(a, b)| a != b)
                    .count() as u64;
                inside = next;
            }
            Refined::Skipped(why) => summary.skipped = Some(why),
        }
    } else if !rp.enabled {
        summary.skipped = Some("refinement disabled by profile".into());
    }
    Ok(make_region(g, inside, t, summary, s.max_area))
}

/// The region of `inside` with its cut measured; None when empty or larger than `max_area`.
fn make_region(g: &ObjectGraph, inside: Vec<bool>, level_mm: f64, summary: RefineSummary, max_area: f64) -> Option<Region> {
    let faces: Vec<u32> = (0..g.faces() as u32).filter(|&f| inside[f as usize]).collect();
    if faces.is_empty() {
        return None;
    }
    let (area, va, per, cen, bounds, loops, _) = region_metrics(g, &inside, &faces);
    let cross_section = norm(va);
    let neck = Neck {
        level_mm,
        perimeter_mm: per,
        cross_section_mm2: cross_section,
        equivalent_diameter_mm: (4.0 * cross_section / std::f64::consts::PI).sqrt(),
        radius_mm: per / (2.0 * std::f64::consts::PI),
        centroid_mm: cen,
        normal: (cross_section > 0.0).then(|| va.map(|x| x / cross_section)),
        bounds_mm: bounds,
        loops,
        refine: summary,
    };
    if area > max_area || area <= 0.0 {
        return None;
    }
    Some(Region { faces, neck, contains: inside })
}

/// Refine a found cut once more in a band centred on the cut itself (signed geodesic distance
/// from it) instead of on the sweep's level: a cut refined from a tilted level curve can keep
/// near-side faces that lay deeper than the band forced inside. Kept only when its
/// L^2 / (4 pi A) is no worse.
fn recentre(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    s: &Sweep,
    region: Region,
    profile: &PartProfile,
    max_band_faces: usize,
) -> ModelResult<Region> {
    let rp = &profile.refine;
    let (area, _, per, _, _, _, cut) = region_metrics(g, &region.contains, &region.faces);
    if !rp.enabled || cut.is_empty() || !(area > 0.0) {
        return Ok(region);
    }
    let delta = rp.band_neck_radii * per / (2.0 * std::f64::consts::PI);
    let sources: Vec<(u32, f64)> = cut.iter().map(|&v| (v, 0.0)).collect();
    let d = distances_within(ctx, g, &sources, 2.0 * delta)?;
    let nf = g.faces();
    ctx.budget.step(nf as u64)?;
    let keys: Vec<f64> = (0..nf)
        .map(|f| {
            if g.degenerate[f] {
                return f64::INFINITY;
            }
            let m = key(g, &d, f);
            if region.contains[f] { -m } else { m }
        })
        .collect();
    let start = s.source_face;
    let clock = std::time::Instant::now();
    let refined = refine(ctx, g, &keys, &region.contains, start, 0.0, delta, rp, max_band_faces, false);
    *ctx.part_timings.entry("refine").or_default() += clock.elapsed().as_secs_f64() * 1e3;
    let Refined::Done { inside, band, band_mm, lambda, weighted } = refined? else {
        return Ok(region);
    };
    let mut summary = region.neck.refine.clone();
    summary.moved_faces += region.contains.iter().zip(&inside).filter(|(a, b)| a != b).count() as u64;
    summary.band_faces = band;
    summary.band_mm = band_mm;
    summary.area_reward_per_mm = lambda;
    summary.weighted_perimeter_mm = weighted;
    let Some(next) = make_region(g, inside, region.neck.level_mm, summary, s.max_area) else {
        return Ok(region);
    };
    let score = |r: &Region| {
        let a: f64 = r.faces.iter().map(|&f| g.area[f as usize]).sum();
        r.neck.perimeter_mm * r.neck.perimeter_mm / (4.0 * std::f64::consts::PI * a)
    };
    if next.neck.loops == 1 && next.contains[start as usize] && score(&next) <= score(&region) {
        Ok(next)
    } else {
        Ok(region)
    }
}

enum Refined {
    Done { inside: Vec<bool>, band: u64, band_mm: f64, lambda: f64, weighted: f64 },
    Skipped(String),
}

#[allow(clippy::too_many_arguments)]
fn refine(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    keys: &[f64],
    initial: &[bool],
    start: u32,
    t: f64,
    delta: f64,
    rp: &RefineOptions,
    max_band_faces: usize,
    narrow: bool,
) -> ModelResult<Refined> {
    let nf = g.faces();
    // Band: faces reachable from the initial region through faces with key < t + delta.
    // A band larger than max_band_faces is narrowed in proportion (once), so a broad part (a
    // whole tail) keeps a bounded refinement cost; the narrowing is reported.
    let mut delta = delta;
    let mut narrowed = false;
    let (reach, node, band) = loop {
        let near: Vec<bool> = keys.iter().map(|k| *k < t + delta).collect();
        let reach = flood(g, start, &near);
        let mut node = vec![NONE; nf];
        let mut band: Vec<u32> = Vec::new();
        for f in 0..nf {
            if reach[f] && keys[f] > t - delta {
                node[f] = band.len() as u32 + 2;
                band.push(f as u32);
            }
        }
        if band.len() <= max_band_faces {
            break (reach, node, band);
        }
        if narrowed || !narrow {
            return Ok(Refined::Skipped(format!(
                "band of {} faces exceeds max_band_faces {}",
                band.len(),
                max_band_faces
            )));
        }
        delta *= 0.9 * max_band_faces as f64 / band.len() as f64;
        narrowed = true;
    };
    if band.is_empty() {
        return Ok(Refined::Skipped("empty band".into()));
    }
    // Inner (source) faces: initial region below the band. Everything else outside the band is sink.
    let inner = |f: usize| initial[f] && keys[f] <= t - delta;
    ctx.budget
        .charge(band.len() as u64 * 160, "max_bytes")?;
    let mut base = FlowGraph::new(band.len() + 2);
    let mut weights: Vec<(u32, f64)> = Vec::new(); // (edge, weighted length) for band-touching edges
    for &f in &band {
        ctx.budget.step(1)?;
        for k in 0..3 {
            let Some(h) = g.across(f, k) else { continue };
            let e = g.face_edges[f as usize][k];
            let w = edge_weight(g, e, rp);
            weights.push((e, w));
            let a = node[f as usize];
            if node[h as usize] != NONE {
                if f < h {
                    base.add(a, node[h as usize], w);
                }
            } else if inner(h as usize) && reach[h as usize] {
                base.add(0, a, w);
            } else {
                base.add(a, 1, w);
            }
        }
    }
    weights.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    weights.dedup_by_key(|x| x.0);
    let weight_of = |e: u32| -> f64 {
        weights
            .binary_search_by_key(&e, |x| x.0)
            .map(|i| weights[i].1)
            .unwrap_or(g.edge_len[e as usize])
    };
    // Dinkelbach on W^2/A: maximise area reward lambda = W/(2A) of the current cut.
    let measure = |inside: &[bool]| -> (f64, f64) {
        let mut a = 0.0;
        let mut w = 0.0;
        for f in 0..nf {
            if !inside[f] {
                continue;
            }
            a += g.area[f];
            for k in 0..3 {
                if let Some(h) = g.across(f as u32, k) {
                    if !inside[h as usize] {
                        w += weight_of(g.face_edges[f][k]);
                    }
                }
            }
        }
        (w, a)
    };
    let mut current = initial.to_vec();
    let (mut w, mut a) = measure(&current);
    let mut lambda = if a > 0.0 { w / (2.0 * a) } else { 0.0 };
    for _ in 0..rp.area_reward_iterations.max(1) {
        ctx.budget.check()?;
        let mut fg = base.clone();
        for (i, &f) in band.iter().enumerate() {
            fg.add(0, i as u32 + 2, lambda * g.area[f as usize]);
        }
        ctx.budget.step(fg.edges.len() as u64)?;
        let source_side = fg.min_cut(&mut ctx.budget)?;
        let mut next = vec![false; nf];
        for f in 0..nf {
            next[f] = if node[f] != NONE {
                source_side[node[f] as usize]
            } else {
                inner(f) && reach[f]
            };
        }
        // The seed face stays inside (a band whose source side lost it would empty the part).
        let mut next = next;
        next[start as usize] = true;
        let next = flood(g, start, &next);
        let (w2, a2) = measure(&next);
        let lambda2 = if a2 > 0.0 { w2 / (2.0 * a2) } else { 0.0 };
        let converged = next == current;
        current = next;
        w = w2;
        a = a2;
        if converged || (lambda2 - lambda).abs() <= 1e-12 * lambda.abs().max(1.0) {
            lambda = lambda2;
            break;
        }
        lambda = lambda2;
    }
    let _ = a;
    Ok(Refined::Done { inside: current, band: band.len() as u64, band_mm: delta, lambda, weighted: w })
}

/// Dinic maximum flow on f64 capacities; node 0 is the source and node 1 the sink.
#[derive(Clone)]
struct FlowGraph {
    head: Vec<u32>,
    edges: Vec<(u32, u32, f64)>, // (to, next, residual capacity)
}
impl FlowGraph {
    fn new(n: usize) -> Self {
        Self { head: vec![NONE; n], edges: Vec::new() }
    }
    /// Undirected capacity c between a and b (two arcs of capacity c each).
    fn add(&mut self, a: u32, b: u32, c: f64) {
        if !(c > 0.0) || a == b {
            return;
        }
        let i = self.edges.len() as u32;
        self.edges.push((b, self.head[a as usize], c));
        self.head[a as usize] = i;
        self.edges.push((a, self.head[b as usize], if a == 0 { 0.0 } else { c }));
        self.head[b as usize] = i + 1;
    }
    /// Source side of a minimum cut (nodes reachable from 0 in the final residual graph).
    fn min_cut(&mut self, budget: &mut super::Budget) -> ModelResult<Vec<bool>> {
        let n = self.head.len();
        let eps = 1e-12;
        let mut level = vec![-1_i64; n];
        let mut it = vec![NONE; n];
        loop {
            level.iter_mut().for_each(|l| *l = -1);
            level[0] = 0;
            let mut q = VecDeque::from([0_u32]);
            while let Some(v) = q.pop_front() {
                let mut e = self.head[v as usize];
                while e != NONE {
                    budget.step(1)?;
                    let (to, next, cap) = self.edges[e as usize];
                    if cap > eps && level[to as usize] < 0 {
                        level[to as usize] = level[v as usize] + 1;
                        q.push_back(to);
                    }
                    e = next;
                }
            }
            if level[1] < 0 {
                break;
            }
            it.copy_from_slice(&self.head);
            // Iterative DFS augmenting paths, resuming each search after the saturated arc.
            let mut resume: Option<Vec<u32>> = None;
            loop {
                let mut path: Vec<u32> = resume.take().unwrap_or_default(); // edge indices
                let mut v = path.last().map_or(0_u32, |&e| self.edges[e as usize].0);
                let found = loop {
                    if v == 1 {
                        break true;
                    }
                    let mut advanced = false;
                    while it[v as usize] != NONE {
                        budget.step(1)?;
                        let e = it[v as usize];
                        let (to, next, cap) = self.edges[e as usize];
                        if cap > eps && level[to as usize] == level[v as usize] + 1 {
                            path.push(e);
                            v = to;
                            advanced = true;
                            break;
                        }
                        it[v as usize] = next;
                    }
                    if !advanced {
                        if v == 0 {
                            break false;
                        }
                        // Dead end: retreat and skip the arc that led here.
                        level[v as usize] = -1;
                        let e = path.pop().expect("non-source node has an entering arc");
                        let from = self.edges[(e ^ 1) as usize].0;
                        it[from as usize] = self.edges[e as usize].1;
                        v = from;
                    }
                };
                if !found {
                    break;
                }
                let push = path
                    .iter()
                    .map(|&e| self.edges[e as usize].2)
                    .fold(f64::INFINITY, f64::min);
                for &e in &path {
                    self.edges[e as usize].2 -= push;
                    self.edges[(e ^ 1) as usize].2 += push;
                }
                // Resume from the tail of the first saturated arc: the prefix stays usable.
                let cut = path.iter().position(|&e| self.edges[e as usize].2 <= eps).unwrap_or(0);
                path.truncate(cut);
                resume = Some(path);
            }
        }
        let mut side = vec![false; n];
        side[0] = true;
        let mut q = VecDeque::from([0_u32]);
        while let Some(v) = q.pop_front() {
            let mut e = self.head[v as usize];
            while e != NONE {
                let (to, next, cap) = self.edges[e as usize];
                if cap > eps && !side[to as usize] {
                    side[to as usize] = true;
                    q.push_back(to);
                }
                e = next;
            }
        }
        Ok(side)
    }
}

// ------------------------------------------------------------------ tips

/// Distance maxima (vertices) within `limit` whose superlevel-set persistence is at least
/// `min_persistence`, nearest first.
fn tips(ctx: &mut Ctx<'_>, g: &ObjectGraph, dist: &[f64], limit: f64, min_persistence: f64) -> ModelResult<Vec<(u32, f64)>> {
    let nv = g.pos.len();
    let far = nv as u32;
    let mut order: Vec<u32> = (0..nv as u32)
        .filter(|&v| dist[v as usize] <= limit)
        .collect();
    ctx.budget.step(order.len() as u64)?;
    order.sort_unstable_by(|&a, &b| dist[b as usize].total_cmp(&dist[a as usize]).then(a.cmp(&b)));
    let mut parent: Vec<u32> = (0..=nv as u32).collect();
    let top: Vec<u32> = (0..=nv as u32).collect(); // component maximum vertex (root keeps its own)
    let mut active = vec![false; nv];
    let peak = |v: u32, dist: &[f64]| if v == far { f64::INFINITY } else { dist[v as usize] };
    let mut out: Vec<(u32, f64)> = Vec::new();
    for &v in &order {
        ctx.budget.step(1)?;
        active[v as usize] = true;
        for &(u, _) in g.neighbours(v) {
            let other = if active[u as usize] {
                u
            } else if dist[u as usize] > limit && dist[u as usize].is_finite() {
                far
            } else {
                continue;
            };
            let (ra, rb) = (find(&mut parent, v), find(&mut parent, other));
            if ra == rb {
                continue;
            }
            let (ta, tb) = (top[ra as usize], top[rb as usize]);
            let (young, old) = if peak(ta, dist) < peak(tb, dist) || (peak(ta, dist) == peak(tb, dist) && ta > tb) {
                (ra, rb)
            } else {
                (rb, ra)
            };
            let yt = top[young as usize];
            if yt != far && yt != v {
                let pers = dist[yt as usize] - dist[v as usize];
                if pers >= min_persistence {
                    out.push((yt, pers));
                }
            }
            parent[young as usize] = old;
        }
    }
    // A component never merged with the far region keeps its maximum (whole explored region).
    out.sort_by(|a, b| dist[a.0 as usize].total_cmp(&dist[b.0 as usize]).then(a.0.cmp(&b.0)));
    out.dedup_by_key(|x| x.0);
    Ok(out)
}

/// Persistent maxima (vertex, persistence) of the geodesic distance from the vertex nearest
/// the area centroid of the seed's connected surface, nearest to the seed first (the global
/// maximum included, with infinite persistence).
fn global_tips(ctx: &mut Ctx<'_>, g: &ObjectGraph, seed_sweep: &Sweep, min_persistence: f64) -> ModelResult<Vec<(u32, f64)>> {
    let mut acc = [0.0; 3];
    let mut area = 0.0;
    for f in 0..g.faces() {
        if g.degenerate[f] || !face_dists(g, &seed_sweep.dist, f).iter().all(|d| d.is_finite()) {
            continue;
        }
        let c = g.centroid(f as u32);
        for k in 0..3 {
            acc[k] += g.area[f] * c[k];
        }
        area += g.area[f];
    }
    ctx.budget.step(g.faces() as u64)?;
    if !(area > 0.0) {
        return Ok(Vec::new());
    }
    let centroid = acc.map(|x| x / area);
    let mut centre: Option<(f64, u32)> = None;
    for v in 0..g.pos.len() {
        if !seed_sweep.dist[v].is_finite() {
            continue;
        }
        let d = norm(sub(g.pos[v], centroid));
        if centre.is_none_or(|(b, _)| d < b) {
            centre = Some((d, v as u32));
        }
    }
    ctx.budget.step(g.pos.len() as u64)?;
    let Some((_, c)) = centre else { return Ok(Vec::new()) };
    let from_centre = distances(ctx, g, &[(c, 0.0)])?;
    let mut out: Vec<(u32, f64)> = tips(ctx, g, &from_centre, f64::INFINITY, min_persistence)?;
    let top = (0..g.pos.len())
        .filter(|&v| from_centre[v].is_finite())
        .max_by(|&a, &b| from_centre[a].total_cmp(&from_centre[b]).then(b.cmp(&a)));
    if let Some(t) = top {
        if !out.iter().any(|x| x.0 == t as u32) {
            out.push((t as u32, f64::INFINITY));
        }
    }
    out.sort_by(|a, b| {
        seed_sweep.dist[a.0 as usize].total_cmp(&seed_sweep.dist[b.0 as usize]).then(a.0.cmp(&b.0))
    });
    Ok(out)
}

// ------------------------------------------------------------------ query entry

#[derive(Clone)]
struct Cand {
    origin: &'static str,
    source_mm: [f64; 3],
    level_index: usize,
    at: NeckAt,
    region: Region,
    length_mm: f64,
    /// The cut is already the refined minimum cut (probe parts, blocked apex parts).
    refined: bool,
}

/// |a and b| / max(|a|, |b|) of two sorted face lists.
fn mutual_overlap(a: &[u32], b: &[u32]) -> f64 {
    let n = a.len().max(b.len());
    if n == 0 {
        return 1.0;
    }
    let (mut i, mut j, mut both) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                both += 1;
                i += 1;
                j += 1;
            }
        }
    }
    both as f64 / n as f64
}

fn jaccard(a: &[u32], b: &[u32]) -> f64 {
    let (mut i, mut j, mut both) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                both += 1;
                i += 1;
                j += 1;
            }
        }
    }
    let union = a.len() + b.len() - both;
    if union == 0 { 1.0 } else { both as f64 / union as f64 }
}

fn round6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

pub(super) fn evaluate(
    ctx: &mut Ctx<'_>,
    seed: FaceRef,
    policy: Connectivity,
    choose: Option<usize>,
    profile: Option<&PartProfile>,
) -> ModelResult<FaceSet> {
    let started = std::time::Instant::now();
    let (profile, profile_source) = match profile {
        Some(p) => {
            p.validate()?;
            (p.clone(), "request")
        }
        None => (PartProfile::default_profile(), "embedded"),
    };
    super::check_face(ctx.asset, seed).map_err(|mut e| {
        e.code = "selection_invalid_seed".into();
        e
    })?;
    let g = ctx.part_graph(seed.object, policy)?;
    // Working buffers are transient (one sweep, one region and one refinement alive at a time,
    // plus the seed sweep and the candidate memberships): charge their peak once, up front.
    let (nv, nf) = (g.pos.len() as u64, g.faces() as u64);
    ctx.budget.charge(
        nv.saturating_mul(PEAK_BYTES_PER_VERTEX)
            .saturating_add(nf.saturating_mul(PEAK_BYTES_PER_FACE + profile.seeds.max_candidates as u64 + 2)),
        "max_bytes",
    )?;
    if g.degenerate[seed.face] {
        return Err(error(
            "selection_invalid_seed",
            "part.seed",
            "the seed face has repeated vertices and no area",
            2,
        ));
    }
    let seed_face = seed.face as u32;
    let c = g.centroid(seed_face);
    let sources: Vec<(u32, f64)> = g.tri[seed.face]
        .iter()
        .map(|&v| (v, norm(sub(g.pos[v as usize], c))))
        .collect();
    let seed_sweep = sweep(ctx, &g, "seed", seed_face, &sources, &profile)?;
    let mut sweeps = Vec::new();
    let mut cands: Vec<Cand> = Vec::new();
    let seed_necks = necks(&seed_sweep, &profile);
    for (i, at) in seed_necks.iter().enumerate() {
        if let Some(region) = region_at(ctx, &g, &seed_sweep, at, &profile, false)? {
            cands.push(Cand {
                origin: "seed",
                source_mm: seed_sweep.source_mm,
                level_index: i,
                at: *at,
                length_mm: seed_sweep.levels[at.level].t,
                region,
                refined: false,
            });
        }
    }
    sweeps.push(summary(&seed_sweep, seed_necks.len()));
    // Tips the seed sweep reached before its first neck (or within its explored region).
    let limit = seed_necks
        .first()
        .map_or(seed_sweep.dmax, |n| seed_sweep.levels[n.level].t);
    // Major tips (persistent maxima, nearest first) and near tips (any local maximum close to
    // the seed): a short, wide protrusion (a horn stub) has little persistence seen from a
    // seed on its side or beside its root, but its tip is still the nearest maximum.
    let scale = seed_sweep.component_area.sqrt();
    let near_min = profile.seeds.near_tip_persistence_area_scale * scale;
    let all = tips(ctx, &g, &seed_sweep.dist, limit, near_min)?;
    let major_min = profile.seeds.tip_persistence_area_scale * scale;
    let mut tip_list: Vec<(u32, &'static str)> = all
        .iter()
        .filter(|(_, p)| *p >= major_min)
        .map(|(v, _)| (*v, "tip"))
        .take(profile.seeds.max_tips)
        .collect();
    let near_radius = profile.seeds.near_tip_radius_area_scale * scale;
    for &(v, _) in &all {
        if tip_list.len() >= profile.seeds.max_tips + profile.seeds.max_near_tips {
            break;
        }
        if seed_sweep.dist[v as usize] <= near_radius && !tip_list.iter().any(|t| t.0 == v) {
            tip_list.push((v, "tip"));
        }
    }
    // Global tips: persistent maxima of the distance from the object's centre. A protrusion's
    // far end seen from a seed deep inside it (a tail's end from its curl) is not a maximum of
    // the seed's own distance, but it is one of the distance from the body.
    let global: Vec<(u32, f64)> = if profile.seeds.max_global_tips > 0 || profile.seeds.junction_tips > 0 || profile.settle.enabled {
        global_tips(ctx, &g, &seed_sweep, near_min)?
    } else {
        Vec::new()
    };
    {
        let mut added = 0;
        for &(v, p) in &global {
            if p < major_min {
                continue;
            }
            if added >= profile.seeds.max_global_tips {
                break;
            }
            let d = seed_sweep.dist[v as usize];
            if !(d <= seed_sweep.dmax) {
                continue;
            }
            // Skip a global tip next to one already swept (the same protrusion end).
            if tip_list.iter().any(|t| norm(sub(g.pos[t.0 as usize], g.pos[v as usize])) <= near_radius) {
                continue;
            }
            tip_list.push((v, "global_tip"));
            added += 1;
        }
    }
    for &(v, origin) in &tip_list {
        let face = g.vertex_faces(v).iter().copied().min().unwrap_or(seed_face);
        let s = sweep(ctx, &g, origin, face, &[(v, 0.0)], &profile)?;
        let ns = necks(&s, &profile);
        for (i, at) in ns.iter().enumerate() {
            if let Some(region) = region_at(ctx, &g, &s, at, &profile, false)? {
                cands.push(Cand {
                    origin,
                    source_mm: g.pos[v as usize],
                    level_index: i,
                    at: *at,
                    length_mm: s.levels[at.level].t,
                    region,
                    refined: false,
                });
            }
        }
        sweeps.push(SweepSummary { source_mm: g.pos[v as usize], ..summary(&s, ns.len()) });
    }
    // Each distinct part is swept once more from its own apex (the vertex farthest from its
    // neck), so a seed or tip off the axis does not tilt the cut; the apex neck closest in size
    // replaces it when it is the same part (Jaccard >= 0.5). Cuts are refined once, at the end.
    // Ranking uses these level-curve parts; only the chosen part's cut is refined (below).
    let cands = dedupe(cands, profile.seeds.dedupe_jaccard);
    let mut swept = Vec::with_capacity(cands.len());
    for mut cand in cands {
        apex_resweep(ctx, &g, &mut cand, &profile, false, 1)?;
        swept.push(cand);
    }
    let mut kept = dedupe(swept, profile.seeds.dedupe_jaccard);
    // Seed relations.
    struct Rel {
        contains: bool,
        to_neck: Option<f64>,
        junction: bool,
    }
    let relate = |k: &Cand| -> Rel {
        {
            let contains = k.region.contains[seed.face];
            let (_, _, _, _, _, _, verts) = region_metrics(&g, &k.region.contains, &k.region.faces);
            let to_neck = verts
                .iter()
                .map(|&v| seed_sweep.dist[v as usize])
                .filter(|d| d.is_finite())
                .fold(None, |m: Option<f64>, d| Some(m.map_or(d, |m| m.min(d))));
            let reach = (profile.seeds.junction_neck_radii * k.region.neck.radius_mm)
                .min(profile.seeds.junction_length_fraction * k.length_mm);
            let junction = to_neck.is_some_and(|d| d <= reach);
            Rel { contains, to_neck, junction }
        }
    };
    // A seed beside a part it is not inside (a tail curl resting on a leg): sweep again from
    // the seed with those parts blocked, so the seed's own part is not hidden behind them.
    if profile.seeds.junction_resweep && !kept.iter().any(|k| k.region.contains[seed.face]) {
        let beside: Vec<usize> = (0..kept.len()).filter(|&i| relate(&kept[i]).junction).collect();
        if !beside.is_empty() {
            let mut blocked = try_filled(g.pos.len(), false)?;
            for &i in &beside {
                for &f in &kept[i].region.faces {
                    for &v in &g.tri[f as usize] {
                        blocked[v as usize] = true;
                    }
                }
            }
            for &(v, _) in &sources {
                blocked[v as usize] = false;
            }
            let clock = std::time::Instant::now();
            let s = sweep_inner(ctx, &g, "seed_blocked", seed_face, &sources, &profile, Some(&blocked));
            *ctx.part_timings.entry("sweeps").or_default() += clock.elapsed().as_secs_f64() * 1e3;
            let s = s?;
            let ns = necks(&s, &profile);
            let mut found = Vec::new();
            for (i, at) in ns.iter().enumerate() {
                if let Some(region) = region_at(ctx, &g, &s, at, &profile, false)? {
                    let cand = Cand {
                        origin: "seed_blocked",
                        source_mm: s.source_mm,
                        level_index: i,
                        at: *at,
                        length_mm: s.levels[at.level].t,
                        region,
                        refined: false,
                    };
                    // Seen from its own apex (the neighbours still blocked) the part's nested
                    // necks are clean; every apex part that contains the seed is a candidate
                    // (the smallest ranks first), its cut refined in that blocked sweep.
                    let apex = apex_of(ctx, &g, &cand.region)?;
                    let mut nested = match apex {
                        Some(v) => parts_from(ctx, &g, &cand, v, &profile, seed.face, &blocked)?,
                        None => Vec::new(),
                    };
                    // The global tips inside the part are its other ends (an apex taken from a
                    // tilted first cut can sit on the wrong side of a broad part); each is swept
                    // the same way, strongest first.
                    let mut inside: Vec<(u32, f64)> = global
                        .iter()
                        .copied()
                        .filter(|&(v, _)| Some(v) != apex && g.vertex_faces(v).iter().any(|&f| cand.region.contains[f as usize]))
                        .collect();
                    inside.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                    for &(v, _) in inside.iter().take(profile.seeds.junction_tips) {
                        nested.extend(parts_from(ctx, &g, &cand, v, &profile, seed.face, &blocked)?);
                    }
                    if nested.is_empty() {
                        found.push(cand);
                    } else {
                        found.extend(nested);
                    }
                }
            }
            drop(blocked);
            sweeps.push(summary(&s, ns.len()));
            // The seed's own part is on the other side of the junction, at the scale of the
            // parts beside it; a ripple next to the seed is not that part.
            let area_of = |c: &Cand| c.region.faces.iter().map(|&f| g.area[f as usize]).sum::<f64>();
            let smallest_beside = beside.iter().map(|&i| area_of(&kept[i])).fold(f64::INFINITY, f64::min);
            found.retain(|c| area_of(c) >= profile.seeds.junction_min_area_ratio * smallest_beside);
            kept.extend(found);
            kept = dedupe(kept, profile.seeds.dedupe_jaccard);
        }
    }
    // Fallback: no level-curve part contains the seed, so probe the seed sweep with refined
    // cuts (a broad or tilted protrusion whose level curves never form a neck).
    let mut chain_cache: ChainCache = Vec::new();
    let mut direct = false;
    if profile.probe.enabled && profile.settle.enabled && !kept.iter().any(|k| k.region.contains[seed.face]) {
        // A seed at a protrusion's tip: settle straight from the most persistent global tip near
        // it (the source settling would move to anyway) instead of probing the seed's own sweep
        // first. Seeds farther from a tip take the seed-sweep probes below.
        let reach = profile.settle.direct_tip_area_scale * scale;
        let tip = global
            .iter()
            .copied()
            .filter(|&(v, _)| seed_sweep.dist[v as usize] <= reach)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)));
        if let Some((v, _)) = tip {
            let out = tip_chain(ctx, &g, v, &profile, seed.face)?;
            if let Some(c) = out.0.iter().find(|c| c.region.contains[seed.face]) {
                kept.push(c.clone());
                kept = dedupe(kept, profile.seeds.dedupe_jaccard);
                direct = true;
            }
            chain_cache.push((v, out.0, out.1));
        }
    }
    if profile.probe.enabled && !direct && !kept.iter().any(|k| k.region.contains[seed.face]) {
        let clock = std::time::Instant::now();
        let probed = probe_neck(ctx, &g, &seed_sweep, &profile);
        *ctx.part_timings.entry("probes").or_default() += clock.elapsed().as_secs_f64() * 1e3;
        let (hit, probes) = probed?;
        if let Some((at, region)) = hit {
            kept.push(Cand {
                origin: "seed",
                source_mm: seed_sweep.source_mm,
                level_index: seed_necks.len(),
                at,
                length_mm: seed_sweep.levels[at.level].t,
                region,
                refined: true,
            });
            kept = dedupe(kept, profile.seeds.dedupe_jaccard);
        }
        sweeps[0].probes = Some(probes);
    }
    let mut rels: Vec<Rel> = kept.iter().map(&relate).collect();
    let by_size = |kept: &[Cand], rels: &[Rel]| -> Vec<usize> {
        let mut v: Vec<usize> = (0..kept.len()).filter(|&i| rels[i].contains).collect();
        v.sort_by(|&a, &b| kept[a].region.faces.len().cmp(&kept[b].region.faces.len()).then(a.cmp(&b)));
        v
    };
    let mut containing = by_size(&kept, &rels);
    let mut adjacent: Vec<usize> = (0..kept.len()).filter(|&i| !rels[i].contains && rels[i].junction).collect();
    let mut primary = containing.first().copied();
    let mut ambiguous = !adjacent.is_empty() || primary.is_some_and(|p| rels[p].junction);
    // Settle the seed's part from its canonical source, so the cut does not depend on where on
    // the part the seed fell (run for `choose` too, so ranks stay the same).
    let mut settle_summary: Option<SettleSummary> = None;
    let mut settled_by: Option<&'static str> = None;
    if profile.settle.enabled && !ambiguous {
        if let Some(p) = primary {
            // Settle against the part's refined cut, not its raw level curve (which can run
            // through the body beside the part and so overlap the canonical part poorly).
            if !kept[p].refined {
                if apex_resweep(ctx, &g, &mut kept[p], &profile, true, 2)? && kept[p].region.neck.refine.skipped.is_none() {
                    kept[p].refined = true;
                } else {
                    kept[p].region.neck.refine.skipped =
                        Some("refinement found no matching apex part; level-curve cut kept".into());
                }
                rels[p] = relate(&kept[p]);
            }
            let clock = std::time::Instant::now();
            // Settling has its own work bound: when it runs out the seed's part is kept (and the
            // report says so) rather than the query failing.
            let saved = (ctx.budget.max_steps, ctx.budget.steps_field);
            let cap = ctx.budget.steps.saturating_add(profile.settle.max_work_steps);
            if cap < saved.0 {
                ctx.budget.max_steps = cap;
                ctx.budget.steps_field = "settle.max_work_steps";
            }
            let out = settle(ctx, &g, &kept[p], &global, &profile, seed.face, &mut chain_cache);
            (ctx.budget.max_steps, ctx.budget.steps_field) = saved;
            *ctx.part_timings.entry("settle").or_default() += clock.elapsed().as_secs_f64() * 1e3;
            let (mut chain, chosen_k, summary) = match out {
                Err(e) if e.code == "selection_budget_exceeded" && e.field.as_deref() == Some("settle.max_work_steps") => {
                    let summary = SettleSummary {
                        source_mm: kept[p].source_mm,
                        passes: 0,
                        tapered: false,
                        chain: Vec::new(),
                        probes: None,
                        matched: None,
                        chosen: None,
                        match_overlap: None,
                        outcome: format!(
                            "settling stopped at settle.max_work_steps ({}); the seed's part is kept and its cut may depend on the seed",
                            profile.settle.max_work_steps
                        ),
                    };
                    (Vec::new(), None, summary)
                }
                other => other?,
            };
            if let Some(k) = chosen_k {
                settled_by = Some(if summary.tapered { "taper_root" } else { "settled" });
                // The settled part first, then the other chain parts (refined), then the earlier
                // candidates that are not the same part as one of these.
                let first = chain.remove(k);
                let mut next: Vec<Cand> = vec![first];
                let old: Vec<Cand> = kept.drain(..).enumerate().filter(|(i, _)| *i != p).map(|(_, c)| c).collect();
                for c in chain.into_iter().chain(old) {
                    if next.iter().any(|x| jaccard(&x.region.faces, &c.region.faces) >= profile.seeds.dedupe_jaccard) {
                        continue;
                    }
                    next.push(c);
                }
                kept = next;
                rels = kept.iter().map(&relate).collect();
                containing = by_size(&kept, &rels);
                containing.retain(|&i| i != 0);
                containing.insert(0, 0);
                adjacent = (0..kept.len()).filter(|&i| !rels[i].contains && rels[i].junction).collect();
                primary = rels[0].contains.then_some(0);
                ambiguous = !adjacent.is_empty() || rels[0].junction || primary.is_none();
            }
            settle_summary = Some(summary);
        }
    }
    // Ranking: the smallest containing part first, then larger enclosing ones; an ambiguous seed
    // then lists the parts beside it (nearest neck first); then the rest.
    let mut order: Vec<usize> = Vec::new();
    if ambiguous {
        // Parts containing the seed first (smallest first, as for an unambiguous seed), then the
        // parts beside it, nearest neck (in neck radii) first.
        order.extend(containing.iter().copied());
        let mut beside = adjacent.clone();
        let depth = |i: usize| {
            let r = kept[i].region.neck.radius_mm.max(f64::MIN_POSITIVE);
            rels[i].to_neck.unwrap_or(0.0) / r
        };
        beside.sort_by(|&a, &b| depth(a).total_cmp(&depth(b)).then(kept[a].region.faces.len().cmp(&kept[b].region.faces.len())).then(a.cmp(&b)));
        order.extend(beside);
    } else {
        order.extend(containing.iter().copied());
    }
    let mut rest: Vec<usize> = (0..kept.len()).filter(|i| !order.contains(i)).collect();
    rest.sort_by(|&a, &b| {
        rels[a].to_neck.unwrap_or(f64::INFINITY).total_cmp(&rels[b].to_neck.unwrap_or(f64::INFINITY)).then(a.cmp(&b))
    });
    order.extend(rest);
    let truncated = order.len() > profile.seeds.max_candidates;
    order.truncate(profile.seeds.max_candidates);
    let mut pick = match choose {
        Some(k) if k < order.len() => Some(k),
        Some(k) => {
            return Err(error(
                "selection_invalid",
                "part.choose",
                format!("choose {k} is outside the {} ranked candidates", order.len()),
                2,
            ));
        }
        None if ambiguous => None,
        None if primary.is_some() => Some(0),
        None => None,
    };
    // Refine the chosen part's cut: two apex passes with the crease-aware minimum cut.
    if let Some(rank) = pick {
        let i = order[rank];
        // Probe parts and blocked apex parts carry their refined cut already.
        if !kept[i].refined && !apex_resweep(ctx, &g, &mut kept[i], &profile, true, 2)? {
            kept[i].region.neck.refine.skipped =
                Some("refinement found no matching apex part; level-curve cut kept".into());
        }
        rels[i] = relate(&kept[i]);
    }
    // A default pick is never published with a cut that is neither settled nor refined (a raw
    // level curve can run through the body beside the part): the seed is refused as ambiguous
    // and the part stays listed for an explicit `choose`.
    let mut unrefined = false;
    if choose.is_none() {
        if let Some(rank) = pick {
            if kept[order[rank]].region.neck.refine.skipped.is_some() {
                pick = None;
                ambiguous = true;
                unrefined = true;
            }
        }
    }
    let candidates: Vec<PartCandidate> = order
        .iter()
        .enumerate()
        .map(|(rank, &i)| {
            let k = &kept[i];
            let mut bounds: Option<[[f64; 3]; 2]> = None;
            for &f in &k.region.faces {
                for &v in &g.tri[f as usize] {
                    let p = g.pos[v as usize];
                    let b = bounds.get_or_insert([p, p]);
                    for c in 0..3 {
                        b[0][c] = b[0][c].min(p[c]);
                        b[1][c] = b[1][c].max(p[c]);
                    }
                }
            }
            let area: f64 = k.region.faces.iter().map(|&f| g.area[f as usize]).sum();
            PartCandidate {
                rank,
                origin: k.origin,
                source_mm: k.source_mm,
                level: k.level_index,
                method: k.at.method,
                faces: k.region.faces.len() as u64,
                area_mm2: area,
                bounds_mm: bounds,
                contains_seed: rels[i].contains,
                seed_to_neck_mm: rels[i].to_neck,
                seed_at_junction: rels[i].junction,
                confidence: round6(k.at.confidence),
                score: k.at.score,
                rise: k.at.rise,
                length_mm: k.length_mm,
                neck: k.region.neck.clone(),
                query: json!({"kind":"part","seed":seed,"connectivity":policy,"choose":rank}),
            }
        })
        .collect();
    let (status, chosen, chosen_by) = match (choose, pick) {
        (Some(_), Some(k)) => ("part", Some(k), "choose"),
        (None, Some(k)) => ("part", Some(k), settled_by.unwrap_or("smallest_containing")),
        _ if ambiguous => ("ambiguous", None, "none"),
        _ => ("none", None, "none"),
    };
    let report = PartReport {
        seed,
        status,
        chosen,
        chosen_by,
        candidates,
        candidates_truncated: truncated,
        sweeps,
        settle: settle_summary,
        profile: profile_source,
        timings_ms: {
            ctx.part_timings.insert("total", started.elapsed().as_secs_f64() * 1e3);
            std::mem::take(&mut ctx.part_timings)
        }
            .into_iter()
            .map(|(k, v)| (k.to_string(), round6(v)))
            .collect(),
        method: PART_METHOD,
        not_claimed: NOT_CLAIMED,
    };
    match chosen {
        Some(rank) => {
            let i = order[rank];
            let faces: Vec<FaceRef> = kept[i]
                .region
                .faces
                .iter()
                .map(|&f| FaceRef { object: g.object, mesh: g.mesh, face: f as usize })
                .collect();
            ctx.budget.charge_faces(faces.len())?;
            ctx.parts.push(report);
            Ok(FaceSet::trusted(faces))
        }
        None => {
            let (code, exit, message, hint) = if status == "ambiguous" {
                (
                    "selection_part_ambiguous",
                    2,
                    if unrefined {
                        "The part containing the seed has only a raw level-curve cut (it could be neither settled nor refined); no part was chosen.".to_string()
                    } else {
                        "The seed sits on or beside a junction between parts; no part was chosen.".to_string()
                    },
                    "Read part.candidates (ranked), look at the image, then repeat the same query with \"choose\": RANK, or seed further inside the part you mean.",
                )
            } else {
                (
                    "selection_part_none",
                    1,
                    "No protrusion contains the seed: it lies on the body, not on a part.".to_string(),
                    "Seed on the part itself (its tip works best); part.candidates lists parts found nearby. Use grow or bounds only if the region has no natural boundary, and expect a boundary warning.",
                )
            };
            let mut e = error(code, "part.seed", message, exit);
            e.hint = hint.into();
            e.details = Some(json!({"part": report}));
            Err(e)
        }
    }
}

/// Keep the more confident of two near-identical parts (the earlier one on ties).
fn dedupe(cands: Vec<Cand>, threshold: f64) -> Vec<Cand> {
    let mut kept: Vec<Cand> = Vec::new();
    for cand in cands {
        if let Some(i) = kept
            .iter()
            .position(|k| jaccard(&k.region.faces, &cand.region.faces) >= threshold)
        {
            if cand.at.confidence > kept[i].at.confidence + 1e-12 {
                kept[i] = cand;
            }
        } else {
            kept.push(cand);
        }
    }
    kept
}

/// Vertices of a region's longest cut loop (its neck), leaving out short loops around holes in
/// it (a degenerate or skipped face inside the part also bounds it).
fn main_cut(g: &ObjectGraph, region: &Region) -> Vec<u32> {
    let mut edges: Vec<u32> = Vec::new();
    for &f in &region.faces {
        for k in 0..3 {
            if let Some(h) = g.across(f, k) {
                if !region.contains[h as usize] {
                    edges.push(g.face_edges[f as usize][k]);
                }
            }
        }
    }
    let mut verts: Vec<u32> = edges.iter().flat_map(|&e| g.edge_verts[e as usize]).collect();
    verts.sort_unstable();
    verts.dedup();
    let idx = |v: u32| verts.binary_search(&v).expect("cut vertex") as u32;
    let mut parent: Vec<u32> = (0..verts.len() as u32).collect();
    for &e in &edges {
        let [a, b] = g.edge_verts[e as usize];
        let (x, y) = (find(&mut parent, idx(a)), find(&mut parent, idx(b)));
        if x != y {
            parent[x as usize] = y;
        }
    }
    let mut length = vec![0.0; verts.len()];
    for &e in &edges {
        let r = find(&mut parent, idx(g.edge_verts[e as usize][0]));
        length[r as usize] += g.edge_len[e as usize];
    }
    let Some(best) = (0..verts.len()).max_by(|&a, &b| length[a].total_cmp(&length[b]).then(b.cmp(&a))) else {
        return Vec::new();
    };
    (0..verts.len()).filter(|&i| find(&mut parent, i as u32) == best as u32).map(|i| verts[i]).collect()
}

/// The vertex of a region farthest (geodesically) from its neck (its longest cut loop).
fn apex_from_neck(ctx: &mut Ctx<'_>, g: &ObjectGraph, region: &Region) -> ModelResult<Option<u32>> {
    let cut = main_cut(g, region);
    if cut.is_empty() {
        return Ok(None);
    }
    let sources: Vec<(u32, f64)> = cut.iter().map(|&v| (v, 0.0)).collect();
    let from_neck = distances(ctx, g, &sources)?;
    let mut apex: Option<(f64, u32)> = None;
    for &f in &region.faces {
        for &v in &g.tri[f as usize] {
            let d = from_neck[v as usize];
            if d.is_finite() && apex.is_none_or(|(b, bv)| d > b || (d == b && v < bv)) {
                apex = Some((d, v));
            }
        }
    }
    Ok(apex.map(|(_, v)| v))
}

/// The vertex of a region farthest (geodesically) from its cut.
fn apex_of(ctx: &mut Ctx<'_>, g: &ObjectGraph, region: &Region) -> ModelResult<Option<u32>> {
    let (_, _, _, _, _, _, cut) = region_metrics(g, &region.contains, &region.faces);
    if cut.is_empty() {
        return Ok(None);
    }
    let sources: Vec<(u32, f64)> = cut.iter().map(|&v| (v, 0.0)).collect();
    let from_neck = distances(ctx, g, &sources)?;
    let mut apex: Option<(f64, u32)> = None;
    for &f in &region.faces {
        for &v in &g.tri[f as usize] {
            let d = from_neck[v as usize];
            if d.is_finite() && apex.is_none_or(|(b, bv)| d > b || (d == b && v < bv)) {
                apex = Some((d, v));
            }
        }
    }
    Ok(apex.map(|(_, v)| v))
}

fn part_area(g: &ObjectGraph, c: &Cand) -> f64 {
    c.region.faces.iter().map(|&f| g.area[f as usize]).sum()
}

/// L^2 / (4 pi A) of a part's own cut.
fn cut_score(g: &ObjectGraph, c: &Cand) -> f64 {
    let a = part_area(g, c);
    let p = c.region.neck.perimeter_mm;
    if a > 0.0 { p * p / (4.0 * std::f64::consts::PI * a) } else { f64::INFINITY }
}

/// W^2 / (4 pi A) with W the crease-weighted cut length of the refinement (the plain perimeter
/// when the cut was not refined).
fn weighted_score(g: &ObjectGraph, c: &Cand) -> f64 {
    let a = part_area(g, c);
    let r = &c.region.neck.refine;
    let w = if r.skipped.is_none() && r.weighted_perimeter_mm > 0.0 { r.weighted_perimeter_mm } else { c.region.neck.perimeter_mm };
    if a > 0.0 { w * w / (4.0 * std::f64::consts::PI * a) } else { f64::INFINITY }
}

/// Canonical analysis of the part a seed landed in (`[settle]` in the profile): sweeps from the
/// part's apex (the vertex farthest from its cut), each giving a chain of refined nested parts
/// (`settle_from`); the member matching the part (moved outward by the taper rule) becomes the
/// part of the next pass, until its apex repeats. Every seed whose part leads to the same apex
/// gets the same cut, whatever cut its own sweep found.
fn settle(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    part: &Cand,
    global: &[(u32, f64)],
    profile: &PartProfile,
    seed_face: usize,
    cache: &mut ChainCache,
) -> ModelResult<(Vec<Cand>, Option<usize>, SettleSummary)> {
    let mut target = part.clone();
    let mut used: Vec<u32> = Vec::new();
    let mut tapered = false;
    let mut last: Option<(Vec<Cand>, Option<usize>, SettleSummary)> = None;
    for pass in 0..profile.settle.passes {
        let Some(apex) = apex_from_neck(ctx, g, &target.region)? else { break };
        // The apex moves with the cut (and wanders into anything a loose cut takes in); a
        // persistent maximum of the distance from the object's centre near it does not.
        let snap = profile.settle.tip_snap_neck_radii * target.region.neck.radius_mm;
        let inside = |v: u32| g.vertex_faces(v).iter().all(|&f| target.region.contains[f as usize]);
        let v = global
            .iter()
            .copied()
            .filter(|&(v, _)| inside(v) && norm(sub(g.pos[v as usize], g.pos[apex as usize])) <= snap)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
            .map_or(apex, |(v, _)| v);
        if used.contains(&v) {
            break;
        }
        used.push(v);
        let (chain, k, mut summary) = settle_from(ctx, g, &target, v, profile, seed_face, cache)?;
        tapered |= k.is_some() && k != summary.matched;
        summary.passes = pass + 1;
        summary.tapered = tapered;
        match k {
            Some(k) => {
                target = chain[k].clone();
                last = Some((chain, Some(k), summary));
            }
            None => {
                if last.is_none() {
                    last = Some((chain, None, summary));
                }
                break;
            }
        }
    }
    Ok(last.unwrap_or_else(|| {
        let summary = SettleSummary {
            source_mm: part.source_mm,
            passes: 0,
            tapered: false,
            chain: Vec::new(),
            probes: None,
            matched: None,
            chosen: None,
            match_overlap: None,
            outcome: "the part has no cut to settle from; the seed's part is kept".into(),
        };
        (Vec::new(), None, summary)
    }))
}

/// One settling pass from source vertex `v`: the sweep's nested necks that contain the seed
/// (plus continuation necks), each cut refined, innermost first; refined probes of that sweep
/// when it has none. Returns the chain, the index chosen (the member overlapping `part` best,
/// moved outward by the taper rule) and the report.
/// The chain of a canonical source `v`: its sweep's nested necks that contain the seed (plus
/// continuation necks), each cut refined and then recentred, innermost first; refined probes of
/// that sweep when it has none.
fn tip_chain(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    v: u32,
    profile: &PartProfile,
    seed_face: usize,
) -> ModelResult<(Vec<Cand>, Option<ProbeSummary>)> {
    let st = &profile.settle;
    let face = g.vertex_faces(v).iter().copied().min().unwrap_or(seed_face as u32);
    let s = sweep(ctx, g, "settled", face, &[(v, 0.0)], profile)?;
    let mut ns = necks(&s, profile);
    let more = continuations(&s, profile, &ns);
    ns.extend(more);
    ns.sort_by_key(|x| x.level);
    let mut chain: Vec<Cand> = Vec::new();
    for (i, at) in ns.iter().enumerate() {
        let Some(level_part) = region_at(ctx, g, &s, at, profile, false)? else { continue };
        if !level_part.contains[seed_face] {
            continue;
        }
        let Some(region) = region_at(ctx, g, &s, at, profile, true)? else { continue };
        if !region.contains[seed_face] || region.neck.loops != 1 || region.neck.refine.skipped.is_some() {
            continue;
        }
        // Refine again in bands centred on the cut itself (the sweep's band is tilted when the
        // source is off the protrusion's axis), until the cut stops moving.
        let mut region = region;
        for _ in 0..st.recentre_rounds {
            let before = region.faces.len();
            let next = recentre(ctx, g, &s, region.clone(), profile, profile.refine.max_band_faces)?;
            let same = next.faces.len() == before && next.faces == region.faces;
            region = next;
            if same {
                break;
            }
        }
        if !region.contains[seed_face] {
            continue;
        }
        chain.push(Cand {
            origin: "settled",
            source_mm: g.pos[v as usize],
            level_index: i,
            at: *at,
            length_mm: s.levels[at.level].t,
            region,
            refined: true,
        });
    }
    let mut probes = None;
    if chain.is_empty() && profile.probe.enabled {
        let clock = std::time::Instant::now();
        let probed = probe_neck(ctx, g, &s, profile);
        *ctx.part_timings.entry("probes").or_default() += clock.elapsed().as_secs_f64() * 1e3;
        let (hit, rows) = probed?;
        probes = Some(rows);
        if let Some((at, region)) = hit {
            if region.contains[seed_face] {
                chain.push(Cand {
                    origin: "settled",
                    source_mm: g.pos[v as usize],
                    level_index: 0,
                    at,
                    length_mm: s.levels[at.level].t,
                    region,
                    refined: true,
                });
            }
        }
    }
    let mut chain = dedupe(chain, profile.seeds.dedupe_jaccard);
    chain.sort_by(|a, b| a.at.level.cmp(&b.at.level).then(a.region.faces.len().cmp(&b.region.faces.len())));
    Ok((chain, probes))
}

/// Chains computed for canonical sources during one query (source vertex, chain, probes).
type ChainCache = Vec<(u32, Vec<Cand>, Option<ProbeSummary>)>;

fn settle_from(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    part: &Cand,
    v: u32,
    profile: &PartProfile,
    seed_face: usize,
    cache: &mut ChainCache,
) -> ModelResult<(Vec<Cand>, Option<usize>, SettleSummary)> {
    let st = &profile.settle;
    let (chain, probes) = match cache.iter().find(|c| c.0 == v) {
        Some(c) => (c.1.clone(), c.2.clone()),
        None => {
            let out = tip_chain(ctx, g, v, profile, seed_face)?;
            cache.push((v, out.0.clone(), out.1.clone()));
            out
        }
    };
    let rows: Vec<SettleRow> = chain
        .iter()
        .map(|c| SettleRow {
            method: c.at.method,
            faces: c.region.faces.len() as u64,
            area_mm2: part_area(g, c),
            perimeter_mm: c.region.neck.perimeter_mm,
            score: cut_score(g, c),
            weighted_score: weighted_score(g, c),
            contains_seed: c.region.contains[seed_face],
        })
        .collect();
    // Mutual overlap: the shared faces as a fraction of the larger of the two parts (the same
    // ear cut a little differently front and back still matches; a head holding the ear does
    // not).
    let best = (0..chain.len())
        .map(|i| (i, mutual_overlap(&chain[i].region.faces, &part.region.faces)))
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)));
    let mut summary = SettleSummary {
        source_mm: g.pos[v as usize],
        passes: 1,
        tapered: false,
        chain: rows,
        probes,
        matched: None,
        chosen: None,
        match_overlap: best.map(|b| round6(b.1)),
        outcome: String::new(),
    };
    let Some((m, _)) = best.filter(|b| b.1 >= st.match_overlap) else {
        summary.outcome = format!(
            "no part of the canonical sweep shares {} or more of both its own and the seed's part's faces; the seed's part is kept",
            st.match_overlap
        );
        return Ok((chain, None, summary));
    };
    // Taper rule: the next neck out replaces a flare (or probe) neck while its part is at most
    // taper_max_area_ratio x the area and its crease-weighted cut scores no worse (times
    // taper_max_score_ratio): the same protrusion with a better cut (a spiral horn's root crease
    // against a groove partway up). A constriction is a cross-section minimum and stays.
    let mut k = m;
    let outcome = loop {
        if !st.taper {
            break "taper rule disabled by profile".to_string();
        }
        if k + 1 >= chain.len() {
            break "outermost neck of the canonical sweep".to_string();
        }
        let (p, q) = (&chain[k], &chain[k + 1]);
        if p.at.method == "constriction" {
            break format!("chain[{k}] is a constriction (a cross-section minimum)");
        }
        let (ap, aq) = (part_area(g, p), part_area(g, q));
        if aq > st.taper_max_area_ratio * ap {
            break format!("chain[{}] has {:.2}x the area of chain[{k}]", k + 1, aq / ap);
        }
        let (wp, wq) = (weighted_score(g, p), weighted_score(g, q));
        if wq > st.taper_max_score_ratio * wp {
            break format!("chain[{}] weighted cut scores {:.2}x chain[{k}]", k + 1, wq / wp);
        }
        k += 1;
    };
    summary.matched = Some(m);
    summary.chosen = Some(k);
    summary.outcome = if k > m { format!("taper: chain[{m}] continues to chain[{k}]; stopped: {outcome}") } else { format!("stopped: {outcome}") };
    Ok((chain, Some(k), summary))
}

/// Every part of a sweep from vertex `v` (keeping out of `blocked`) that contains the seed face,
/// its cut refined in that sweep (the part is then final: `refined`).
fn parts_from(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    cand: &Cand,
    v: u32,
    profile: &PartProfile,
    seed_face: usize,
    blocked: &[bool],
) -> ModelResult<Vec<Cand>> {
    if blocked[v as usize] {
        return Ok(Vec::new());
    }
    let face = g.vertex_faces(v).iter().copied().min().unwrap_or(cand.region.faces[0]);
    let clock = std::time::Instant::now();
    let s = sweep_inner(ctx, g, "apex", face, &[(v, 0.0)], profile, Some(blocked));
    *ctx.part_timings.entry("sweeps").or_default() += clock.elapsed().as_secs_f64() * 1e3;
    let s = s?;
    let mut out = Vec::new();
    for (i, at) in necks(&s, profile).iter().enumerate() {
        let Some(level_part) = region_at(ctx, g, &s, at, profile, false)? else { continue };
        if !level_part.contains[seed_face] {
            continue;
        }
        let region = match region_at(ctx, g, &s, at, profile, true)? {
            Some(r) if r.contains[seed_face] => r,
            _ => level_part,
        };
        out.push(Cand {
            origin: cand.origin,
            source_mm: g.pos[v as usize],
            level_index: i,
            at: *at,
            length_mm: s.levels[at.level].t,
            region,
            refined: true,
        });
    }
    Ok(out)
}

/// Re-sweep from the part's apex, refining the cut; true when the apex part replaced the
/// candidate. A second pass starts from the refined part's own apex when that moved (a
/// level-curve cut from an off-axis seed is tilted, so its farthest vertex can be off-axis).
fn apex_resweep(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    cand: &mut Cand,
    profile: &PartProfile,
    refine_cut: bool,
    passes: usize,
) -> ModelResult<bool> {
    let mut replaced = false;
    let mut used: Option<u32> = None;
    for _ in 0..passes {
        let Some(v) = apex_of(ctx, g, &cand.region)? else { break };
        if used == Some(v) {
            break;
        }
        used = Some(v);
        let face = g.vertex_faces(v).iter().copied().min().unwrap_or(cand.region.faces[0]);
        let s = sweep(ctx, g, "apex", face, &[(v, 0.0)], profile)?;
        let ns = necks(&s, profile);
        // The apex neck whose level-curve part overlaps the candidate most (Jaccard; ties go to
        // the same kind of neck, then the lower level); refined only once chosen.
        let mut best: Option<(f64, NeckAt)> = None;
        for n in &ns {
            let Some(r) = region_at(ctx, g, &s, n, profile, false)? else { continue };
            let j = jaccard(&r.faces, &cand.region.faces);
            let better = match best {
                None => true,
                Some((bj, bn)) => {
                    j > bj + 1e-12
                        || ((j - bj).abs() <= 1e-12 && n.method == cand.at.method && bn.method != cand.at.method)
                }
            };
            if better {
                best = Some((j, *n));
            }
        }
        let Some((overlap, at)) = best else { break };
        if overlap < 0.5 {
            break;
        }
        let Some(region) = region_at(ctx, g, &s, &at, profile, refine_cut)? else { break };
        if jaccard(&region.faces, &cand.region.faces) < 0.5 {
            break;
        }
        cand.length_mm = s.levels[at.level].t;
        cand.at = at;
        cand.region = region;
        cand.source_mm = g.pos[v as usize];
        replaced = true;
    }
    Ok(replaced)
}

fn summary(s: &Sweep, necks: usize) -> SweepSummary {
    SweepSummary {
        origin: s.origin,
        source_mm: s.source_mm,
        bin_mm: s.bin,
        levels: s.levels.len() as u64,
        explored_mm: s.dmax,
        component_area_mm2: s.component_area,
        necks: necks as u64,
        probes: None,
    }
}

/// Highest later level-curve score over `score` (stopping where the level curve falls back
/// below it), and the longest later level curve: the flare test of a probe cut.
fn later_rise(s: &Sweep, profile: &PartProfile, from: usize, score: f64) -> (f64, f64) {
    let lv = &s.levels;
    let mut peak = 0.0_f64;
    let mut longest = 0.0_f64;
    for k in from + 1..lv.len() {
        if !(lv[k].loops == 1 && lv[k].area <= s.max_area && k >= profile.sweep.min_part_bins) {
            continue;
        }
        let sk = lv[k].score();
        if sk < score {
            break;
        }
        peak = peak.max(sk);
        longest = longest.max(lv[k].length);
    }
    (if score > 0.0 { peak / score } else { 0.0 }, longest)
}

/// One probe at level `j`: the refined cut, its row, and the region when it is a neck.
fn probe_at(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    s: &Sweep,
    profile: &PartProfile,
    j: usize,
) -> ModelResult<Probe> {
    let n = &profile.necks;
    let level = s.levels[j];
    let probe = NeckAt { level: j, method: "probe", score: 0.0, rise: 0.0, confidence: 0.0 };
    // A band wider than probe.max_band_faces is narrowed in proportion once (as for [refine]):
    // a narrower band only constrains the cut, so it can lose a neck but never invent one.
    let Some(region) = region_at_with(ctx, g, s, &probe, profile, true, profile.probe.max_band_faces, true)? else {
        // The level region does not reach past the seed face yet, or is empty.
        return Ok(if level.area > s.max_area { Probe::OverArea } else { Probe::Empty });
    };
    if region.neck.refine.skipped.as_deref().is_some_and(|w| w.contains("exceeds")) {
        return Ok(Probe::OverBand);
    }
    let area: f64 = region.faces.iter().map(|&f| g.area[f as usize]).sum();
    let per = region.neck.perimeter_mm;
    let score = if area > 0.0 { per * per / (4.0 * std::f64::consts::PI * area) } else { f64::INFINITY };
    let mut row = ProbeRow {
        level_mm: level.t,
        band_faces: region.neck.refine.band_faces,
        faces: region.faces.len() as u64,
        area_mm2: area,
        perimeter_mm: per,
        loops: region.neck.loops,
        score,
        rise: 0.0,
        neck: false,
    };
    let mut neck = None;
    if region.neck.loops == 1 && score <= profile.probe.max_score && area <= s.max_area {
        let (rise, longest) = later_rise(s, profile, j, score);
        row.rise = rise;
        if rise >= n.flare_ratio && longest >= n.flare_length_ratio * per {
            row.neck = true;
            let at = NeckAt {
                level: j,
                method: "probe",
                score,
                rise,
                confidence: (1.0 - 1.0 / rise).clamp(0.0, 1.0),
            };
            neck = Some((at, region));
        }
    }
    Ok(Probe::Row(j, row, neck))
}

enum Probe {
    Row(usize, ProbeRow, Option<(NeckAt, Region)>),
    Empty,
    OverArea,
    OverBand,
}

/// Refined probes of one sweep (see `[probe]` in the profile): the best probe cut that is a
/// single loop, scores at most `max_neck_score` and is followed by a flare of the level curves.
/// A scan at steps of `step_neck_radii` x the level-curve radius is followed by up to
/// `refine_rounds` bisections around the lowest single-loop score when it is at most
/// `refine_below_score` (the minimum of a refined-cut score lies between scan probes).
fn probe_neck(
    ctx: &mut Ctx<'_>,
    g: &ObjectGraph,
    s: &Sweep,
    profile: &PartProfile,
) -> ModelResult<(Option<(NeckAt, Region)>, ProbeSummary)> {
    let q = &profile.probe;
    let lv = &s.levels;
    let mut rows: Vec<(usize, ProbeRow)> = Vec::new();
    let mut best: Option<(NeckAt, Region)> = None;
    let keep = |best: &mut Option<(NeckAt, Region)>, hit: Option<(NeckAt, Region)>| {
        if let Some((at, region)) = hit {
            if best.as_ref().is_none_or(|(b, _)| at.score < b.score) {
                *best = Some((at, region));
            }
        }
    };
    let mut stopped = "levels";
    let start_t = q.start_area_scale * s.component_area.sqrt();
    let mut j = lv.iter().position(|l| l.t >= start_t).unwrap_or(lv.len());
    if !profile.refine.enabled {
        stopped = "refine_disabled";
        j = lv.len();
    }
    while j < lv.len() {
        ctx.budget.check()?;
        if rows.len() >= q.max_probes {
            stopped = "max_probes";
            break;
        }
        let level = lv[j];
        if level.area > s.max_area {
            stopped = "max_area";
            break;
        }
        let r = level.length / (2.0 * std::f64::consts::PI);
        if r > 0.0 {
            match probe_at(ctx, g, s, profile, j)? {
                Probe::Row(j, row, hit) => {
                    // Past a neck, or past the lowest single-loop cut low enough to be bisected
                    // around: the refined cut has flared again, later probes only grow.
                    let lowest = rows
                        .iter()
                        .filter(|(_, r)| r.loops == 1)
                        .map(|(_, r)| r.score)
                        .fold(f64::INFINITY, f64::min);
                    let past = best
                        .as_ref()
                        .is_some_and(|(b, _)| row.score >= profile.necks.flare_ratio * b.score)
                        || (lowest <= q.refine_below_score && row.score >= profile.necks.flare_ratio * lowest);
                    rows.push((j, row));
                    keep(&mut best, hit);
                    if past {
                        stopped = "past_neck";
                        break;
                    }
                }
                Probe::Empty => {}
                Probe::OverArea => {
                    stopped = "max_area";
                    break;
                }
                Probe::OverBand => {
                    stopped = "band";
                    break;
                }
            }
        }
        let next_t = level.t + (q.step_neck_radii * r).max(s.bin);
        while j < lv.len() && lv[j].t < next_t {
            j += 1;
        }
    }
    for _ in 0..q.refine_rounds {
        let Some(b) = (0..rows.len())
            .filter(|&i| rows[i].1.loops == 1)
            .min_by(|&x, &y| rows[x].1.score.total_cmp(&rows[y].1.score))
        else {
            break;
        };
        if rows[b].1.score > q.refine_below_score {
            break;
        }
        let mut mids: Vec<usize> = Vec::new();
        if b > 0 {
            mids.push((rows[b - 1].0 + rows[b].0) / 2);
        }
        if b + 1 < rows.len() {
            mids.push((rows[b].0 + rows[b + 1].0) / 2);
        }
        mids.retain(|m| rows.iter().all(|(k, _)| k != m));
        if mids.is_empty() {
            break;
        }
        for m in mids {
            ctx.budget.check()?;
            if let Probe::Row(m, row, hit) = probe_at(ctx, g, s, profile, m)? {
                let at = rows.partition_point(|(k, _)| *k < m);
                rows.insert(at, (m, row));
                keep(&mut best, hit);
            }
        }
    }
    let best = match best {
        Some((mut at, region)) => {
            let region = recentre(ctx, g, s, region, profile, q.max_band_faces)?;
            let a: f64 = region.faces.iter().map(|&f| g.area[f as usize]).sum();
            if a > 0.0 {
                at.score = region.neck.perimeter_mm * region.neck.perimeter_mm / (4.0 * std::f64::consts::PI * a);
            }
            Some((at, region))
        }
        None => None,
    };
    let summary = ProbeSummary {
        rows: rows.into_iter().map(|(_, r)| r).collect(),
        stopped: stopped.into(),
        neck_level_mm: best.as_ref().map(|(at, _)| lv[at.level].t),
    };
    Ok((best, summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_profile_parses_and_refuses_bad_values() {
        let p = PartProfile::default_profile();
        assert_eq!(p.schema, PART_PROFILE_SCHEMA);
        let bad = DEFAULT_PART_PROFILE.replace("flare_ratio = 1.5", "flare_ratio = 0.5");
        assert!(PartProfile::parse(&bad).is_err());
        let missing = DEFAULT_PART_PROFILE.replace("max_tips = 4\n", "");
        assert!(PartProfile::parse(&missing).is_err());
    }

    #[test]
    fn below_fraction_is_exact_for_linear_fields() {
        // Right triangle with corner values 0, 1, 1: the region below t is a similar triangle.
        assert!((below_fraction([0.0, 1.0, 1.0], 0.5) - 0.25).abs() < 1e-12);
        assert!((below_fraction([0.0, 0.0, 1.0], 0.5) - 0.75).abs() < 1e-12);
        assert_eq!(below_fraction([0.0, 1.0, 2.0], -1.0), 0.0);
        assert_eq!(below_fraction([0.0, 1.0, 2.0], 3.0), 1.0);
    }

    /// Reference maximum flow (Edmonds-Karp on a dense matrix) for small graphs.
    fn reference_flow(n: usize, arcs: &[(u32, u32, f64)]) -> f64 {
        let mut cap = vec![vec![0.0; n]; n];
        for &(a, b, c) in arcs {
            cap[a as usize][b as usize] += c;
            if a != 0 {
                cap[b as usize][a as usize] += c;
            }
        }
        let mut flow = 0.0;
        loop {
            let mut prev = vec![usize::MAX; n];
            prev[0] = 0;
            let mut q = VecDeque::from([0usize]);
            while let Some(v) = q.pop_front() {
                for u in 0..n {
                    if prev[u] == usize::MAX && cap[v][u] > 1e-12 {
                        prev[u] = v;
                        q.push_back(u);
                    }
                }
            }
            if prev[1] == usize::MAX {
                return flow;
            }
            let mut push = f64::INFINITY;
            let mut v = 1;
            while v != 0 {
                push = push.min(cap[prev[v]][v]);
                v = prev[v];
            }
            let mut v = 1;
            while v != 0 {
                cap[prev[v]][v] -= push;
                cap[v][prev[v]] += push;
                v = prev[v];
            }
            flow += push;
        }
    }

    #[test]
    fn dinic_cut_matches_a_reference_maximum_flow_on_random_graphs() {
        let mut state = 0x9e3779b97f4a7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..200 {
            let n = 3 + (next() % 12) as usize;
            let mut arcs = Vec::new();
            for _ in 0..(n * 3) {
                let a = (next() % n as u64) as u32;
                let b = (next() % n as u64) as u32;
                if a == b || b == 0 || a == 1 {
                    continue;
                }
                arcs.push((a, b, (next() % 1000) as f64 / 100.0));
            }
            let mut g = FlowGraph::new(n);
            for &(a, b, c) in &arcs {
                g.add(a, b, c);
            }
            let original = g.clone();
            let mut budget = super::super::Budget::new(&super::super::SelectLimits::default());
            let side = g.min_cut(&mut budget).unwrap();
            // Capacity of the returned cut (original capacities, source side to sink side).
            let mut cut = 0.0;
            for (a, &(to, _, _)) in original.edges.iter().enumerate() {
                let from = original.edges[a ^ 1].0;
                let c = original.edges[a].2;
                if side[from as usize] && !side[to as usize] {
                    cut += c;
                }
            }
            let expected = reference_flow(n, &arcs);
            assert!(!side[1]);
            assert!((cut - expected).abs() < 1e-9, "cut {cut} vs max flow {expected} on {arcs:?}");
        }
    }

    #[test]
    fn dinic_finds_the_cheaper_of_two_parallel_cuts() {
        // 0 -> 2 (cap 5) -> 3 (cap 1) -> 1 (cap 5): the min cut is the middle arc.
        let mut f = FlowGraph::new(4);
        f.add(0, 2, 5.0);
        f.add(2, 3, 1.0);
        f.add(3, 1, 5.0);
        let mut budget = super::super::Budget::new(&super::super::SelectLimits::default());
        let side = f.min_cut(&mut budget).unwrap();
        assert_eq!(side, vec![true, false, true, false]);
    }
}
