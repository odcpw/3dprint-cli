//! Geometric fragile-feature candidates from the dense wall-thickness map.
//!
//! For each thickness level T of a declared ladder, faces thinner than T form edge-connected
//! **regions**. Thicker patches bordered only by one region and smaller than it are that
//! region's caps (a pin's end, a fin's edge, a hole in a thin sheet) and join the region they
//! share the longest boundary with; every other thicker patch touching a
//! region is one of its **roots** (where it is attached to the body); a root's attachment is
//! its concave (valley) boundary with the region, falling back to the whole boundary. Per region:
//! - thickness statistics over its measured thin faces (min; area-weighted p10 and median);
//! - `length_mm`: graph-geodesic distance along region edges from the widest root to the
//!   farthest vertex (tip); a rootless region uses a two-sweep graph diameter;
//! - root cross-section: a stadium (rectangle with round ends) whose perimeter is the root's
//!   boundary length and whose width is the region's median thickness; A = L t + pi t^2 / 4
//!   with L = max(0, (P - pi t) / 2). The equivalent diameter is sqrt(4 A / pi);
//! - `slenderness` = length / equivalent root diameter (rootless: length / median thickness);
//! - `risk` = slenderness x min(min_wall / p10 thickness, cap) x min(1, length / (k x min_wall))^e.
//!   The length factor only ranks: features much shorter than a few walls sink, never vanish.
//!
//! A region is emitted when risk >= min_risk or its p10 thickness is below min_wall. There is
//! no area or face-count filter: a tiny thin ornament is always reported. A region covering
//! most of its part is that part's body at this level (not a protrusion), unless the part is
//! a separate smaller part (reported as a detached thin part). Nested emissions at different
//! levels that are essentially the same faces are deduplicated, keeping the higher risk.
//! These are geometric proposals, not physical strength.
use super::wallmap::{FaceStatus, MeshGraph, UnionFind, WallMap, distance};
use crate::modeller::mesh::{ModelError, ModelResult};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap};

