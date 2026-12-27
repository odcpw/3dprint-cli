//! The four located finding kinds, computed from the slice's own G-code and the exported
//! mesh in the proven plate frame, then mapped to named features.
use super::features::{FeatureTable, Mapping, r4};
use super::gcode::{Gcode, Layer, Role};
use super::grid::{
    self, ANY_SUPPORT, Grid, INTERFACE, MODEL, SECTION, SUPPORT, Window, capsule, dilate,
    fill_even_odd,
};
use super::mesh::{Affine, FaceIndex, LayerBuckets, Tri, area_normal, section};
use super::thin::ThinSample;
use super::width::{Scan, Width, WidthStatus, deposited_width};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

pub struct Policy {
    pub line_width: f64,
    pub cell_mm: f64,
    pub max_raster_cells: usize,
    pub island_xy_tolerance_mm: f64,
    pub island_min_area_mm2: f64,
    pub support_top_gap_mm: f64,
    pub support_bottom_gap_mm: f64,
    pub support_xy_gap_mm: f64,
    pub contact_xy_tolerance_mm: f64,
    pub contact_z_tolerance_mm: f64,
    pub contact_min_area_mm2: f64,
    pub contact_link_layers: usize,
    pub overhang_min_deg: f64,
    pub overhang_min_patch_area_mm2: f64,
    pub overhang_bed_exclusion_mm: f64,
    pub thin_threshold_mm: f64,
    pub thin_cluster_link_mm: f64,
    pub thin_window_mm: f64,
    pub thin_absent_coverage: f64,
    pub thin_partial_coverage: f64,
    /// Samples on faces steeper than this |normal z| are thin vertically; an XY section
    /// coverage check does not apply to them.
    pub thin_gcode_max_abs_normal_z: f64,
    /// Half-length of the deposited-width scan line through each probe.
    pub thin_width_scan_mm: f64,
    pub thin_width_step_mm: f64,
    pub face_search_radius_mm: f64,
    pub mapping_points: usize,
    pub max_findings_per_kind: usize,
}

pub struct Context<'a> {
    pub gcode: &'a Gcode,
    pub tris: &'a [Tri],
    pub buckets: &'a LayerBuckets,
    pub faces: &'a FaceIndex,
    pub table: &'a FeatureTable,
    pub to_model: Affine,
    pub to_plate: Affine,
    pub policy: &'a Policy,
    pub deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    ThinWall,
    FloatingIsland,
    Overhang,
    SupportContact,
}
impl Kind {
    pub const ALL: [Kind; 4] = [
        Kind::ThinWall,
        Kind::FloatingIsland,
        Kind::Overhang,
        Kind::SupportContact,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Kind::ThinWall => "thin_wall",
            Kind::FloatingIsland => "floating_island",
            Kind::Overhang => "overhang",
            Kind::SupportContact => "support_contact",
        }
    }
}

pub struct Finding {
    pub kind: Kind,
    /// 0-based print layer, None when the location lies outside the examined layers.
    pub layer: Option<usize>,
    pub z_mm: f64,
    pub point: [f64; 3],
    pub bbox_xy: [[f64; 2]; 2],
    pub measured: Value,
    /// Larger is worse; used only for deterministic ordering and the per-feature worst.
    pub severity: f64,
    /// The measured quantity used as a feature's "worst" for this kind.
    pub worst_value: f64,
    pub mapping: Mapping,
    pub evidence: Value,
}

impl Finding {
    pub fn to_json(&self, to_model: &Affine) -> Value {
        let p = self.point;
        json!({
            "kind": self.kind.name(),
            "layer": self.layer,
            "z_mm": r4(self.z_mm),
            "plate": {"point_mm": p.map(r4), "bbox_xy_mm": self.bbox_xy.map(|q| q.map(r4))},
            "model": {"point_mm": to_model.apply(p).map(r4)},
            "measured": self.measured,
            "features": self.mapping.features,
            "unnamed_share": self.mapping.unnamed_share,
            "unmapped_share": self.mapping.unmapped_share,
            "fragile": self.mapping.fragile(),
            "evidence": {
                "detail": self.evidence,
                "mapping": {"points": self.mapping.evidence_points,
                    "max_face_distance_mm": self.mapping.max_face_distance_mm,
                    "export_faces_sample": self.mapping.faces},
            },
        })
    }
}

pub struct Outcome {
    pub findings: Vec<Finding>,
    pub examined_layers: usize,
    pub layer_pass_complete: bool,
    pub stop_reason: Option<String>,
    pub notes: Vec<String>,
    pub raster: Value,
    pub thin_gcode: Value,
    /// Located groups of sub-printable crease, sheet and contact hits (not findings).
    pub thin_artefacts: Vec<ArtefactGroup>,
    pub overhang_suppressed: Value,
}

pub struct ArtefactGroup {
    pub layer: Option<usize>,
    pub point: [f64; 3],
    pub bbox_xy: [[f64; 2]; 2],
    pub samples: usize,
    pub min_thickness_mm: f64,
    pub witnesses: BTreeMap<&'static str, usize>,
    pub gcode_width: BTreeMap<&'static str, usize>,
    pub max_deposited_width_mm: Option<f64>,
    pub mapping: Mapping,
    pub export_faces: Vec<u32>,
}

impl ArtefactGroup {
    pub fn to_json(&self, to_model: &Affine) -> Value {
        json!({
            "layer": self.layer, "plate": {"point_mm": self.point.map(r4), "bbox_xy_mm": self.bbox_xy.map(|q| q.map(r4))},
            "model": {"point_mm": to_model.apply(self.point).map(r4)},
            "samples": self.samples, "min_thickness_mm": r4(self.min_thickness_mm),
            "witnesses": self.witnesses, "gcode_width_status": self.gcode_width,
            "max_deposited_width_mm": self.max_deposited_width_mm.map(r4),
            "features": self.mapping.features, "unnamed_share": self.mapping.unnamed_share,
            "export_faces": compact_runs(&self.export_faces, 16),
        })
    }
}

