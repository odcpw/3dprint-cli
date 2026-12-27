//! Support contact bond, skin tear and weak-feature release estimates.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::PI;

pub type Pixel = (i32, i32);
pub type Pixels = HashSet<Pixel>;

#[derive(Clone, Copy, Debug)]
pub struct Bead {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub z_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub contact: f64,
    pub weld: f64,
    pub class_code: i8,
    pub in_region: bool,
    pub gcode_line: i32,
}

impl Bead {
    pub fn length_mm(&self) -> f64 {
        (self.end[0] - self.start[0]).hypot(self.end[1] - self.start[1])
    }

    fn midpoint(&self) -> [f64; 2] {
        [
            (self.start[0] + self.end[0]) / 2.0,
            (self.start[1] + self.end[1]) / 2.0,
        ]
    }
}

fn rounded(value: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    (value * scale).round_ties_even() / scale
}

fn layer_key(z: f64) -> i64 {
    (z * 1000.0).round() as i64
}

pub fn section_properties(pixels: &Pixels, pixel_mm: f64) -> (f64, f64, [f64; 2]) {
    if pixels.is_empty() {
        return (0.0, 0.0, [0.0, 0.0]);
    }
    let count = pixels.len() as f64;
    let area = pixel_mm * pixel_mm;
    let (cx, cy) = pixels.iter().fold((0.0, 0.0), |(sx, sy), (ix, iy)| {
        (
            sx + (*ix as f64 + 0.5) * pixel_mm,
            sy + (*iy as f64 + 0.5) * pixel_mm,
        )
    });
    let (cx, cy) = (cx / count, cy / count);
    let (mut ixx, mut iyy, mut ixy) = (0.0, 0.0, 0.0);
    for &(ix, iy) in pixels {
        let x = (ix as f64 + 0.5) * pixel_mm - cx;
        let y = (iy as f64 + 0.5) * pixel_mm - cy;
        ixx += y * y * area;
        iyy += x * x * area;
        ixy += x * y * area;
    }
    ixx += count * area * pixel_mm * pixel_mm / 12.0;
    iyy += count * area * pixel_mm * pixel_mm / 12.0;
    let mean = (ixx + iyy) / 2.0;
    let diff = ((ixx - iyy) / 2.0).hypot(ixy);
    let i_min = mean - diff;
    let angle = 0.5 * (2.0 * ixy).atan2(iyy - ixx) + PI / 2.0;
    let (ux, uy) = (angle.cos(), angle.sin());
    let reach = pixels
        .iter()
        .map(|&(ix, iy)| {
            (((ix as f64 + 0.5) * pixel_mm - cx) * ux + ((iy as f64 + 0.5) * pixel_mm - cy) * uy)
                .abs()
        })
        .fold(0.0_f64, f64::max)
        + pixel_mm / 2.0;
    (count * area, i_min.max(0.0) / reach, [cx, cy])
}

/// Rectangle sections, retaining the second moment rather than inferring it from raster pixels.
pub fn bead_section(beads: &[Bead], indices: &[usize]) -> (f64, f64) {
    let mut parts = Vec::new();
    for &index in indices {
        let Some(bead) = beads.get(index) else {
            continue;
        };
        let length = bead.length_mm();
        let width = bead.width_mm;
        if length <= 0.0 || width <= 0.0 {
            continue;
        }
        let p = bead.midpoint();
        let theta = (bead.end[1] - bead.start[1]).atan2(bead.end[0] - bead.start[0]);
        parts.push((p[0], p[1], length, width, theta));
    }
    let area: f64 = parts.iter().map(|p| p.2 * p.3).sum();
    if area <= 0.0 {
        return (0.0, 0.0);
    }
    let cx = parts.iter().map(|p| p.0 * p.2 * p.3).sum::<f64>() / area;
    let cy = parts.iter().map(|p| p.1 * p.2 * p.3).sum::<f64>() / area;
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for &(x, y, length, width, theta) in &parts {
        let a = length * width;
        let (c, s) = (theta.cos(), theta.sin());
        let along = a * length * length / 12.0;
        let across = a * width * width / 12.0;
        sxx += along * c * c + across * s * s + a * (x - cx).powi(2);
        syy += along * s * s + across * c * c + a * (y - cy).powi(2);
        sxy += (along - across) * c * s + a * (x - cx) * (y - cy);
    }
    let mean = (sxx + syy) / 2.0;
    let diff = ((sxx - syy) / 2.0).hypot(sxy);
    let i_min = (mean - diff).max(0.0);
    let angle = 0.5 * (2.0 * sxy).atan2(sxx - syy) + PI / 2.0;
    let (nx, ny) = (angle.cos(), angle.sin());
    let mut reach: f64 = 0.0;
    for &(x, y, length, width, theta) in &parts {
        let (c, s) = (theta.cos(), theta.sin());
        for u in [-length / 2.0, length / 2.0] {
            for v in [-width / 2.0, width / 2.0] {
                let px = x + u * c - v * s;
                let py = y + u * s + v * c;
                reach = reach.max(((px - cx) * nx + (py - cy) * ny).abs());
            }
        }
    }
    (area, if reach > 0.0 { i_min / reach } else { 0.0 })
}