pub const PROFILE_SCHEMA: &str = "3dp/model-fragile-profile/1";
pub const DEFAULT_PROFILE: &str = include_str!("fragile-profile.toml");

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("fragile_invalid_profile", message, 2);
    e.field = Some(field.into());
    e.hint = "Correct the located profile value; thresholds are data and are never substituted."
        .into();
    e
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegionOptions {
    pub ladder_mm: Vec<f64>,
    pub cap_absorb_area_ratio: f64,
    pub body_area_fraction: f64,
    pub root_contrast: f64,
    pub one_sided_max: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateOptions {
    pub min_risk: f64,
    pub thin_ratio_cap: f64,
    pub full_weight_length_walls: f64,
    pub length_factor_exponent: f64,
    pub near_zero_wall_mm: f64,
    pub slender_flag: f64,
    pub duplicate_area_fraction: f64,
    pub max_candidates: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputOptions {
    pub image_px: u32,
    pub context_fraction: f64,
    pub context_min_mm: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileLimits {
    pub max_faces: usize,
    pub max_graph_bytes: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FragileProfile {
    pub schema: String,
    pub min_wall_mm: f64,
    pub wall: super::wallmap::WallOptions,
    pub regions: RegionOptions,
    pub candidates: CandidateOptions,
    pub output: OutputOptions,
    pub limits: ProfileLimits,
}

impl FragileProfile {
    pub fn parse(text: &str) -> ModelResult<Self> {
        let profile: Self =
            toml::from_str(text).map_err(|e| invalid("profile", format!("Invalid profile: {e}")))?;
        profile.validate()?;
        Ok(profile)
    }
    pub fn default_profile() -> Self {
        Self::parse(DEFAULT_PROFILE).expect("embedded fragile profile is valid")
    }
    pub fn validate(&self) -> ModelResult<()> {
        if self.schema != PROFILE_SCHEMA {
            return Err(invalid("schema", format!("Expected {PROFILE_SCHEMA}")));
        }
        positive("min_wall_mm", self.min_wall_mm)?;
        self.wall.validate()?;
        if self.regions.ladder_mm.is_empty() || self.regions.ladder_mm.len() > 16 {
            return Err(invalid("regions.ladder_mm", "Give 1..=16 thickness levels"));
        }
        for (i, t) in self.regions.ladder_mm.iter().enumerate() {
            positive(&format!("regions.ladder_mm[{i}]"), *t)?;
            if *t > self.wall.max_probe_mm {
                return Err(invalid(
                    &format!("regions.ladder_mm[{i}]"),
                    "Ladder levels cannot exceed wall.max_probe_mm",
                ));
            }
        }
        if self.min_wall_mm > self.wall.max_probe_mm {
            return Err(invalid("min_wall_mm", "Cannot exceed wall.max_probe_mm"));
        }
        positive("regions.cap_absorb_area_ratio", self.regions.cap_absorb_area_ratio)?;
        fraction("regions.body_area_fraction", self.regions.body_area_fraction)?;
        fraction("regions.one_sided_max", self.regions.one_sided_max)?;
        if !(self.regions.root_contrast.is_finite() && self.regions.root_contrast >= 1.) {
            return Err(invalid("regions.root_contrast", "Must be finite and >= 1"));
        }
        positive("candidates.min_risk", self.candidates.min_risk)?;
        positive("candidates.thin_ratio_cap", self.candidates.thin_ratio_cap)?;
        positive(
            "candidates.full_weight_length_walls",
            self.candidates.full_weight_length_walls,
        )?;
        positive(
            "candidates.length_factor_exponent",
            self.candidates.length_factor_exponent,
        )?;
        positive("candidates.near_zero_wall_mm", self.candidates.near_zero_wall_mm)?;
        positive("candidates.slender_flag", self.candidates.slender_flag)?;
        fraction(
            "candidates.duplicate_area_fraction",
            self.candidates.duplicate_area_fraction,
        )?;
        if self.candidates.max_candidates == 0 || self.candidates.max_candidates > 100_000 {
            return Err(invalid("candidates.max_candidates", "Must lie in 1..=100000"));
        }
        if !(64..=2048).contains(&self.output.image_px) {
            return Err(invalid("output.image_px", "Must lie in 64..=2048"));
        }
        if !(self.output.context_fraction.is_finite() && self.output.context_fraction >= 0.) {
            return Err(invalid("output.context_fraction", "Must be finite and >= 0"));
        }
        positive("output.context_min_mm", self.output.context_min_mm)?;
        if self.limits.max_faces == 0 || self.limits.max_graph_bytes == 0 {
            return Err(invalid("limits", "Limits must be positive"));
        }
        Ok(())
    }
    /// The ladder actually analysed: declared levels plus min_wall, ascending, unique.
    pub fn levels(&self, min_wall_mm: f64) -> Vec<f64> {
        let mut v = self.regions.ladder_mm.clone();
        v.push(min_wall_mm);
        v.sort_by(f64::total_cmp);
        v.dedup_by(|a, b| (*a - *b).abs() <= 1e-9);
        v
    }
}
fn positive(field: &str, v: f64) -> ModelResult<()> {
    if v.is_finite() && v > 0. {
        Ok(())
    } else {
        Err(invalid(field, "Must be finite and positive"))
    }
}
fn fraction(field: &str, v: f64) -> ModelResult<()> {
    if v > 0. && v <= 1. {
        Ok(())
    } else {
        Err(invalid(field, "Must lie in (0, 1]"))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Root {
    pub perimeter_mm: f64,
    pub cross_section_mm2: f64,
    pub centroid_mm: [f64; 3],
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    /// One root: a protrusion (ear, pin, petal tip, fin).
    Protrusion,
    /// Two or more roots: a thin neck or bridge between thicker parts.
    Neck,
    /// No root, on a part that is not the largest one: a separate thin part.
    DetachedPart,
    /// Covers most of its part (or is rootless on the largest part): the body at this level.
    Body,
    /// Bordered only by slightly thicker continuations of the same wall (no thick root), or
    /// showing only one side (normal_balance above one_sided_max): a thinner area of a wall or
    /// plate, not a protrusion. Slenderness is neutral (1).
    ThinArea,
}

#[derive(Clone, Debug, Serialize)]
pub struct RegionMetrics {
    pub faces: u64,
    pub thin_faces: u64,
    pub cap_faces: u64,
    pub area_mm2: f64,
    pub thin_area_mm2: f64,
    pub min_thickness_mm: f64,
    pub p10_thickness_mm: f64,
    pub median_thickness_mm: f64,
    /// Faces whose thickness statistic came from direct probes (the rest were interpolated).
    pub measured_thin_faces: u64,
    pub median_confidence: f64,
    pub length_mm: f64,
    pub root_count: u64,
    /// Bordering thicker patches that are continuations of the wall (below root_contrast).
    pub continuation_count: u64,
    /// |area-weighted mean normal| of the thin faces: ~0 when both sides of a feature are
    /// present, ~1 for one side of a plate or shell.
    pub normal_balance: f64,
    pub roots: Vec<Root>,
    pub root_cross_section_mm2: Option<f64>,
    pub root_equivalent_diameter_mm: Option<f64>,
    pub slenderness: f64,
    pub thin_ratio: f64,
    pub bounds_mm: [[f64; 3]; 2],
    pub tip_mm: [f64; 3],
    pub root_centroid_mm: Option<[f64; 3]>,
    pub part_area_fraction: f64,
}

#[derive(Clone, Debug)]
pub struct Region {
    pub level: usize,
    pub threshold_mm: f64,
    pub id: u32,
    /// Global face indices (MeshGraph order), ascending; thin faces plus absorbed caps.
    pub faces: Vec<u32>,
    pub first_thin_face: u32,
    pub component: u32,
    pub kind: RegionKind,
    pub metrics: RegionMetrics,
}

pub struct Level {
    pub threshold_mm: f64,
    /// Region id per face after cap absorption; u32::MAX outside every region.
    pub region_of: Vec<u32>,
    pub regions: Vec<Region>,
}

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

struct Dijkstra {
    dist: Vec<f64>,
    touched: Vec<u32>,
}
impl Dijkstra {
    fn new(vertices: usize) -> Self {
        Self {
            dist: vec![f64::INFINITY; vertices],
            touched: Vec::new(),
        }
    }
    /// Distances over edges having at least one face in `region`; returns (farthest vertex, distance).
    fn run(
        &mut self,
        graph: &MeshGraph,
        region_of: &[u32],
        region: u32,
        sources: &[u32],
    ) -> (u32, f64) {
        for v in self.touched.drain(..) {
            self.dist[v as usize] = f64::INFINITY;
        }
        let mut heap = BinaryHeap::new();
        for &s in sources {
            if self.dist[s as usize] > 0. {
                self.dist[s as usize] = 0.;
                self.touched.push(s);
                heap.push(HeapItem(0., s));
            }
        }
        let mut far = (sources.first().copied().unwrap_or(0), 0.);
        while let Some(HeapItem(d, v)) = heap.pop() {
            if d > self.dist[v as usize] {
                continue;
            }
            if d > far.1 || (d == far.1 && v < far.0) {
                far = (v, d);
            }
            for &e in graph.vertex_edges(v) {
                if !graph
                    .edge_faces(e)
                    .iter()
                    .any(|&f| region_of[f as usize] == region)
                {
                    continue;
                }
                let [a, b] = graph.edges[e as usize];
                let w = if a == v { b } else { a };
                let nd = d + graph.edge_lengths[e as usize];
                if nd < self.dist[w as usize] {
                    if self.dist[w as usize].is_infinite() {
                        self.touched.push(w);
                    }
                    self.dist[w as usize] = nd;
                    heap.push(HeapItem(nd, w));
                }
            }
        }
        far
    }
}

fn stadium_area(perimeter: f64, width: f64) -> f64 {
    let straight = ((perimeter - std::f64::consts::PI * width) / 2.).max(0.);
    straight * width + std::f64::consts::PI * width * width / 4.
}

/// Area-weighted quantile of (value, area) pairs sorted by value.
fn quantile(sorted: &[(f32, f64)], q: f64) -> f64 {
    let total: f64 = sorted.iter().map(|(_, a)| a).sum();
    if sorted.is_empty() {
        return f64::NAN;
    }
    if !(total > 0.) {
        let i = ((sorted.len() - 1) as f64 * q).round() as usize;
        return f64::from(sorted[i].0);
    }
    let mut acc = 0.;
    for &(v, a) in sorted {
        acc += a;
        if acc >= q * total {
            return f64::from(v);
        }
    }
    f64::from(sorted[sorted.len() - 1].0)
}

pub fn analyse_level(
    graph: &MeshGraph,
    map: &WallMap,
    level: usize,
    threshold_mm: f64,
    min_wall_mm: f64,
    options: &RegionOptions,
    largest_component: Option<u32>,
) -> Level {
    let n = graph.face_count();
    let t = threshold_mm as f32;
    let thin: Vec<bool> = map.thickness.iter().map(|v| *v < t).collect();
    let mut uf = UnionFind::new(n);
    for e in 0..graph.edges.len() as u32 {
        let fs = graph.edge_faces(e);
        for i in 1..fs.len() {
            if thin[fs[0] as usize] == thin[fs[i] as usize] {
                uf.union(fs[0], fs[i]);
            }
        }
    }
    // Compact labels: regions (thin) and patches (not thin), each ordered by lowest face.
    let mut root_label = vec![u32::MAX; n];
    let mut label = vec![u32::MAX; n];
    let (mut regions, mut patches) = (0u32, 0u32);
    let mut region_thin_area = Vec::new();
    let mut patch_area = Vec::new();
    let mut region_first = Vec::new();
    for f in 0..n {
        let r = uf.find(f as u32) as usize;
        if root_label[r] == u32::MAX {
            if thin[f] {
                root_label[r] = regions;
                regions += 1;
                region_thin_area.push(0.);
                region_first.push(f as u32);
            } else {
                root_label[r] = patches;
                patches += 1;
                patch_area.push(0.);
            }
        }
        label[f] = root_label[r];
        if thin[f] {
            region_thin_area[label[f] as usize] += graph.areas[f];
        } else {
            patch_area[label[f] as usize] += graph.areas[f];
        }
    }
    drop(root_label);
    drop(uf);
    // Boundary edges between a region and a patch.
    let mut boundary: HashMap<(u32, u32), f64> = HashMap::new();
    // (region, patch, edge, concave): an attachment meets the body in a valley (the patch
    // face rises above the region face's plane); a cap or rim meets it over a convex edge.
    let mut boundary_edges: Vec<(u32, u32, u32, bool)> = Vec::new();
    // Thickness of the patch faces along each region/patch boundary (root contrast test).
    let mut side_samples: HashMap<(u32, u32), Vec<(f32, f64)>> = HashMap::new();
    for e in 0..graph.edges.len() as u32 {
        let fs = graph.edge_faces(e);
        let mut pair = None;
        for &a in fs {
            for &b in fs {
                if thin[a as usize] && !thin[b as usize] {
                    pair = Some((a, b));
                }
            }
        }
        if let Some((a, b)) = pair {
            let (r, p) = (label[a as usize], label[b as usize]);
            let [v0, v1] = graph.edges[e as usize];
            let far = graph.face_vertices[b as usize]
                .iter()
                .copied()
                .find(|v| *v != v0 && *v != v1);
            let concave = far.is_some_and(|v| {
                let q = graph.vertices[v as usize];
                let m: [f64; 3] = std::array::from_fn(|k| {
                    0.5 * (graph.vertices[v0 as usize][k] + graph.vertices[v1 as usize][k])
                });
                let n = graph.normals[a as usize];
                let rise = n[0] * (q[0] - m[0]) + n[1] * (q[1] - m[1]) + n[2] * (q[2] - m[2]);
                rise > 1e-9 * (1. + graph.edge_lengths[e as usize])
            });
            *boundary.entry((r, p)).or_default() += graph.edge_lengths[e as usize];
            side_samples
                .entry((r, p))
                .or_default()
                .push((map.thickness[b as usize], graph.areas[b as usize]));
            boundary_edges.push((r, p, e, concave));
        }
    }
    // Each patch's bordering regions with shared boundary length (sorted by region id).
    let mut patch_regions: Vec<Vec<(u32, f64)>> = vec![Vec::new(); patches as usize];
    let mut keys: Vec<(u32, u32)> = boundary.keys().copied().collect();
    keys.sort_unstable();
    for &(r, p) in &keys {
        patch_regions[p as usize].push((r, boundary[&(r, p)]));
    }
    // A patch smaller than (ratio x) the largest region it borders is a cap, rim or hole of
    // the region it shares the longest boundary with (ties: lowest region id), not a root.
    let absorbed_into: Vec<u32> = (0..patches as usize)
        .map(|p| {
            let rs = &patch_regions[p];
            let largest = rs
                .iter()
                .map(|(r, _)| region_thin_area[*r as usize])
                .fold(0., f64::max);
            if !rs.is_empty() && patch_area[p] < options.cap_absorb_area_ratio * largest {
                rs.iter()
                    .fold(None::<(u32, f64)>, |best, &(r, len)| match best {
                        Some((_, b)) if b >= len => best,
                        _ => Some((r, len)),
                    })
                    .map_or(u32::MAX, |(r, _)| r)
            } else {
                u32::MAX
            }
        })
        .collect();
    let mut region_of = vec![u32::MAX; n];
    let mut members: Vec<Vec<u32>> = vec![Vec::new(); regions as usize];
    for f in 0..n {
        let r = if thin[f] {
            label[f]
        } else {
            absorbed_into[label[f] as usize]
        };
        if r != u32::MAX {
            region_of[f] = r;
            members[r as usize].push(f as u32);
        }
    }
    // Root edges per region, grouped by patch.
    boundary_edges.sort_unstable();
    let mut root_edges: Vec<Vec<(u32, u32, bool)>> = vec![Vec::new(); regions as usize];
    for &(r, p, e, concave) in &boundary_edges {
        if absorbed_into[p as usize] == u32::MAX {
            root_edges[r as usize].push((p, e, concave));
        }
    }
    let mut dijkstra = Dijkstra::new(graph.vertices.len());
    let mut out = Vec::with_capacity(regions as usize);
    for r in 0..regions {
        let faces = std::mem::take(&mut members[r as usize]);
        let mut thin_values: Vec<(f32, f64)> = Vec::new();
        let mut all_thin_values: Vec<(f32, f64)> = Vec::new();
        let mut confidences: Vec<(f32, f64)> = Vec::new();
        let (mut area, mut thin_area) = (0., 0.);
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut thin_faces = 0u64;
        let mut normal_sum = [0f64; 3];
        for &f in &faces {
            let fu = f as usize;
            area += graph.areas[fu];
            for &v in &graph.face_vertices[fu] {
                let p = graph.vertices[v as usize];
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            if thin[fu] {
                thin_faces += 1;
                thin_area += graph.areas[fu];
                for k in 0..3 {
                    normal_sum[k] += graph.areas[fu] * graph.normals[fu][k];
                }
                let a = graph.areas[fu];
                all_thin_values.push((map.thickness[fu], a));
                confidences.push((map.confidence[fu], a));
                if map.status[fu] == FaceStatus::Measured && !map.interpolated[fu] {
                    thin_values.push((map.thickness[fu], a));
                }
            }
        }
        let measured_thin_faces = thin_values.len() as u64;
        let mut stats = if thin_values.is_empty() {
            all_thin_values
        } else {
            thin_values
        };
        stats.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        confidences.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let min_t = stats.first().map(|v| f64::from(v.0)).unwrap_or(f64::NAN);
        let p10 = quantile(&stats, 0.1);
        let median = quantile(&stats, 0.5);
        let median_conf = quantile(&confidences, 0.5);
        // Roots: a bordering patch is a root only when it is clearly thicker than the region
        // (its boundary faces' area-weighted median thickness >= root_contrast x the region
        // median); otherwise it continues the same wall.
        let mut continuations = std::collections::BTreeSet::new();
        for &(p, _, _) in &root_edges[r as usize] {
            if continuations.contains(&p) {
                continue;
            }
            if let Some(samples) = side_samples.get_mut(&(r, p)) {
                samples.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let side = quantile(samples, 0.5);
                if !(side >= options.root_contrast * median) {
                    continuations.insert(p);
                }
            }
        }
        root_edges[r as usize].retain(|(p, _, _)| !continuations.contains(p));
        // Per root patch: its concave (valley) boundary is the attachment; when a patch meets
        // the region only over convex edges, its whole boundary is used.
        let concave_patches: std::collections::BTreeSet<u32> = root_edges[r as usize]
            .iter()
            .filter(|(_, _, c)| *c)
            .map(|(p, _, _)| *p)
            .collect();
        let mut per_patch: BTreeMap<u32, (f64, [f64; 3], f64, Vec<u32>)> = BTreeMap::new();
        for &(p, e, concave) in &root_edges[r as usize] {
            if concave_patches.contains(&p) && !concave {
                continue;
            }
            let [a, b] = graph.edges[e as usize];
            let (pa, pb) = (graph.vertices[a as usize], graph.vertices[b as usize]);
            let len = graph.edge_lengths[e as usize];
            let entry = per_patch.entry(p).or_insert((0., [0.; 3], 0., Vec::new()));
            entry.0 += len;
            for k in 0..3 {
                entry.1[k] += len * 0.5 * (pa[k] + pb[k]);
            }
            entry.2 += len;
            entry.3.push(a);
            entry.3.push(b);
        }
        let mut roots: Vec<(Root, Vec<u32>)> = per_patch
            .into_values()
            .map(|(perimeter, weighted, weight, vertices)| {
                let centroid = if weight > 0. {
                    weighted.map(|v| v / weight)
                } else {
                    [f64::NAN; 3]
                };
                (
                    Root {
                        perimeter_mm: perimeter,
                        cross_section_mm2: stadium_area(perimeter, median),
                        centroid_mm: centroid,
                    },
                    vertices,
                )
            })
            .collect();
        roots.sort_by(|a, b| b.0.perimeter_mm.total_cmp(&a.0.perimeter_mm));
        let (tip, length) = if let Some((_, sources)) = roots.first() {
            let mut s = sources.clone();
            s.sort_unstable();
            s.dedup();
            dijkstra.run(graph, &region_of, r, &s)
        } else {
            let seed = graph.face_vertices[faces[0] as usize][0];
            let (a, _) = dijkstra.run(graph, &region_of, r, &[seed]);
            dijkstra.run(graph, &region_of, r, &[a])
        };
        let component = graph.component_of[region_first[r as usize] as usize];
        let part_area = graph.component_areas[component as usize];
        let part_fraction = if part_area > 0. { area / part_area } else { 1. };
        let weakest = roots
            .iter()
            .map(|(root, _)| root.cross_section_mm2)
            .min_by(f64::total_cmp);
        let equivalent = weakest.map(|a| (4. * a / std::f64::consts::PI).sqrt());
        // A protruding thin feature shows both of its sides; one side of a plate does not.
        let normal_balance = if thin_area > 0. {
            (normal_sum[0].powi(2) + normal_sum[1].powi(2) + normal_sum[2].powi(2)).sqrt()
                / thin_area
        } else {
            0.
        };
        let is_thin_area = (roots.is_empty() && !continuations.is_empty())
            || normal_balance > options.one_sided_max;
        let slenderness = match equivalent {
            _ if is_thin_area => 1.,
            Some(d) if d > 0. => length / d,
            _ if median > 0. => length / median,
            _ => 0.,
        };
        let thin_ratio = if p10 > 0. { min_wall_mm / p10 } else { f64::INFINITY };
        let kind = if is_thin_area {
            RegionKind::ThinArea
        } else if roots.is_empty() {
            if largest_component == Some(component) {
                RegionKind::Body
            } else {
                RegionKind::DetachedPart
            }
        } else if part_fraction >= options.body_area_fraction {
            RegionKind::Body
        } else if roots.len() >= 2 {
            RegionKind::Neck
        } else {
            RegionKind::Protrusion
        };
        let root_centroid = roots.first().map(|(root, _)| root.centroid_mm);
        let metrics = RegionMetrics {
            faces: faces.len() as u64,
            thin_faces,
            cap_faces: faces.len() as u64 - thin_faces,
            area_mm2: area,
            thin_area_mm2: thin_area,
            min_thickness_mm: min_t,
            p10_thickness_mm: p10,
            median_thickness_mm: median,
            measured_thin_faces,
            median_confidence: median_conf,
            length_mm: length,
            root_count: roots.len() as u64,
            continuation_count: continuations.len() as u64,
            normal_balance,
            root_cross_section_mm2: weakest,
            root_equivalent_diameter_mm: equivalent,
            roots: roots.into_iter().map(|(root, _)| root).take(8).collect(),
            slenderness,
            thin_ratio,
            bounds_mm: [lo, hi],
            tip_mm: graph.vertices[tip as usize],
            root_centroid_mm: root_centroid,
            part_area_fraction: part_fraction,
        };
        out.push(Region {
            level,
            threshold_mm,
            id: r,
            faces,
            first_thin_face: region_first[r as usize],
            component,
            kind,
            metrics,
        });
    }
    Level {
        threshold_mm,
        region_of,
        regions: out,
    }
}

/// risk = slenderness x thin_ratio_capped x length_factor.
#[derive(Clone, Debug, Serialize)]
pub struct RiskTerms {
    pub slenderness: f64,
    /// min(min_wall / p10 thickness, thin_ratio_cap).
    pub thin_ratio_capped: f64,
    /// min(1, length / (full_weight_length_walls x min_wall))^exponent; ranks, never filters.
    pub length_factor: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub key: String,
    pub level_mm: f64,
    pub kind: RegionKind,
    pub risk: f64,
    pub risk_terms: RiskTerms,
    pub reasons: Vec<&'static str>,
    /// Lower-level thin wall areas lying inside this candidate (folded into it).
    pub nested_thin_areas: u64,
    pub confidence: &'static str,
    pub metrics: RegionMetrics,
    #[serde(skip)]
    pub faces: Vec<u32>,
    #[serde(skip)]
    level: usize,
    #[serde(skip)]
    region: u32,
    #[serde(skip)]
    first_thin_face: u32,
}

pub struct Analysis {
    pub levels: Vec<Level>,
    pub candidates: Vec<Candidate>,
    pub emitted_before_dedup: u64,
    pub duplicates_merged: u64,
    /// Thin wall areas reported inside a kept candidate (its nested_thin_areas).
    pub thin_areas_folded: u64,
    pub truncated: bool,
    pub body_regions: u64,
    pub below_emission_regions: u64,
}

fn confidence_label(c: f64, measured: u64, thin: u64) -> &'static str {
    if measured == 0 {
        "interpolated_only"
    } else if c >= 0.75 && measured * 2 >= thin {
        "high"
    } else if c >= 0.5 {
        "medium"
    } else {
        "low"
    }
}

pub fn analyse(graph: &MeshGraph, map: &WallMap, profile: &FragileProfile, min_wall_mm: f64) -> Analysis {
    let largest = graph.largest_component();
    let mut levels: Vec<Level> = profile
        .levels(min_wall_mm)
        .into_iter()
        .enumerate()
        .map(|(i, t)| analyse_level(graph, map, i, t, min_wall_mm, &profile.regions, largest))
        .collect();
    let mut emitted = Vec::new();
    let (mut body_regions, mut below) = (0u64, 0u64);
    for level in &mut levels {
        for region in &mut level.regions {
            if region.kind == RegionKind::Body {
                body_regions += 1;
                continue;
            }
            let m = &region.metrics;
            let thin_term = m.thin_ratio.min(profile.candidates.thin_ratio_cap);
            let length_term = (m.length_mm
                / (profile.candidates.full_weight_length_walls * min_wall_mm))
                .min(1.)
                .powf(profile.candidates.length_factor_exponent);
            let risk = m.slenderness * thin_term * length_term;
            let below_wall = m.p10_thickness_mm < min_wall_mm;
            if !(risk >= profile.candidates.min_risk || below_wall) {
                below += 1;
                continue;
            }
            let mut reasons = Vec::new();
            if below_wall {
                reasons.push("below_min_wall");
            }
            if m.p10_thickness_mm < profile.candidates.near_zero_wall_mm {
                reasons.push("near_zero_wall_possible_self_contact");
            }
            if m.slenderness >= profile.candidates.slender_flag {
                reasons.push("slender");
            }
            match region.kind {
                RegionKind::Neck => reasons.push("thin_neck"),
                RegionKind::DetachedPart => reasons.push("detached_thin_part"),
                RegionKind::ThinArea => reasons.push("thin_wall_area"),
                _ => {}
            }
            emitted.push(Candidate {
                key: format!(
                    "L{}-o{}f{}",
                    level.threshold_mm,
                    graph.faces[region.first_thin_face as usize].object,
                    graph.faces[region.first_thin_face as usize].face
                ),
                level_mm: level.threshold_mm,
                kind: region.kind.clone(),
                risk,
                risk_terms: RiskTerms {
                    slenderness: m.slenderness,
                    thin_ratio_capped: thin_term,
                    length_factor: length_term,
                },
                reasons,
                nested_thin_areas: 0,
                confidence: confidence_label(m.median_confidence, m.measured_thin_faces, m.thin_faces),
                metrics: m.clone(),
                faces: std::mem::take(&mut region.faces),
                level: region.level,
                region: region.id,
                first_thin_face: region.first_thin_face,
            });
        }
    }
    let emitted_before_dedup = emitted.len() as u64;
    emitted.sort_by(|a, b| {
        b.risk
            .total_cmp(&a.risk)
            .then(a.level.cmp(&b.level))
            .then(a.first_thin_face.cmp(&b.first_thin_face))
    });
    let mut kept: Vec<Candidate> = Vec::new();
    let mut merged = 0u64;
    let mut folded = 0u64;
    for c in emitted {
        // A thin wall area lying inside an already kept candidate is part of that feature.
        if c.kind == RegionKind::ThinArea {
            if let Some(parent) = kept.iter_mut().find(|k| {
                k.level > c.level
                    && levels[k.level].region_of[c.first_thin_face as usize] == k.region
            }) {
                parent.nested_thin_areas += 1;
                folded += 1;
                continue;
            }
        }
        let duplicate = kept.iter().any(|k| {
            if k.level == c.level {
                return false;
            }
            let (small, big) = if k.metrics.area_mm2 <= c.metrics.area_mm2 {
                (k, &c)
            } else {
                (&c, k)
            };
            let nested = levels[big.level].region_of[small.first_thin_face as usize] == big.region;
            nested
                && small.metrics.area_mm2
                    >= profile.candidates.duplicate_area_fraction * big.metrics.area_mm2
        });
        if duplicate {
            merged += 1;
        } else {
            kept.push(c);
        }
    }
    let truncated = kept.len() > profile.candidates.max_candidates;
    kept.truncate(profile.candidates.max_candidates);
    Analysis {
        levels,
        candidates: kept,
        emitted_before_dedup,
        duplicates_merged: merged,
        thin_areas_folded: folded,
        truncated,
        body_regions,
        below_emission_regions: below,
    }
}

/// Connected regions below one threshold (the min-wall level), thinnest first.
pub fn thin_region_summaries(level: &Level) -> Vec<serde_json::Value> {
    let mut v: Vec<&Region> = level.regions.iter().collect();
    v.sort_by(|a, b| {
        a.metrics
            .min_thickness_mm
            .total_cmp(&b.metrics.min_thickness_mm)
            .then(b.metrics.area_mm2.total_cmp(&a.metrics.area_mm2))
            .then(a.first_thin_face.cmp(&b.first_thin_face))
    });
    v.into_iter()
        .map(|r| {
            serde_json::json!({"threshold_mm":level.threshold_mm,"kind":r.kind,
                "faces":r.metrics.thin_faces,"area_mm2":r.metrics.thin_area_mm2,
                "min_thickness_mm":r.metrics.min_thickness_mm,"median_thickness_mm":r.metrics.median_thickness_mm,
                "measured_faces":r.metrics.measured_thin_faces,"median_confidence":r.metrics.median_confidence,
                "bounds_mm":r.metrics.bounds_mm})
        })
        .collect()
}

pub fn distance_mm(a: [f64; 3], b: [f64; 3]) -> f64 {
    distance(a, b)
}