/// Position in `layers` of the layer whose slab (z_bottom, z_top] holds z.
pub fn layer_at(layers: &[Layer], z: f64) -> Option<usize> {
    let i = layers.partition_point(|l| l.z_top < z - 1e-9);
    (i < layers.len() && z > layers[i].z_bottom() - 1e-9).then_some(i)
}

fn line_ranges(mut lines: Vec<u32>, cap: usize) -> Value {
    lines.sort_unstable();
    lines.dedup();
    let total = lines.len();
    let mut ranges: Vec<[u32; 2]> = Vec::new();
    for l in lines {
        match ranges.last_mut() {
            Some(r) if l <= r[1] + 4 => r[1] = l,
            _ => ranges.push([l, l]),
        }
    }
    let truncated = ranges.len() > cap;
    ranges.truncate(cap);
    json!({"line_ranges": ranges, "lines": total, "ranges_truncated": truncated})
}

struct Uf(Vec<u32>);
impl Uf {
    fn new(n: usize) -> Self {
        Self((0..n as u32).collect())
    }
    fn find(&mut self, mut a: u32) -> u32 {
        while self.0[a as usize] != a {
            self.0[a as usize] = self.0[self.0[a as usize] as usize];
            a = self.0[a as usize];
        }
        a
    }
    fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            let (lo, hi) = (a.min(b), a.max(b));
            self.0[hi as usize] = lo;
        }
    }
}

fn grid_for(ctx: &Context<'_>, notes: &mut Vec<String>) -> Grid {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for t in ctx.tris {
        for p in t {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
    }
    for s in &ctx.gcode.segs {
        for p in [s.a, s.b] {
            lo = [lo[0].min(p[0] as f64), lo[1].min(p[1] as f64)];
            hi = [hi[0].max(p[0] as f64), hi[1].max(p[1] as f64)];
        }
    }
    let margin = 2.0 + ctx.policy.line_width;
    lo = [lo[0] - margin, lo[1] - margin];
    hi = [hi[0] + margin, hi[1] + margin];
    let mut cell = ctx.policy.cell_mm;
    let area = (hi[0] - lo[0]) * (hi[1] - lo[1]);
    if area / (cell * cell) > ctx.policy.max_raster_cells as f64 {
        cell = ((area / ctx.policy.max_raster_cells as f64).sqrt() * 100.0).ceil() / 100.0;
        notes.push(format!(
            "raster cell widened from {} to {cell} mm to stay within max_raster_cells {}",
            ctx.policy.cell_mm, ctx.policy.max_raster_cells
        ));
    }
    Grid {
        x0: lo[0],
        y0: lo[1],
        cell,
        nx: ((hi[0] - lo[0]) / cell).ceil() as usize + 1,
        ny: ((hi[1] - lo[1]) / cell).ceil() as usize + 1,
    }
}

struct RingLayer {
    pos: usize,
    mask: Vec<u8>,
    win: Window,
    has_support: bool,
}

struct Patch {
    pos: usize,
    bbox: Window,
    cells: usize,
    kinds: u8,
    area_by_kind: [f64; 3],
    sum: [f64; 2],
    points: Vec<[f64; 3]>,
    lines: Vec<u32>,
}

fn sample_cells(cells: &[u32], n: usize) -> impl Iterator<Item = u32> + '_ {
    let stride = cells.len().div_ceil(n.max(1)).max(1);
    cells.iter().copied().step_by(stride)
}