pub fn rasterise(
    beads: &[Bead],
    indices: &[usize],
    pixel_mm: f64,
    box_mm: [[f64; 2]; 2],
    min_half_mm: f64,
) -> Pixels {
    let mut pixels = Pixels::new();
    for &index in indices {
        let Some(bead) = beads.get(index) else {
            continue;
        };
        let (ax, ay, bx, by) = (bead.start[0], bead.start[1], bead.end[0], bead.end[1]);
        let half = (bead.width_mm / 2.0).max(min_half_mm);
        let lo_x = (ax.min(bx) - half).max(box_mm[0][0]);
        let hi_x = (ax.max(bx) + half).min(box_mm[1][0]);
        let lo_y = (ay.min(by) - half).max(box_mm[0][1]);
        let hi_y = (ay.max(by) + half).min(box_mm[1][1]);
        if lo_x > hi_x || lo_y > hi_y {
            continue;
        }
        let (dx, dy) = (bx - ax, by - ay);
        let length_sq = dx * dx + dy * dy;
        for iy in (lo_y / pixel_mm).floor() as i32..=(hi_y / pixel_mm).floor() as i32 {
            let py = (iy as f64 + 0.5) * pixel_mm;
            for ix in (lo_x / pixel_mm).floor() as i32..=(hi_x / pixel_mm).floor() as i32 {
                let px = (ix as f64 + 0.5) * pixel_mm;
                let f = if length_sq > 0.0 {
                    ((px - ax) * dx + (py - ay) * dy) / length_sq
                } else {
                    0.0
                }
                .clamp(0.0, 1.0);
                let (ex, ey) = (ax + f * dx - px, ay + f * dy - py);
                if ex * ex + ey * ey <= half * half {
                    pixels.insert((ix, iy));
                }
            }
        }
    }
    pixels
}

pub fn dilate(pixels: &Pixels, radius: i32) -> Pixels {
    let mut out = Pixels::new();
    for &(ix, iy) in pixels {
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                if dx * dx + dy * dy <= radius * radius {
                    out.insert((ix + dx, iy + dy));
                }
            }
        }
    }
    out
}

pub fn component(pixels: &Pixels, seeds: &Pixels) -> Pixels {
    let mut found: Pixels = seeds.intersection(pixels).copied().collect();
    let mut pending: Vec<_> = found.iter().copied().collect();
    while let Some((ix, iy)) = pending.pop() {
        for next in [(ix + 1, iy), (ix - 1, iy), (ix, iy + 1), (ix, iy - 1)] {
            if pixels.contains(&next) && found.insert(next) {
                pending.push(next);
            }
        }
    }
    found
}

#[derive(Clone, Copy, Debug)]
pub struct TraceSettings {
    pub pixel_mm: f64,
    pub window_mm: f64,
    pub height_mm: f64,
    pub weld_floor: f64,
    pub drift_mm: f64,
}

impl Default for TraceSettings {
    fn default() -> Self {
        Self {
            pixel_mm: 0.1,
            window_mm: 6.0,
            height_mm: 10.0,
            weld_floor: 0.05,
            drift_mm: 0.25,
        }
    }
}

fn model_layers(beads: &[Bead], model_codes: &HashSet<i8>) -> BTreeMap<i64, Vec<usize>> {
    let mut layers = BTreeMap::new();
    for (index, bead) in beads.iter().enumerate() {
        if model_codes.contains(&bead.class_code) {
            layers
                .entry(layer_key(bead.z_mm))
                .or_insert_with(Vec::new)
                .push(index);
        }
    }
    layers
}