pub fn analyse(ctx: &Context<'_>, thin: &[ThinSample]) -> Outcome {
    let p = ctx.policy;
    let g = ctx.gcode;
    let mut notes = Vec::new();
    let grid = grid_for(ctx, &mut notes);
    let cells = grid.cells();
    let cell_area = grid.cell * grid.cell;
    let min_h = g
        .layers
        .iter()
        .map(|l| l.height)
        .filter(|h| *h > 0.0)
        .fold(f64::INFINITY, f64::min)
        .max(0.01);
    let lookback = p.support_top_gap_mm.max(p.support_bottom_gap_mm) + p.contact_z_tolerance_mm;
    let ring_len = ((lookback / min_h).ceil() as usize + 1).clamp(2, 8);
    let k_island = (p.island_xy_tolerance_mm / grid.cell).ceil() as usize;
    let k_side = ((p.support_xy_gap_mm + p.contact_xy_tolerance_mm) / grid.cell).ceil() as usize;
    let mut pool: Vec<Vec<u8>> = Vec::new();
    let mut ring: std::collections::VecDeque<RingLayer> = Default::default();
    let mut dil = vec![0u8; cells];
    let mut side = vec![0u8; cells];
    let mut con = vec![0u8; cells];
    let mut sec = vec![0u8; cells];
    let mut labels = vec![0u32; cells];
    let mut findings: Vec<Finding> = Vec::new();
    let mut patches: Vec<Patch> = Vec::new();
    // Thin samples by layer (plate frame).
    let thin_plate: Vec<[f64; 3]> = thin.iter().map(|s| ctx.to_plate.apply(s.point)).collect();
    let mut thin_by_layer: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, q) in thin_plate.iter().enumerate() {
        if let Some(l) = layer_at(&g.layers, q[2]) {
            thin_by_layer.entry(l).or_default().push(i);
        }
    }
    // (section cells, covered cells, layer position)
    let mut thin_cover: Vec<Option<(usize, usize, usize)>> = vec![None; thin.len()];
    let mut thin_horizontal = vec![false; thin.len()];
    let mut thin_width: Vec<Option<Width>> = vec![None; thin.len()];
    let scan = Scan {
        scan_mm: p.thin_width_scan_mm,
        step_mm: p.thin_width_step_mm,
        line_width: p.line_width,
        threshold_mm: p.thin_threshold_mm,
    };
    let thin_r = p.thin_window_mm;
    let mut examined = 0usize;
    let mut stop_reason = None;
    for (li, layer) in g.layers.iter().enumerate() {
        if Instant::now() >= ctx.deadline {
            stop_reason = Some(format!(
                "elapsed-time budget reached before layer {}",
                layer.index
            ));
            break;
        }
        let mut cur = pool.pop().unwrap_or_else(|| vec![0u8; cells]);
        let mut win = Window::default();
        let mut has_support = false;
        for s in &g.segs[layer.segs.clone()] {
            let bit = match s.role {
                Role::Support => SUPPORT,
                Role::SupportInterface => INTERFACE,
                _ => MODEL,
            };
            has_support |= s.role.is_support();
            let w = if s.w > 0.0 { s.w as f64 } else { p.line_width };
            let a = [s.a[0] as f64, s.a[1] as f64];
            let b = [s.b[0] as f64, s.b[1] as f64];
            win = win.union(capsule(&grid, &mut cur, bit, a, b, w / 2.0));
        }
        let z_bot = layer.z_bottom();
        // ---------------------------------------------------------------- floating islands
        if li > 0 && !win.is_empty() {
            let sources: Vec<&[u8]> = ring
                .iter()
                .filter(|r| {
                    r.pos + 1 == li
                        || g.layers[r.pos].z_top
                            >= z_bot - (p.support_top_gap_mm + p.contact_z_tolerance_mm)
                })
                .map(|r| r.mask.as_slice())
                .collect();
            let dw = win.grow(k_island, &grid);
            dilate(&grid, &sources, MODEL | ANY_SUPPORT, k_island, dw, &mut dil);
            for comp in grid::components(&grid, &cur, MODEL, win, &mut labels, usize::MAX) {
                if comp.cells.iter().any(|&c| dil[c as usize] != 0) {
                    continue;
                }
                let area = comp.cells.len() as f64 * cell_area;
                if area < p.island_min_area_mm2 {
                    continue;
                }
                let mut sum = [0.0; 2];
                for &c in &comp.cells {
                    let q = grid.centre(c as usize % grid.nx, c as usize / grid.nx);
                    sum = [sum[0] + q[0], sum[1] + q[1]];
                }
                let n = comp.cells.len() as f64;
                let points: Vec<[f64; 3]> = sample_cells(&comp.cells, p.mapping_points)
                    .map(|c| {
                        let q = grid.centre(c as usize % grid.nx, c as usize / grid.nx);
                        [q[0], q[1], layer.z_mid()]
                    })
                    .collect();
                let mut sorted = comp.cells.clone();
                sorted.sort_unstable();
                let lines: Vec<u32> = g.segs[layer.segs.clone()]
                    .iter()
                    .filter(|s| s.role.is_model())
                    .filter(|s| {
                        let m = [(s.a[0] + s.b[0]) as f64 / 2.0, (s.a[1] + s.b[1]) as f64 / 2.0];
                        grid.cell_of(m)
                            .is_some_and(|(x, y)| sorted.binary_search(&(grid.at(x, y) as u32)).is_ok())
                    })
                    .map(|s| s.line)
                    .collect();
                let lo = grid.centre(comp.bbox.x0, comp.bbox.y0);
                let hi = grid.centre(comp.bbox.x1 - 1, comp.bbox.y1 - 1);
                let mapping = ctx.table.shares_of_points(ctx.tris, ctx.faces, &points, p.face_search_radius_mm);
                findings.push(Finding {
                    kind: Kind::FloatingIsland,
                    layer: Some(layer.index),
                    z_mm: layer.z_top,
                    point: [sum[0] / n, sum[1] / n, layer.z_mid()],
                    bbox_xy: [lo, hi],
                    measured: json!({"area_mm2": r4(area), "layer_height_mm": r4(layer.height),
                        "beneath_rule": "no model or support extrusion within the XY tolerance in the previous layer or in support layers within the top Z gap"}),
                    severity: area,
                    worst_value: area,
                    mapping,
                    evidence: json!({"gcode": line_ranges(lines, 16), "layer_z_top_mm": r4(layer.z_top)}),
                });
            }
        }
        // ---------------------------------------------------------------- support contacts
        let ring_support = ring.iter().any(|r| r.has_support);
        if (has_support || ring_support) && !win.is_empty() {
            let mut cwin = Window::default();
            // Model resting on support below (within the top Z gap), with no model between.
            let under: Vec<usize> = ring
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    let zt = g.layers[r.pos].z_top;
                    r.has_support
                        && zt >= z_bot - (p.support_top_gap_mm + p.contact_z_tolerance_mm)
                        && zt <= z_bot + p.contact_z_tolerance_mm
                })
                .map(|(i, _)| i)
                .collect();
            for &ri in &under {
                for iy in win.y0..win.y1 {
                    for ix in win.x0..win.x1 {
                        let c = grid.at(ix, iy);
                        if cur[c] & MODEL == 0 || ring[ri].mask[c] & ANY_SUPPORT == 0 {
                            continue;
                        }
                        if ring.iter().skip(ri + 1).any(|r| r.mask[c] & MODEL != 0) {
                            continue;
                        }
                        con[c] |= 1;
                        cwin = cwin.union(Window { x0: ix, y0: iy, x1: ix + 1, y1: iy + 1 });
                    }
                }
            }
            if has_support {
                let sw = win.grow(k_side, &grid);
                dilate(&grid, &[&cur], MODEL, k_side, sw, &mut side);
                let prev = ring.back().filter(|r| r.pos + 1 == li);
                let base_src: Vec<&RingLayer> = ring
                    .iter()
                    .filter(|r| {
                        g.layers[r.pos].z_top
                            >= z_bot - (p.support_bottom_gap_mm + p.contact_z_tolerance_mm)
                    })
                    .collect();
                for iy in win.y0..win.y1 {
                    for ix in win.x0..win.x1 {
                        let c = grid.at(ix, iy);
                        if cur[c] & ANY_SUPPORT == 0 {
                            continue;
                        }
                        let mut bits = 0;
                        if side[c] != 0 {
                            bits |= 2;
                        }
                        if prev.is_none_or(|r| r.mask[c] & ANY_SUPPORT == 0)
                            && base_src.iter().any(|r| r.mask[c] & MODEL != 0)
                        {
                            bits |= 4;
                        }
                        if bits != 0 {
                            con[c] |= bits;
                            cwin = cwin.union(Window { x0: ix, y0: iy, x1: ix + 1, y1: iy + 1 });
                        }
                    }
                }
            }
            if !cwin.is_empty() {
                for comp in grid::components(&grid, &con, 7, cwin, &mut labels, usize::MAX) {
                    let mut kinds = 0u8;
                    let mut area_by_kind = [0.0; 3];
                    let mut sum = [0.0; 2];
                    for &c in &comp.cells {
                        let bits = con[c as usize];
                        kinds |= bits;
                        for (k, a) in area_by_kind.iter_mut().enumerate() {
                            if bits & (1 << k) != 0 {
                                *a += cell_area;
                            }
                        }
                        let q = grid.centre(c as usize % grid.nx, c as usize / grid.nx);
                        sum = [sum[0] + q[0], sum[1] + q[1]];
                    }
                    let points: Vec<[f64; 3]> = sample_cells(&comp.cells, p.mapping_points)
                        .map(|c| {
                            let q = grid.centre(c as usize % grid.nx, c as usize / grid.nx);
                            let bits = con[c as usize];
                            // Under: the model's bottom; beside: mid layer; on model: its top.
                            let z = if bits & 1 != 0 || bits & 4 != 0 {
                                z_bot
                            } else {
                                layer.z_mid()
                            };
                            [q[0], q[1], z]
                        })
                        .collect();
                    let mut sorted = comp.cells.clone();
                    sorted.sort_unstable();
                    let lines: Vec<u32> = g.segs[layer.segs.clone()]
                        .iter()
                        .filter(|s| {
                            let m = [(s.a[0] + s.b[0]) as f64 / 2.0, (s.a[1] + s.b[1]) as f64 / 2.0];
                            grid.cell_of(m).is_some_and(|(x, y)| {
                                sorted.binary_search(&(grid.at(x, y) as u32)).is_ok()
                            })
                        })
                        .map(|s| s.line)
                        .collect();
                    patches.push(Patch {
                        pos: li,
                        bbox: comp.bbox,
                        cells: comp.cells.len(),
                        kinds,
                        area_by_kind,
                        sum,
                        points,
                        lines,
                    });
                }
                for iy in cwin.y0..cwin.y1 {
                    let base = iy * grid.nx;
                    con[base + cwin.x0..base + cwin.x1].fill(0);
                }
            }
        }
        // ---------------------------------------------------------------- thin-wall G-code check
        if let Some(samples) = thin_by_layer.get(&li) {
            let segs = section(ctx.tris, ctx.buckets.layer(li), layer.z_mid());
            let flat: Vec<[[f64; 2]; 2]> = segs.iter().map(|(s, _)| *s).collect();
            let swin = fill_even_odd(&grid, &mut sec, SECTION, &flat);
            let reach = (thin_r / grid.cell).ceil() as i64;
            for &si in samples {
                let q = thin_plate[si];
                let (_, normal) = area_normal(&ctx.tris[thin[si].face as usize]);
                let Some(n) = normal.filter(|n| n[2].abs() <= p.thin_gcode_max_abs_normal_z) else {
                    thin_horizontal[si] = true;
                    continue;
                };
                let nxy = n[0].hypot(n[1]);
                thin_width[si] = Some(deposited_width(
                    &g.segs[layer.segs.clone()],
                    [q[0], q[1]],
                    [-n[0] / nxy, -n[1] / nxy],
                    thin[si].estimate_mm,
                    &scan,
                ));
                let Some((hx, hy)) = grid.cell_of([q[0], q[1]]) else {
                    continue;
                };
                let (mut in_section, mut covered) = (0usize, 0usize);
                for dy in -reach..=reach {
                    for dx in -reach..=reach {
                        let (x, y) = (hx as i64 + dx, hy as i64 + dy);
                        if x < 0 || y < 0 || x >= grid.nx as i64 || y >= grid.ny as i64 {
                            continue;
                        }
                        let cc = grid.centre(x as usize, y as usize);
                        if (cc[0] - q[0]).hypot(cc[1] - q[1]) > thin_r {
                            continue;
                        }
                        let c = grid.at(x as usize, y as usize);
                        if sec[c] & SECTION != 0 {
                            in_section += 1;
                            if cur[c] & MODEL != 0 {
                                covered += 1;
                            }
                        }
                    }
                }
                thin_cover[si] = Some((in_section, covered, li));
            }
            for iy in swin.y0..swin.y1 {
                let base = iy * grid.nx;
                sec[base + swin.x0..base + swin.x1].fill(0);
            }
        }
        examined = li + 1;
        // ---------------------------------------------------------------- ring
        ring.push_back(RingLayer {
            pos: li,
            mask: std::mem::take(&mut cur),
            win,
            has_support,
        });
        while ring.len() > ring_len {
            let mut old = ring.pop_front().expect("nonempty ring");
            for iy in old.win.y0..old.win.y1 {
                let base = iy * grid.nx;
                old.mask[base + old.win.x0..base + old.win.x1].fill(0);
            }
            pool.push(old.mask);
        }
    }
    let layer_pass_complete = stop_reason.is_none();

    // -------------------------------------------------------------------- contact clusters
    let mut uf = Uf::new(patches.len());
    let k_link = (p.line_width / grid.cell).ceil() as usize;
    let mut by_layer: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, pt) in patches.iter().enumerate() {
        by_layer.entry(pt.pos).or_default().push(i);
    }
    for (i, pt) in patches.iter().enumerate() {
        let grown = pt.bbox.grow(k_link, &grid);
        for back in 1..=p.contact_link_layers {
            let Some(prev) = pt.pos.checked_sub(back).and_then(|l| by_layer.get(&l)) else {
                continue;
            };
            for &j in prev {
                let o = patches[j].bbox;
                if o.x0 < grown.x1 && grown.x0 < o.x1 && o.y0 < grown.y1 && grown.y0 < o.y1 {
                    uf.union(i as u32, j as u32);
                }
            }
        }
    }
    let mut clusters: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for i in 0..patches.len() {
        clusters.entry(uf.find(i as u32)).or_default().push(i);
    }
    for members in clusters.values() {
        let area: f64 = members.iter().map(|&i| patches[i].cells as f64 * cell_area).sum();
        if area < p.contact_min_area_mm2 {
            continue;
        }
        let rep = *members
            .iter()
            .max_by(|&&a, &&b| {
                patches[a]
                    .cells
                    .cmp(&patches[b].cells)
                    .then_with(|| patches[b].pos.cmp(&patches[a].pos))
            })
            .expect("nonempty cluster");
        let rp = &patches[rep];
        let rl = &g.layers[rp.pos];
        let mut kinds = 0u8;
        let mut by_kind = [0.0; 3];
        let mut bb = Window::default();
        let mut points = Vec::new();
        let mut lines = Vec::new();
        let (mut zlo, mut zhi) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut llo, mut lhi) = (usize::MAX, 0usize);
        for &i in members {
            let pt = &patches[i];
            kinds |= pt.kinds;
            for k in 0..3 {
                by_kind[k] += pt.area_by_kind[k];
            }
            bb = bb.union(pt.bbox);
            let l = &g.layers[pt.pos];
            zlo = zlo.min(l.z_bottom());
            zhi = zhi.max(l.z_top);
            llo = llo.min(l.index);
            lhi = lhi.max(l.index);
            lines.extend_from_slice(&pt.lines);
        }
        // Evidence points spread over the cluster's layers.
        let per = (p.mapping_points / members.len().max(1)).max(1);
        for &i in members {
            points.extend(patches[i].points.iter().take(per).copied());
        }
        points.truncate(p.mapping_points.max(1) * 2);
        let mapping = ctx.table.shares_of_points(ctx.tris, ctx.faces, &points, p.face_search_radius_mm);
        let names = [(1u8, "under_model"), (2, "beside_model"), (4, "on_model")];
        let kind_list: Vec<&str> = names.iter().filter(|(b, _)| kinds & b != 0).map(|(_, n)| *n).collect();
        let n = rp.cells as f64;
        findings.push(Finding {
            kind: Kind::SupportContact,
            layer: Some(rl.index),
            z_mm: rl.z_top,
            point: [rp.sum[0] / n, rp.sum[1] / n, rl.z_bottom()],
            bbox_xy: [grid.centre(bb.x0, bb.y0), grid.centre(bb.x1 - 1, bb.y1 - 1)],
            measured: json!({"contact_area_mm2": r4(area),
                "area_by_contact_mm2": {"under_model": r4(by_kind[0]), "beside_model": r4(by_kind[1]), "on_model": r4(by_kind[2])},
                "contact": kind_list, "layers": [llo, lhi], "z_range_mm": [r4(zlo), r4(zhi)],
                "representative_layer_area_mm2": r4(n * cell_area)}),
            severity: area,
            worst_value: area,
            mapping,
            evidence: json!({"gcode": line_ranges(lines, 16),
                "rule": "support or interface beads under model material within the top Z gap, within the XY gap beside model beads, or starting on model within the bottom Z gap"}),
        });
    }

    // -------------------------------------------------------------------- overhang patches
    let (overhangs, suppressed) = overhang_findings(ctx, &g.layers[..examined]);
    findings.extend(overhangs);

    // -------------------------------------------------------------------- thin clusters
    let (thin_gcode, thin_artefacts) =
        thin_findings(ctx, thin, &thin_plate, &thin_cover, &thin_horizontal, &thin_width, &mut findings);

    if !layer_pass_complete {
        notes.push("Layers after the stop were not examined; no finding kind is clean there.".into());
    }
    Outcome {
        findings,
        examined_layers: examined,
        layer_pass_complete,
        stop_reason,
        notes,
        raster: json!({"cell_mm": grid.cell, "cells": cells, "nx": grid.nx, "ny": grid.ny,
            "ring_layers": ring_len, "island_xy_tolerance_cells": k_island, "side_gap_cells": k_side}),
        thin_gcode,
        thin_artefacts,
        overhang_suppressed: suppressed,
    }
}