pub fn trace_feature(
    beads: &[Bead],
    layers: &BTreeMap<i64, Vec<usize>>,
    patch: &[usize],
    model_codes: &HashSet<i8>,
    settings: TraceSettings,
) -> Vec<Value> {
    if patch.is_empty() {
        return vec![];
    }
    let pixel = settings.pixel_mm;
    let radius = ((settings.drift_mm / pixel).ceil() as i32).max(1);
    let cx = patch.iter().map(|&k| beads[k].midpoint()[0]).sum::<f64>() / patch.len() as f64;
    let cy = patch.iter().map(|&k| beads[k].midpoint()[1]).sum::<f64>() / patch.len() as f64;
    let w = settings.window_mm;
    let box_mm = [[cx - w, cy - w], [cx + w, cy + w]];
    let edge = [
        ((cx - w) / pixel).floor() as i32 + 1,
        ((cy - w) / pixel).floor() as i32 + 1,
        ((cx + w) / pixel).floor() as i32 - 1,
        ((cy + w) / pixel).floor() as i32 - 1,
    ];
    let z0 = patch
        .iter()
        .map(|&k| beads[k].z_mm)
        .fold(f64::INFINITY, f64::min);
    let thin = 0.75 * pixel;
    let mut seeds = rasterise(beads, patch, pixel, box_mm, thin);
    let mut sections = Vec::new();
    for (&z_key, ids) in layers {
        let z = z_key as f64 / 1000.0;
        if z < z0 - 1e-6 || z > z0 + settings.height_mm {
            continue;
        }
        let covers: Vec<_> = ids
            .iter()
            .filter(|&&k| model_codes.contains(&beads[k].class_code))
            .map(|&k| (k, rasterise(beads, &[k], pixel, box_mm, thin)))
            .collect();
        let all_pixels: Pixels = covers
            .iter()
            .flat_map(|(_, pixels)| pixels.iter().copied())
            .collect();
        let nearby = if sections.is_empty() {
            seeds.clone()
        } else {
            dilate(&seeds, radius)
        };
        let connected = component(&all_pixels, &nearby);
        if connected.is_empty() {
            sections.push(json!({"z_mm":rounded(z,3),"lost":true}));
            break;
        }
        let members: Vec<usize> = covers
            .iter()
            .filter(|(_, pixels)| !pixels.is_disjoint(&connected))
            .map(|(k, _)| *k)
            .collect();
        let (area, section_modulus) = bead_section(beads, &members);
        let welds: Vec<_> = members
            .iter()
            .map(|&k| beads[k].weld)
            .filter(|&w| w >= 0.0)
            .collect();
        let dh = if welds.is_empty() {
            1.0
        } else {
            welds.iter().sum::<f64>() / welds.len() as f64
        };
        let bulk = connected
            .iter()
            .any(|&(ix, iy)| ix <= edge[0] || iy <= edge[1] || ix >= edge[2] || iy >= edge[3]);
        sections.push(json!({
            "z_mm":rounded(z,3),
            "area_mm2":rounded(area,3),
            "s_min_mm3":rounded(section_modulus,4),
            "lever_mm":rounded(z-z0,3),
            "healing":rounded(dh.max(settings.weld_floor),3),
            "bulk":bulk
        }));
        if bulk {
            break;
        }
        seeds = connected;
    }
    sections
}

pub fn skin_tear(
    beads: &[Bead],
    layers: &BTreeMap<i64, Vec<usize>>,
    patch: &[usize],
    model_codes: &HashSet<i8>,
    pixel_mm: f64,
) -> Option<f64> {
    let contacts: Vec<_> = patch
        .iter()
        .map(|&k| &beads[k])
        .filter(|bead| bead.weld >= 0.0)
        .map(|bead| (bead.weld * bead.contact, bead.width_mm * bead.length_mm()))
        .collect();
    if contacts.is_empty() {
        return None;
    }
    let bond = contacts.iter().map(|(w, a)| w * a).sum::<f64>()
        / contacts.iter().map(|(_, a)| a).sum::<f64>();
    let xs: Vec<_> = patch
        .iter()
        .flat_map(|&k| [beads[k].start[0], beads[k].end[0]])
        .collect();
    let ys: Vec<_> = patch
        .iter()
        .flat_map(|&k| [beads[k].start[1], beads[k].end[1]])
        .collect();
    let box_mm = [
        [
            xs.iter().copied().fold(f64::INFINITY, f64::min) - 1.0,
            ys.iter().copied().fold(f64::INFINITY, f64::min) - 1.0,
        ],
        [
            xs.iter().copied().fold(f64::NEG_INFINITY, f64::max) + 1.0,
            ys.iter().copied().fold(f64::NEG_INFINITY, f64::max) + 1.0,
        ],
    ];
    let foot = rasterise(beads, patch, pixel_mm, box_mm, 0.0);
    let z0 = patch
        .iter()
        .map(|&k| beads[k].z_mm)
        .fold(f64::NEG_INFINITY, f64::max);
    let (_, above) = layers
        .iter()
        .find(|(z, _)| **z as f64 / 1000.0 > z0 + 1e-6)?;
    let skin: Vec<_> = above
        .iter()
        .filter(|&&k| model_codes.contains(&beads[k].class_code) && beads[k].weld >= 0.0)
        .filter_map(|&k| {
            let overlap = rasterise(beads, &[k], pixel_mm, box_mm, 0.0)
                .intersection(&foot)
                .count();
            (overlap > 0).then_some((beads[k].weld, overlap))
        })
        .collect();
    if skin.is_empty() {
        return None;
    }
    let holds = skin.iter().map(|(w, n)| *w * *n as f64).sum::<f64>()
        / skin.iter().map(|(_, n)| *n).sum::<usize>() as f64;
    Some(rounded(bond / holds.max(1e-3), 3))
}

pub fn release_risk(
    beads: &[Bead],
    patches: &[Vec<usize>],
    model_codes: &HashSet<i8>,
    sigma_w_mpa: f64,
    settings: TraceSettings,
    skin_mm: f64,
) -> Vec<Value> {
    fn force_n(value: f64) -> f64 {
        rounded(value, if value.abs() < 0.01 { 6 } else { 2 })
    }
    let layers = model_layers(beads, model_codes);
    patches.iter().filter(|patch| !patch.is_empty()).map(|patch| {
        let area: f64 = patch.iter().map(|&k| { let b=beads[k]; b.contact*b.width_mm*b.length_mm() }).sum();
        let welds:Vec<_>=patch.iter().map(|&k| {let b=beads[k];(b.weld,b.contact*b.width_mm*b.length_mm())}).filter(|&(w,_)|w>=0.0).collect();
        let weighted_weld:f64=welds.iter().map(|(w,a)|w*a).sum();
        let bond=sigma_w_mpa*weighted_weld;
        let mut sections=trace_feature(beads,&layers,patch,model_codes,settings);
        let lost=sections.last().and_then(|s|s.get("lost")).and_then(Value::as_bool).unwrap_or(false);
        if lost { sections.pop(); }
        let (mut weakest,mut capacity,mut mode)=(Value::Null,f64::INFINITY,Value::Null);
        for section in &sections {
            let lever=section["lever_mm"].as_f64().unwrap_or(0.0);
            let bulk=section["bulk"].as_bool().unwrap_or(false);
            if lever<skin_mm && !bulk { continue; }
            let strength=sigma_w_mpa*section["healing"].as_f64().unwrap_or(0.0);
            let tension=strength*section["area_mm2"].as_f64().unwrap_or(0.0);
            let bend=strength*section["s_min_mm3"].as_f64().unwrap_or(0.0)/lever.max(0.5);
            let (here,which)=if tension<=bend {(tension,"tension")}else{(bend,"bending")};
            if here<capacity { capacity=here;weakest=section.clone();mode=json!(which); }
        }
        let traced=sections.last().and_then(|s|s.get("bulk")).and_then(Value::as_bool).unwrap_or(false);
        let risk=(traced&&capacity.is_finite()&&capacity>0.0).then(||bond/capacity);
        let x=patch.iter().map(|&k|beads[k].midpoint()[0]).sum::<f64>()/patch.len() as f64;
        let y=patch.iter().map(|&k|beads[k].midpoint()[1]).sum::<f64>()/patch.len() as f64;
        let z=patch.iter().map(|&k|beads[k].z_mm).fold(f64::INFINITY,f64::min);
        json!({
            "at_mm":[rounded(x,2),rounded(y,2),rounded(z,2)],
            "elements":patch.len(),
            "touching_area_mm2":rounded(area,3),
            "mean_healing":if welds.is_empty(){None}else{Some(rounded(weighted_weld/welds.iter().map(|(_,a)|a).sum::<f64>().max(1e-12),3))},
            "bond_n":force_n(bond),
            "feature_n":capacity.is_finite().then(||force_n(capacity)),
            "limit":mode,
            "weakest_section":weakest,
            "feature_is_bulk_at_contact":sections.first().and_then(|s|s.get("bulk")).and_then(Value::as_bool).unwrap_or(false),
            "feature_traced_to_bulk":traced,
            "trace_lost":lost,
            "sections_traced":sections.len(),
            "lower_bound_ratio":(!traced&&capacity.is_finite()&&capacity>0.0).then(||rounded(bond/capacity,3)),
            "risk":risk.map(|value|rounded(value,3)),
            "skin_tear_index":skin_tear(beads,&layers,patch,model_codes,settings.pixel_mm),
            "sections":sections,
            "gcode_line":patch.iter().map(|&k|beads[k].gcode_line).min()
        })
    }).collect()
}