fn overhang_findings(ctx: &Context<'_>, layers: &[Layer]) -> (Vec<Finding>, Value) {
    let p = ctx.policy;
    let g = ctx.gcode;
    let min_sin = p.overhang_min_deg.to_radians().sin();
    let mut flagged: Vec<(u32, f64, f64)> = Vec::new(); // face, area, psi deg
    for (i, t) in ctx.tris.iter().enumerate() {
        let (area, n) = area_normal(t);
        let Some(n) = n else { continue };
        if -n[2] < min_sin {
            continue;
        }
        let zmax = t.iter().map(|q| q[2]).fold(f64::NEG_INFINITY, f64::max);
        if zmax <= p.overhang_bed_exclusion_mm {
            continue;
        }
        flagged.push((i as u32, area, (-n[2]).clamp(-1.0, 1.0).asin().to_degrees()));
    }
    let mut uf = Uf::new(flagged.len());
    let mut seen: HashMap<[u64; 3], u32> = HashMap::new();
    for (k, &(f, _, _)) in flagged.iter().enumerate() {
        for q in &ctx.tris[f as usize] {
            let key = q.map(f64::to_bits);
            match seen.get(&key) {
                Some(&o) => uf.union(k as u32, o),
                None => {
                    seen.insert(key, k as u32);
                }
            }
        }
    }
    let mut groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for k in 0..flagged.len() {
        groups.entry(uf.find(k as u32)).or_default().push(k);
    }
    // Typed overhang/bridge beads of the slice, by layer position.
    // (layer position, midpoint, line, length, is an overhang wall rather than a bridge)
    let mut typed: Vec<(usize, [f64; 2], u32, f64, bool)> = Vec::new();
    for (li, l) in layers.iter().enumerate() {
        for s in &g.segs[l.segs.clone()] {
            if matches!(s.role, Role::OverhangWall | Role::Bridge) {
                let len = ((s.b[0] - s.a[0]) as f64).hypot((s.b[1] - s.a[1]) as f64);
                typed.push((
                    li,
                    [(s.a[0] + s.b[0]) as f64 / 2.0, (s.a[1] + s.b[1]) as f64 / 2.0],
                    s.line,
                    len,
                    s.role == Role::OverhangWall,
                ));
            }
        }
    }
    let mut typed_by_layer: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, t) in typed.iter().enumerate() {
        typed_by_layer.entry(t.0).or_default().push(i);
    }
    let mut typed_used = vec![false; typed.len()];
    let mut out = Vec::new();
    let (mut small, mut small_area) = (0usize, 0.0f64);
    for members in groups.values() {
        let area: f64 = members.iter().map(|&k| flagged[k].1).sum();
        if area < p.overhang_min_patch_area_mm2 {
            small += 1;
            small_area += area;
            continue;
        }
        let mut c = [0.0; 3];
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut psi_max: f64 = 0.0;
        let mut psi_mean = 0.0;
        let mut faces: Vec<(u32, f64)> = Vec::with_capacity(members.len());
        for &k in members {
            let (f, a, psi) = flagged[k];
            let t = &ctx.tris[f as usize];
            for q in t {
                for d in 0..3 {
                    c[d] += a * q[d] / 3.0;
                    lo[d] = lo[d].min(q[d]);
                    hi[d] = hi[d].max(q[d]);
                }
            }
            psi_max = psi_max.max(psi);
            psi_mean += a * psi;
            faces.push((f, a));
        }
        c = c.map(|v| v / area);
        let first = layer_at(layers, lo[2] + 1e-6);
        let last = layer_at(layers, hi[2]).or_else(|| layers.len().checked_sub(1));
        let mut lines = Vec::new();
        let mut typed_len = 0.0;
        if let Some(first) = first {
            let last = last.unwrap_or(first).max(first);
            let grow = p.line_width;
            for li in first.saturating_sub(1)..=(last + 1).min(layers.len().saturating_sub(1)) {
                for &ti in typed_by_layer.get(&li).map(Vec::as_slice).unwrap_or(&[]) {
                    let (_, m, line, len, _) = typed[ti];
                    if m[0] >= lo[0] - grow && m[0] <= hi[0] + grow && m[1] >= lo[1] - grow && m[1] <= hi[1] + grow {
                        typed_used[ti] = true;
                        lines.push(line);
                        typed_len += len;
                    }
                }
            }
        }
        let mapping = ctx.table.shares_of_faces(&faces);
        let mut face_ids: Vec<u32> = members.iter().map(|&k| flagged[k].0).collect();
        face_ids.sort_unstable();
        out.push(Finding {
            kind: Kind::Overhang,
            layer: first.map(|i| layers[i].index),
            z_mm: lo[2],
            point: c,
            bbox_xy: [[lo[0], lo[1]], [hi[0], hi[1]]],
            measured: json!({"area_mm2": r4(area), "max_from_vertical_deg": r4(psi_max),
                "mean_from_vertical_deg": r4(psi_mean / area), "threshold_deg": p.overhang_min_deg,
                "z_range_mm": [r4(lo[2]), r4(hi[2])], "faces": members.len()}),
            severity: area,
            worst_value: area,
            mapping,
            evidence: json!({"source": "export_mesh",
                "export_faces": compact_runs(&face_ids, 16),
                "gcode_typed_overhang": {"beads": lines.len(), "length_mm": r4(typed_len),
                    "examined": first.is_some(), "lines": line_ranges(lines, 16)}}),
        });
    }
    // Typed overhang walls with no mesh patch: cluster by 2 mm cells over adjacent layers.
    // Bridges alone (including internal bridges over infill) are evidence, not findings.
    let rest: Vec<usize> = (0..typed.len()).filter(|&i| !typed_used[i] && typed[i].4).collect();
    let cellsz = 2.0;
    let key = |t: &(usize, [f64; 2], u32, f64, bool)| {
        (t.0 as i64, (t.1[0] / cellsz).floor() as i64, (t.1[1] / cellsz).floor() as i64)
    };
    let mut index: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
    for (k, &i) in rest.iter().enumerate() {
        index.entry(key(&typed[i])).or_default().push(k);
    }
    let mut uf = Uf::new(rest.len());
    for (k, &i) in rest.iter().enumerate() {
        let (l, x, y) = key(&typed[i]);
        for dl in -1..=0 {
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(v) = index.get(&(l + dl, x + dx, y + dy)) {
                        for &o in v {
                            uf.union(k as u32, o as u32);
                        }
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for k in 0..rest.len() {
        groups.entry(uf.find(k as u32)).or_default().push(rest[k]);
    }
    for members in groups.values() {
        let len: f64 = members.iter().map(|&i| typed[i].3).sum();
        let first = members.iter().map(|&i| typed[i].0).min().unwrap_or(0);
        let l = &layers[first];
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        let mut c = [0.0; 2];
        for &i in members {
            let m = typed[i].1;
            lo = [lo[0].min(m[0]), lo[1].min(m[1])];
            hi = [hi[0].max(m[0]), hi[1].max(m[1])];
            c = [c[0] + m[0], c[1] + m[1]];
        }
        let n = members.len() as f64;
        let points: Vec<[f64; 3]> = members
            .iter()
            .step_by(members.len().div_ceil(p.mapping_points.max(1)).max(1))
            .map(|&i| [typed[i].1[0], typed[i].1[1], layers[typed[i].0].z_mid()])
            .collect();
        let mapping = ctx.table.shares_of_points(ctx.tris, ctx.faces, &points, p.face_search_radius_mm);
        out.push(Finding {
            kind: Kind::Overhang,
            layer: Some(l.index),
            z_mm: l.z_bottom(),
            point: [c[0] / n, c[1] / n, l.z_mid()],
            bbox_xy: [lo, hi],
            measured: json!({"typed_bead_length_mm": r4(len), "beads": members.len()}),
            severity: 0.0,
            worst_value: 0.0,
            mapping,
            evidence: json!({"source": "gcode_typed_overhang_only",
                "gcode": line_ranges(members.iter().map(|&i| typed[i].2).collect(), 16)}),
        });
    }
    (
        out,
        json!({"patches_below_min_area": small, "area_mm2": r4(small_area), "min_patch_area_mm2": p.overhang_min_patch_area_mm2}),
    )
}

pub fn compact_runs(sorted: &[u32], cap: usize) -> Value {
    let mut runs: Vec<[u32; 2]> = Vec::new();
    for &f in sorted {
        match runs.last_mut() {
            Some(r) if f == r[1] => r[1] = f + 1,
            _ => runs.push([f, f + 1]),
        }
    }
    let truncated = runs.len() > cap;
    runs.truncate(cap);
    json!({"runs": runs, "faces": sorted.len(), "runs_truncated": truncated})
}

/// Single-link clusters of the listed samples within `link` mm (plate frame), each sorted.
fn clusters(plate: &[[f64; 3]], members: &[usize], link: f64) -> Vec<Vec<usize>> {
    let key = |q: &[f64; 3]| [0, 1, 2].map(|k| (q[k] / link).floor() as i64);
    let mut index: HashMap<[i64; 3], Vec<usize>> = HashMap::new();
    for (pos, &i) in members.iter().enumerate() {
        index.entry(key(&plate[i])).or_default().push(pos);
    }
    let mut uf = Uf::new(members.len());
    for (pos, &i) in members.iter().enumerate() {
        let q = plate[i];
        let k = key(&q);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(v) = index.get(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                        for &other in v {
                            let d = [0, 1, 2].map(|a| plate[members[other]][a] - q[a]);
                            if (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() <= link {
                                uf.union(pos as u32, other as u32);
                            }
                        }
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (pos, &i) in members.iter().enumerate() {
        groups.entry(uf.find(pos as u32)).or_default().push(i);
    }
    groups.into_values().collect()
}

fn bbox_of(plate: &[[f64; 3]], members: &[usize]) -> ([[f64; 2]; 2], [f64; 2]) {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    let (mut zlo, mut zhi) = (f64::INFINITY, f64::NEG_INFINITY);
    for &i in members {
        let q = plate[i];
        lo = [lo[0].min(q[0]), lo[1].min(q[1])];
        hi = [hi[0].max(q[0]), hi[1].max(q[1])];
        zlo = zlo.min(q[2]);
        zhi = zhi.max(q[2]);
    }
    ([lo, hi], [zlo, zhi])
}

/// Thin-wall findings and artefact groups. A sample with an artefact witness (crease, sheet,
/// contact) is excluded from findings unless its G-code width is a thin bead, which
/// corroborates a real thin wall; excluded samples are clustered and reported separately.
fn thin_findings(
    ctx: &Context<'_>,
    thin: &[ThinSample],
    plate: &[[f64; 3]],
    cover: &[Option<(usize, usize, usize)>],
    horizontal: &[bool],
    width: &[Option<Width>],
    out: &mut Vec<Finding>,
) -> (Value, Vec<ArtefactGroup>) {
    let p = ctx.policy;
    let g = ctx.gcode;
    let link = p.thin_cluster_link_mm.max(1e-6);
    let status_of = |i: usize| -> (&'static str, Option<f64>) {
        if horizontal[i] {
            return ("horizontal_face", None);
        }
        match cover[i] {
            None => ("not_examined", None),
            Some((0, _, _)) => ("no_section", None),
            Some((s, c, _)) => {
                let f = c as f64 / s as f64;
                (
                    if f < p.thin_absent_coverage {
                        "absent"
                    } else if f < p.thin_partial_coverage {
                        "partial"
                    } else {
                        "present"
                    },
                    Some(f),
                )
            }
        }
    };
    let rank = |s: &str| match s {
        "absent" => 0,
        "partial" => 1,
        "present" => 2,
        "no_section" => 3,
        "horizontal_face" => 4,
        _ => 5,
    };
    let width_name = |i: usize| width[i].map_or("not_measured", |w| w.status.name());
    let corroborated = |i: usize| width[i].is_some_and(|w| w.status == WidthStatus::ThinBead);
    let (mut counts, mut checked) = (BTreeMap::<&str, usize>::new(), 0usize);
    let mut width_counts = BTreeMap::<&str, usize>::new();
    for (i, c) in cover.iter().enumerate() {
        *counts.entry(status_of(i).0).or_default() += 1;
        *width_counts.entry(width_name(i)).or_default() += 1;
        checked += usize::from(c.is_some());
    }
    let (mut kept, mut excluded): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    let mut corroborated_kept = 0usize;
    for i in 0..thin.len() {
        match thin[i].artefact {
            Some(_) if !corroborated(i) => excluded.push(i),
            Some(_) => {
                corroborated_kept += 1;
                kept.push(i);
            }
            None => kept.push(i),
        }
    }
    for members in clusters(plate, &kept, link) {
        let worst = *members
            .iter()
            .min_by(|&&a, &&b| thin[a].estimate_mm.total_cmp(&thin[b].estimate_mm).then(a.cmp(&b)))
            .expect("nonempty");
        let consistent: Vec<usize> = members.iter().copied().filter(|&i| thin[i].consistent).collect();
        let min_consistent = consistent
            .iter()
            .map(|&i| thin[i].estimate_mm)
            .fold(f64::INFINITY, f64::min);
        let mut gstatus = "not_examined";
        let mut min_cov: Option<f64> = None;
        let mut layers_checked: Vec<usize> = Vec::new();
        let mut wstatus: Option<WidthStatus> = None;
        let (mut wmin, mut wmax) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut wcensored = false;
        let mut wmeasured = 0usize;
        for &i in &members {
            let (s, f) = status_of(i);
            if rank(s) < rank(gstatus) {
                gstatus = s;
            }
            if let Some(f) = f {
                min_cov = Some(min_cov.map_or(f, |m: f64| m.min(f)));
            }
            if let Some((_, _, li)) = cover[i] {
                layers_checked.push(g.layers[li].index);
            }
            if let Some(w) = width[i] {
                wmeasured += 1;
                if wstatus.is_none_or(|old| w.status.rank() < old.rank()) {
                    wstatus = Some(w.status);
                }
                wmin = wmin.min(w.width_mm);
                wmax = wmax.max(w.width_mm);
                wcensored |= w.censored;
            }
        }
        layers_checked.sort_unstable();
        layers_checked.dedup();
        let (bbox, zr) = bbox_of(plate, &members);
        let mut faces: Vec<(u32, f64)> = members.iter().map(|&i| (thin[i].face, 1.0)).collect();
        faces.sort_by_key(|f| f.0);
        let mapping = ctx.table.shares_of_faces(&faces);
        let wq = plate[worst];
        let mut confirmed = Vec::new();
        if !consistent.is_empty() {
            confirmed.push("mesh_fm09_consistent");
        }
        if matches!(gstatus, "absent" | "partial") {
            confirmed.push("gcode_missing_or_too_little_extrusion");
        }
        if wstatus == Some(WidthStatus::ThinBead) {
            confirmed.push("gcode_thin_bead_width");
        }
        let face_ids: Vec<u32> = faces.iter().map(|f| f.0).collect();
        let artefacts_kept = members.iter().filter(|&&i| thin[i].artefact.is_some()).count();
        let worst_width = width[worst].map(|w| w.to_json());
        out.push(Finding {
            kind: Kind::ThinWall,
            layer: layer_at(&g.layers, wq[2]).map(|i| g.layers[i].index),
            z_mm: wq[2],
            point: wq,
            bbox_xy: bbox,
            measured: json!({"min_thickness_mm": r4(thin[worst].estimate_mm),
                "min_consistent_thickness_mm": min_consistent.is_finite().then(|| r4(min_consistent)),
                "threshold_mm": r4(p.thin_threshold_mm), "samples_below": members.len(),
                "consistent_below": consistent.len(), "z_range_mm": [r4(zr[0]), r4(zr[1])],
                "deposited_width_mm": wstatus.map(|_| json!({"min": r4(wmin), "max": r4(wmax), "censored_any": wcensored,
                    "status": wstatus.map(|s| s.name()), "samples_measured": wmeasured, "at_min_thickness_sample": worst_width})),
                "artefact_samples_corroborated": artefacts_kept}),
            severity: p.thin_threshold_mm - thin[worst].estimate_mm,
            worst_value: thin[worst].estimate_mm,
            mapping,
            evidence: json!({
                "confirmed_by": confirmed,
                "mesh": {"kernel": "fm09_thickness_screen",
                    "status": if consistent.is_empty() {"fm09_unconfirmed"} else {"fm09_consistent"},
                    "export_faces": compact_runs(&face_ids, 16)},
                "gcode": {"status": gstatus, "min_coverage": min_cov.map(r4),
                    "width_status": wstatus.map(|s| s.name()),
                    "layers_checked": layers_checked.len(), "first_layers": layers_checked.iter().take(8).collect::<Vec<_>>(),
                    "rule": "coverage: fraction of the placed mesh section within the window around each sample that model beads cover; width: contiguous run of model beads (widths from extrusion) along the probe's inward XY normal that meets the wall, thin_bead below the threshold, wide at or above it or censored at the scan end; samples on near-horizontal faces are not XY-checked"},
            }),
        });
    }
    let mut groups = Vec::new();
    for members in clusters(plate, &excluded, link) {
        let worst = *members
            .iter()
            .min_by(|&&a, &&b| thin[a].estimate_mm.total_cmp(&thin[b].estimate_mm).then(a.cmp(&b)))
            .expect("nonempty");
        let mut witnesses = BTreeMap::new();
        let mut gcode_width = BTreeMap::new();
        let mut max_w: Option<f64> = None;
        for &i in &members {
            *witnesses.entry(thin[i].artefact.expect("excluded samples carry a witness").name()).or_default() += 1;
            *gcode_width.entry(width_name(i)).or_default() += 1;
            if let Some(w) = width[i] {
                max_w = Some(max_w.map_or(w.width_mm, |m: f64| m.max(w.width_mm)));
            }
        }
        let (bbox, _) = bbox_of(plate, &members);
        let mut faces: Vec<(u32, f64)> = members.iter().map(|&i| (thin[i].face, 1.0)).collect();
        faces.sort_by_key(|f| f.0);
        let wq = plate[worst];
        groups.push(ArtefactGroup {
            layer: layer_at(&g.layers, wq[2]).map(|i| g.layers[i].index),
            point: wq,
            bbox_xy: bbox,
            samples: members.len(),
            min_thickness_mm: thin[worst].estimate_mm,
            witnesses,
            gcode_width,
            max_deposited_width_mm: max_w,
            mapping: ctx.table.shares_of_faces(&faces),
            export_faces: faces.iter().map(|f| f.0).collect(),
        });
    }
    (
        json!({"samples": thin.len(), "samples_checked": checked, "status_counts": counts,
            "width_status_counts": width_counts,
            "artefact_samples_excluded": excluded.len(), "artefact_samples_corroborated_kept": corroborated_kept,
            "width_scan": {"half_length_mm": p.thin_width_scan_mm, "step_mm": p.thin_width_step_mm}}),
        groups,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(index: usize, z_top: f64, h: f64) -> Layer {
        Layer {
            index,
            z_top,
            height: h,
            segs: 0..0,
            first_line: 0,
            last_line: 0,
        }
    }

    #[test]
    fn layer_lookup_uses_half_open_slabs() {
        let ls = vec![layer(0, 0.2, 0.2), layer(1, 0.36, 0.16), layer(2, 0.52, 0.16)];
        assert_eq!(layer_at(&ls, 0.1), Some(0));
        assert_eq!(layer_at(&ls, 0.2), Some(0));
        assert_eq!(layer_at(&ls, 0.21), Some(1));
        assert_eq!(layer_at(&ls, 0.52), Some(2));
        assert_eq!(layer_at(&ls, 0.6), None);
    }

    #[test]
    fn line_ranges_merge_nearby_lines_and_cap() {
        let v = line_ranges(vec![10, 11, 13, 40, 41, 100], 2);
        assert_eq!(v["line_ranges"], json!([[10, 13], [40, 41]]));
        assert_eq!(v["lines"], 6);
        assert_eq!(v["ranges_truncated"], true);
        assert_eq!(compact_runs(&[1, 2, 3, 7], 8)["runs"], json!([[1, 4], [7, 8]]));
    }
}