pub fn side_contacts(
    beads: &[Bead],
    support_codes: &HashSet<i8>,
    model_codes: &HashSet<i8>,
    reach_mm: f64,
) -> Value {
    let mut grid: HashMap<(i64, i32, i32), Vec<usize>> = HashMap::new();
    for (k, bead) in beads.iter().enumerate() {
        if model_codes.contains(&bead.class_code) && bead.in_region {
            let [mx, my] = bead.midpoint();
            grid.entry((layer_key(bead.z_mm), mx.floor() as i32, my.floor() as i32))
                .or_default()
                .push(k);
        }
    }
    let (mut clearances, mut touching_area, mut pairs) = (Vec::new(), 0.0, 0);
    for bead in beads {
        if !support_codes.contains(&bead.class_code) || !bead.in_region {
            continue;
        }
        let [mx, my] = bead.midpoint();
        let (gx, gy) = (mx.floor() as i32, my.floor() as i32);
        let mut best = f64::INFINITY;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(indices) = grid.get(&(layer_key(bead.z_mm), gx + dx, gy + dy)) {
                    for &index in indices {
                        let other = beads[index];
                        let d = segment_distance(bead.start, bead.end, other.start, other.end);
                        best = best.min(d - (bead.width_mm + other.width_mm) / 2.0);
                    }
                }
            }
        }
        if best < reach_mm {
            pairs += 1;
            clearances.push(best);
            if best <= 0.0 {
                touching_area += bead.length_mm() * bead.height_mm;
            }
        }
    }
    clearances.sort_by(|a, b| a.total_cmp(b));
    let quantile = |fraction: f64| -> Option<f64> {
        (!clearances.is_empty()).then(|| {
            rounded(
                clearances
                    [((fraction * clearances.len() as f64) as usize).min(clearances.len() - 1)],
                4,
            )
        })
    };
    json!({
        "support_beads_near_model":pairs,
        "clearance_mm_p05_p50_p95":[quantile(0.05),quantile(0.5),quantile(0.95)],
        "touching_beads":clearances.iter().filter(|&&c|c<=0.0).count(),
        "touching_side_area_mm2":rounded(touching_area,3)
    })
}

pub fn segment_distance(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> f64 {
    let point_distance = |p: [f64; 2], s0: [f64; 2], s1: [f64; 2]| {
        let (vx, vy) = (s1[0] - s0[0], s1[1] - s0[1]);
        let length_sq = vx * vx + vy * vy;
        let f = if length_sq > 0.0 {
            ((p[0] - s0[0]) * vx + (p[1] - s0[1]) * vy) / length_sq
        } else {
            0.0
        }
        .clamp(0.0, 1.0);
        (s0[0] + f * vx - p[0]).hypot(s0[1] + f * vy - p[1])
    };
    let cross = |o: [f64; 2], p: [f64; 2], q: [f64; 2]| {
        (p[0] - o[0]) * (q[1] - o[1]) - (p[1] - o[1]) * (q[0] - o[0])
    };
    let (d1, d2, d3, d4) = (
        cross(c, d, a),
        cross(c, d, b),
        cross(a, b, c),
        cross(a, b, d),
    );
    if (d1 > 0.0) != (d2 > 0.0) && (d3 > 0.0) != (d4 > 0.0) {
        return 0.0;
    }
    point_distance(a, c, d)
        .min(point_distance(b, c, d))
        .min(point_distance(c, a, b))
        .min(point_distance(d, a, b))
}
