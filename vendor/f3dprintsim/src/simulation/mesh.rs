//! Little-endian 3dp/print-mesh/1 surface writer for Blender's external renderer.

use super::{AUX_CODE, MODEL_CODES, SUPPORT_CODES, SimFailure, SimView};
use crate::physics::bead;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::f64::consts::PI;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"3DPMESH1";
pub const SCHEMA: &str = "3dp/print-mesh/1";
const ATTRIBUTES: [(&str, usize); 7] = [
    ("colour", 3),
    ("tangent", 3),
    ("across", 1),
    ("part", 1),
    ("scar", 1),
    ("risk", 3),
    ("heat", 1),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Supports {
    Keep,
    Removed,
}
impl Supports {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Removed => "removed",
        }
    }
}

pub fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}
pub fn parse_colour(text: Option<&str>, fallback: &str) -> [f64; 3] {
    for candidate in text
        .unwrap_or("")
        .replace(',', ";")
        .split(';')
        .chain(std::iter::once(fallback))
    {
        let c = candidate.trim().trim_matches('"');
        if c.eq_ignore_ascii_case("#29B2B2") {
            continue;
        }
        if c.len() != 7 || !c.starts_with('#') {
            continue;
        }
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&c[1..3], 16),
            u8::from_str_radix(&c[3..5], 16),
            u8::from_str_radix(&c[5..7], 16),
        ) {
            return [r, g, b].map(|v| srgb_to_linear(f64::from(v) / 255.0));
        }
    }
    [0.8, 0.78, 0.72]
}

pub fn parse_tool_colours(text: Option<&str>, fallback: &str) -> Vec<[f64; 3]> {
    let unknown = parse_colour(None, fallback);
    text.unwrap_or("")
        .replace(',', ";")
        .split(';')
        .map(|entry| {
            if entry
                .trim()
                .trim_matches('"')
                .eq_ignore_ascii_case("#29B2B2")
            {
                unknown
            } else {
                parse_colour(Some(entry), fallback)
            }
        })
        .collect()
}

pub fn tool_colour_known(text: Option<&str>, tool: u32) -> bool {
    text.unwrap_or("")
        .replace(',', ";")
        .split(';')
        .nth(tool as usize)
        .map(|entry| entry.trim().trim_matches('"').to_owned())
        .is_some_and(|entry| {
            entry.len() == 7
                && entry.starts_with('#')
                && entry[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
                && !entry.eq_ignore_ascii_case("#29B2B2")
        })
}

#[derive(Default)]
pub struct Builder {
    pub positions: Vec<f32>,
    pub triangles: Vec<i32>,
    pub colour: Vec<f32>,
    pub tangent: Vec<f32>,
    pub across: Vec<f32>,
    pub part: Vec<f32>,
    pub scar: Vec<f32>,
    pub risk: Vec<f32>,
    pub heat: Vec<f32>,
}
impl Builder {
    #[allow(clippy::too_many_arguments)]
    pub fn vertex(
        &mut self,
        p: [f64; 3],
        colour: [f64; 3],
        tangent: [f64; 3],
        across: f64,
        part: f64,
        scar: f64,
        risk: [f64; 3],
        heat: f64,
    ) -> i32 {
        let id = (self.positions.len() / 3) as i32;
        self.positions.extend(p.map(|v| v as f32));
        self.colour.extend(colour.map(|v| v as f32));
        self.tangent.extend(tangent.map(|v| v as f32));
        self.across.push(across as f32);
        self.part.push(part as f32);
        self.scar.push(scar as f32);
        self.risk.extend(risk.map(|v| v as f32));
        self.heat.push(heat as f32);
        id
    }
    pub fn triangle(&mut self, a: i32, b: i32, c: i32) {
        self.triangles.extend([a, c, b]);
    }
    pub fn write(&self, path: &Path, meta: &Value) -> Result<Value, SimFailure> {
        let mut header = meta.as_object().cloned().unwrap_or_default();
        header.insert("schema".into(), json!(SCHEMA));
        header.insert("vertices".into(), json!(self.positions.len() / 3));
        header.insert("triangles".into(), json!(self.triangles.len() / 3));
        header.insert(
            "attributes".into(),
            json!(
                ATTRIBUTES
                    .iter()
                    .map(|(n, s)| json!({"name":n,"size":s}))
                    .collect::<Vec<_>>()
            ),
        );
        let header = Value::Object(header);
        let raw = serde_json::to_vec(&header)
            .map_err(|e| SimFailure::new("mesh_write_failed", e.to_string(), 4))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| {
                SimFailure::new(
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        "output_exists"
                    } else {
                        "mesh_write_failed"
                    },
                    e.to_string(),
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        5
                    } else {
                        4
                    },
                )
            })?;
        file.write_all(MAGIC)
            .and_then(|_| file.write_all(&(raw.len() as u32).to_le_bytes()))
            .and_then(|_| file.write_all(&raw))
            .map_err(io_failure)?;
        for v in &self.positions {
            file.write_all(&v.to_le_bytes()).map_err(io_failure)?;
        }
        for v in &self.triangles {
            file.write_all(&v.to_le_bytes()).map_err(io_failure)?;
        }
        for block in [
            &self.colour,
            &self.tangent,
            &self.across,
            &self.part,
            &self.scar,
            &self.risk,
            &self.heat,
        ] {
            for v in block {
                file.write_all(&v.to_le_bytes()).map_err(io_failure)?;
            }
        }
        Ok(header)
    }
}
fn io_failure(e: io::Error) -> SimFailure {
    SimFailure::new("mesh_write_failed", e.to_string(), 4)
}

pub fn mesh_selection(
    sim: &SimView,
    supports: Supports,
    include_bottom: bool,
    buried_depth: Option<i32>,
) -> (BTreeSet<usize>, BTreeSet<usize>, BTreeSet<usize>) {
    let shown = (0..sim.len())
        .filter(|&k| sim.visible(k, supports == Supports::Keep, include_bottom))
        .collect::<BTreeSet<_>>();
    let core = (0..sim.len())
        .filter(|&k| {
            !shown.contains(&k)
                && MODEL_CODES.contains(&sim.cls[k])
                && sim.in_region(k)
                && buried_depth.is_none_or(|depth| sim.depth[k] <= depth)
        })
        .collect();
    let nubs = if supports == Supports::Removed {
        support_nubs(sim)
    } else {
        BTreeSet::new()
    };
    (shown, core, nubs)
}

pub fn support_nubs(sim: &SimView) -> BTreeSet<usize> {
    let mut nubs = BTreeSet::new();
    for k in 0..sim.len() {
        let under = sim.under[k];
        if under < 0 || sim.rests[k] != 2 || !MODEL_CODES.contains(&sim.cls[k]) || !sim.in_region(k)
        {
            continue;
        }
        let u = under as usize;
        if u >= sim.len() {
            continue;
        }
        let model_grip = sim.weld[k].max(0.0) * sim.contact[k];
        let support_grip = if sim.weld[u] >= 0.0 {
            sim.weld[u].max(0.0) * sim.contact[u]
        } else {
            1.0
        };
        if model_grip > support_grip {
            nubs.insert(u);
        }
    }
    nubs
}

pub type Node = (usize, f64, f64);
pub fn split_at_corners(
    nodes: &[Node],
    limit_deg: f64,
    widths: Option<&[f64]>,
) -> Vec<(Vec<Node>, Option<Node>)> {
    let count = nodes.len();
    if count < 2 {
        return Vec::new();
    }
    let cos_limit = limit_deg.to_radians().cos();
    let length: Vec<f64> = nodes
        .windows(2)
        .map(|pair| (pair[1].1 - pair[0].1).hypot(pair[1].2 - pair[0].2))
        .collect();
    let mut pull = vec![0.0; count];
    let mut split = BTreeSet::new();
    for n in 1..count - 1 {
        let (ax, ay) = (nodes[n].1 - nodes[n - 1].1, nodes[n].2 - nodes[n - 1].2);
        let (bx, by) = (nodes[n + 1].1 - nodes[n].1, nodes[n + 1].2 - nodes[n].2);
        if length[n - 1] <= 1e-9 || length[n] <= 1e-9 {
            continue;
        }
        let cosine = ((ax * bx + ay * by) / (length[n - 1] * length[n])).clamp(-1.0, 1.0);
        if cosine < cos_limit {
            split.insert(n);
        } else if let Some(widths) = widths
            && cosine < 0.9998
        {
            pull[n] = widths[n] / 2.0 * (cosine.acos() / 2.0).min(1.5).tan();
        }
    }
    for n in 0..count - 1 {
        while pull[n] + pull[n + 1] > 0.9 * length[n] {
            let m = if pull[n] >= pull[n + 1] { n } else { n + 1 };
            split.insert(m);
            pull[m] = 0.0;
        }
    }
    let mut pieces = Vec::new();
    let mut start = 0;
    for n in split {
        if n > start && n < count {
            pieces.push((nodes[start..=n].to_vec(), Some(nodes[n])));
            start = n;
        }
    }
    if count - start >= 2 {
        pieces.push((nodes[start..].to_vec(), None));
    }
    pieces
}

fn sweep(builder: &mut Builder, rings: &[Vec<i32>], closed_caps: bool) {
    for pair in rings.windows(2) {
        let (r0, r1) = (&pair[0], &pair[1]);
        let n = r0.len();
        for q in 0..n {
            let next = (q + 1) % n;
            builder.triangle(r0[q], r0[next], r1[next]);
            builder.triangle(r0[q], r1[next], r1[q]);
        }
    }
    if closed_caps && !rings.is_empty() {
        for (ring, flip) in [(&rings[0], true), (&rings[rings.len() - 1], false)] {
            for q in 1..ring.len() - 1 {
                if flip {
                    builder.triangle(ring[0], ring[q + 1], ring[q]);
                } else {
                    builder.triangle(ring[0], ring[q], ring[q + 1]);
                }
            }
        }
    }
}

fn essential(sim: &SimView, nodes: &[Node]) -> Vec<Node> {
    if nodes.len() <= 2 {
        return nodes.to_vec();
    }
    let mut kept = vec![nodes[0]];
    for n in 1..nodes.len() - 1 {
        let (k, x, y) = nodes[n];
        let (last, px, py) = *kept.last().unwrap();
        let (_, nx, ny) = nodes[n + 1];
        let (ax, ay, bx, by) = (x - px, y - py, nx - x, ny - y);
        let turn = (ax * by - ay * bx).abs() > 0.0175 * ax.hypot(ay) * bx.hypot(by);
        if turn
            || (sim.width[k] - sim.width[last]).abs() > 0.004
            || (sim.height[k] - sim.height[last]).abs() > 0.004
            || (sim.fill_top[k] - sim.fill_top[last]).abs() > 0.03
            || (sim.sag[k] + sim.droop[k] - sim.sag[last] - sim.droop[last]).abs() > 0.003
            || sim.sag[k] > 0.003
            || (sim.off_x[k] - sim.off_x[last]).abs() + (sim.off_y[k] - sim.off_y[last]).abs()
                > 0.002
            || (x - px).hypot(y - py) > 2.0
            || sim.severity[k] != sim.severity[last]
        {
            kept.push(nodes[n]);
        }
    }
    kept.push(*nodes.last().unwrap());
    kept
}

fn risk_colour(sim: &SimView, k: usize) -> [f64; 3] {
    sim.risk_colour(k)
        .map(|v| srgb_to_linear(f64::from(v) / 255.0))
}

fn tube(
    builder: &mut Builder,
    points: &[[f64; 3]],
    radius: f64,
    colour: [f64; 3],
    part: f64,
    sides: usize,
) {
    let mut rings = Vec::new();
    for (n, p) in points.iter().enumerate() {
        let a = points[n.saturating_sub(1)];
        let b = points[(n + 1).min(points.len() - 1)];
        let mut t = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let norm = (t.iter().map(|v| v * v).sum::<f64>())
            .sqrt()
            .max(f64::MIN_POSITIVE);
        for v in &mut t {
            *v /= norm;
        }
        let mut side = [-t[1], t[0], 0.0];
        let sn = side[0].hypot(side[1]).max(f64::MIN_POSITIVE);
        side[0] /= sn;
        side[1] /= sn;
        let up = [
            t[1] * side[2] - t[2] * side[1],
            t[2] * side[0] - t[0] * side[2],
            t[0] * side[1] - t[1] * side[0],
        ];
        let mut ring = Vec::new();
        for k in 0..sides {
            let ang = -2.0 * PI * k as f64 / sides as f64;
            let (c, s) = (ang.cos() * radius, ang.sin() * radius);
            ring.push(builder.vertex(
                [
                    p[0] + side[0] * c + up[0] * s,
                    p[1] + side[1] * c + up[1] * s,
                    p[2] + side[2] * c + up[2] * s,
                ],
                colour,
                t,
                ang.cos(),
                part,
                0.0,
                [0.0; 3],
                0.0,
            ));
        }
        rings.push(ring);
    }
    sweep(builder, &rings, true);
}

fn sphere_cap(
    builder: &mut Builder,
    centre: [f64; 3],
    radius: f64,
    colour: [f64; 3],
    part: f64,
    rings: usize,
    sides: usize,
) {
    let top = builder.vertex(
        [centre[0], centre[1], centre[2] + radius],
        colour,
        [1.0, 0.0, 0.0],
        0.0,
        part,
        0.0,
        [0.0; 3],
        0.0,
    );
    let mut previous = None;
    for r in 1..=rings {
        let phi = PI / 2.0 * r as f64 / rings as f64;
        let z = centre[2] + radius * phi.cos();
        let rr = radius * phi.sin();
        let ring = (0..sides)
            .map(|k| {
                let ang = 2.0 * PI * k as f64 / sides as f64;
                builder.vertex(
                    [centre[0] + rr * ang.cos(), centre[1] + rr * ang.sin(), z],
                    colour,
                    [1.0, 0.0, 0.0],
                    0.0,
                    part,
                    0.0,
                    [0.0; 3],
                    0.0,
                )
            })
            .collect::<Vec<_>>();
        if let Some(prev) = previous {
            sweep(builder, &[prev, ring.clone()], false);
        } else {
            for k in 0..sides {
                builder.triangle(top, ring[(k + 1) % sides], ring[k]);
            }
        }
        previous = Some(ring);
    }
}

fn revolve(
    builder: &mut Builder,
    centre: [f64; 3],
    section: &[(f64, f64)],
    colour: [f64; 3],
    part: f64,
    steps: usize,
) {
    let mut half = section
        .iter()
        .filter(|(x, _)| *x >= -1e-9)
        .map(|&(x, y)| (x.max(0.0), y))
        .collect::<Vec<_>>();
    half.sort_by(|a, b| b.1.total_cmp(&a.1));
    if half.is_empty() {
        return;
    }
    let mut rings = Vec::new();
    for a in 0..steps {
        let ang = 2.0 * PI * a as f64 / steps as f64;
        let (c, s) = (ang.cos(), ang.sin());
        rings.push(
            half.iter()
                .map(|&(x, y)| {
                    builder.vertex(
                        [centre[0] + c * x, centre[1] + s * x, centre[2] + y],
                        colour,
                        [-s, c, 0.0],
                        x,
                        part,
                        0.0,
                        [0.0; 3],
                        0.0,
                    )
                })
                .collect::<Vec<_>>(),
        );
    }
    for a in 0..steps {
        let (r0, r1) = (&rings[a], &rings[(a + 1) % steps]);
        for q in 0..half.len() - 1 {
            builder.triangle(r0[q], r1[q], r1[q + 1]);
            builder.triangle(r0[q], r1[q + 1], r0[q + 1]);
        }
    }
    let top = builder.vertex(
        [centre[0], centre[1], centre[2] + half[0].1],
        colour,
        [1.0, 0.0, 0.0],
        0.0,
        part,
        0.0,
        [0.0; 3],
        0.0,
    );
    let bottom = builder.vertex(
        [centre[0], centre[1], centre[2] + half[half.len() - 1].1],
        colour,
        [1.0, 0.0, 0.0],
        0.0,
        part,
        0.0,
        [0.0; 3],
        0.0,
    );
    for a in 0..steps {
        let (r0, r1) = (&rings[a], &rings[(a + 1) % steps]);
        builder.triangle(top, r1[0], r0[0]);
        builder.triangle(bottom, r0[r0.len() - 1], r1[r1.len() - 1]);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_print_mesh(
    sim: &SimView,
    colour_text: Option<&str>,
    supports: Supports,
    field_colour: bool,
    profile_sides: usize,
    include_bottom: bool,
    buried_depth: Option<i32>,
    buried_sides: Option<usize>,
) -> Result<(Builder, Value), SimFailure> {
    sim.validate_lengths()
        .map_err(|e| SimFailure::new("invalid_simulation", e, 2))?;
    if !(2..=64).contains(&profile_sides) {
        return Err(SimFailure::new(
            "invalid_argument",
            "profile_sides must be 2–64",
            2,
        ));
    }
    let fallback = sim.look["default_colour"].as_str().unwrap_or("#E8E4DA");
    let palette = parse_tool_colours(colour_text, fallback);
    let base = palette[0];
    let mut builder = Builder::default();
    let (shown, core, nub_ids) = mesh_selection(sim, supports, include_bottom, buried_depth);
    let buried_sides = buried_sides.unwrap_or(profile_sides);
    let chosen = shown
        .union(&core)
        .copied()
        .chain(nub_ids.iter().copied())
        .collect::<BTreeSet<_>>();
    let mut tubes: Vec<Vec<usize>> = Vec::new();
    let mut current = Vec::new();
    for k in chosen.iter().copied() {
        if let Some(&last) = current.last()
            && (sim.chains[k] != sim.chains[last]
                || sim.tool.get(k) != sim.tool.get(last)
                || k != last + 1
                || core.contains(&k) != core.contains(&last)
                || (sim.x0[k] - sim.x1[last]).abs() + (sim.y0[k] - sim.y1[last]).abs() > 1e-4)
        {
            tubes.push(std::mem::take(&mut current));
        }
        current.push(k);
    }
    if !current.is_empty() {
        tubes.push(current);
    }
    let mut runs = Vec::new();
    for ids in &tubes {
        let nodes = std::iter::once((ids[0], sim.x0[ids[0]], sim.y0[ids[0]]))
            .chain(ids.iter().map(|&k| (k, sim.x1[k], sim.y1[k])))
            .collect::<Vec<_>>();
        let nodes = essential(sim, &nodes);
        let widths = nodes
            .iter()
            .map(|&(k, _, _)| sim.width[k])
            .collect::<Vec<_>>();
        runs.extend(split_at_corners(&nodes, 50.0, Some(&widths)));
    }
    let mut corners = 0;
    for (nodes, corner) in runs {
        let mut rings = Vec::new();
        for (n, &(k, x, y)) in nodes.iter().enumerate() {
            let prev = nodes[n.saturating_sub(1)];
            let next = nodes[(n + 1).min(nodes.len() - 1)];
            let (mut tx, mut ty) = (next.1 - prev.1, next.2 - prev.2);
            let norm = tx.hypot(ty);
            if norm > 1e-9 {
                tx /= norm;
                ty /= norm;
            } else {
                (tx, ty) = (1.0, 0.0);
            }
            let (sx, sy) = (-ty, tx);
            let (width, height) = (sim.width[k], sim.height[k]);
            let mut drop = sim.sag[k] + sim.droop[k];
            if n > 0 && n + 1 < nodes.len() {
                let next = nodes[n + 1].0;
                drop = (drop + sim.sag[next] + sim.droop[next]) / 2.0;
            }
            let (cx, cy, cz) = (
                x + sim.off_x[k],
                y + sim.off_y[k],
                sim.z[k] - height / 2.0 - drop,
            );
            let is_nub = nub_ids.contains(&k);
            let part = if is_nub {
                4.0
            } else if SUPPORT_CODES.contains(&sim.cls[k]) {
                1.0
            } else {
                0.0
            };
            let scar = if supports == Supports::Removed && sim.rests[k] == 2 && !is_nub {
                1.0
            } else {
                0.0
            };
            let risk = risk_colour(sim, k);
            let heat = ((sim.substrate_c[k] - sim.ambient)
                / (sim.glass + 30.0 - sim.ambient).max(1.0))
            .clamp(0.0, 1.0);
            let colour = if field_colour {
                risk
            } else {
                palette
                    .get(sim.tool.get(k).copied().unwrap_or(0) as usize)
                    .copied()
                    .unwrap_or(base)
            };
            let section = bead::profile(
                width,
                height,
                sim.fill_top[k],
                sim.fill_bottom[k],
                (sim.bulge[k] != 0.0).then_some(sim.bulge[k]),
                if core.contains(&k) {
                    buried_sides
                } else {
                    profile_sides
                },
            );
            let half = (width / 2.0).max(1e-6);
            rings.push(
                section
                    .iter()
                    .map(|&(px, py)| {
                        builder.vertex(
                            [cx + sx * px, cy + sy * px, cz + py],
                            colour,
                            [tx, ty, 0.0],
                            px / half,
                            part,
                            scar,
                            risk,
                            heat,
                        )
                    })
                    .collect::<Vec<_>>(),
            );
        }
        sweep(&mut builder, &rings, true);
        if let Some((k, x, y)) = corner {
            let section = bead::profile(
                sim.width[k],
                sim.height[k],
                sim.fill_top[k],
                sim.fill_bottom[k],
                (sim.bulge[k] != 0.0).then_some(sim.bulge[k]),
                profile_sides,
            );
            let drop = sim.sag[k] + sim.droop[k];
            let centre = [
                x + sim.off_x[k],
                y + sim.off_y[k],
                sim.z[k] - sim.height[k] / 2.0 - drop,
            ];
            let part = if SUPPORT_CODES.contains(&sim.cls[k]) {
                1.0
            } else {
                0.0
            };
            revolve(
                &mut builder,
                centre,
                &section,
                if field_colour {
                    risk_colour(sim, k)
                } else {
                    palette
                        .get(sim.tool.get(k).copied().unwrap_or(0) as usize)
                        .copied()
                        .unwrap_or(base)
                },
                part,
                12,
            );
            corners += 1;
        }
    }
    if supports == Supports::Keep {
        for string in &sim.strings {
            let a = triple(&string["from_mm"])?;
            let b = triple(&string["to_mm"])?;
            let span = string["span_mm"].as_f64().unwrap_or(0.0);
            let points = (0..9)
                .map(|k| {
                    let f = k as f64 / 8.0;
                    [
                        a[0] + (b[0] - a[0]) * f,
                        a[1] + (b[1] - a[1]) * f,
                        a[2] - 0.05 * span * 4.0 * f * (1.0 - f),
                    ]
                })
                .collect::<Vec<_>>();
            tube(
                &mut builder,
                &points,
                string["diameter_mm"].as_f64().unwrap_or(0.0) / 2.0,
                base,
                2.0,
                6,
            );
        }
    }
    let blobs = sim
        .blobs
        .iter()
        .filter(|b| supports == Supports::Keep || b["on_support"] != true)
        .collect::<Vec<_>>();
    for blob in &blobs {
        let radius = (3.0 * blob["volume_mm3"].as_f64().unwrap_or(0.0) / (2.0 * PI)).cbrt();
        sphere_cap(
            &mut builder,
            triple(&blob["at_mm"])?,
            radius,
            base,
            3.0,
            4,
            8,
        );
    }
    let meta = json!({"supports":supports.as_str(),"profile_sides":profile_sides,"units":"mm","up":"Z",
        "colour_linear":base,"tool_colours_linear":palette,"strings":sim.strings.len(),"blobs":blobs.len(),"nubs":nub_ids.len(),
        "elements":chosen.len(),"buried_elements":core.len(),"buried_sides":buried_sides,
        "tubes":tubes.len(),"corners":corners,
        "material":{"roughness":sim.look["roughness"],"anisotropy":sim.look["anisotropy"],
            "subsurface_weight":sim.look["subsurface_weight"],"subsurface_radius_mm":sim.look["subsurface_radius_mm"]}});
    Ok((builder, meta))
}

fn triple(value: &Value) -> Result<[f64; 3], SimFailure> {
    let a = value
        .as_array()
        .ok_or_else(|| SimFailure::new("invalid_simulation", "Expected three coordinates.", 2))?;
    if a.len() != 3 {
        return Err(SimFailure::new(
            "invalid_simulation",
            "Expected three coordinates.",
            2,
        ));
    }
    Ok([
        a[0].as_f64().unwrap_or(0.0),
        a[1].as_f64().unwrap_or(0.0),
        a[2].as_f64().unwrap_or(0.0),
    ])
}

#[allow(clippy::too_many_arguments)]
pub fn write_print_mesh(
    sim: &SimView,
    path: &Path,
    colour_text: Option<&str>,
    supports: Supports,
    field_colour: bool,
    profile_sides: usize,
    include_bottom: bool,
    buried_depth: Option<i32>,
    buried_sides: Option<usize>,
) -> Result<Value, SimFailure> {
    let (builder, meta) = build_print_mesh(
        sim,
        colour_text,
        supports,
        field_colour,
        profile_sides,
        include_bottom,
        buried_depth,
        buried_sides,
    )?;
    builder.write(path, &meta)
}

pub fn count_rendered_elements(sim: &SimView, supports: Supports) -> usize {
    let (shown, core, nubs) = mesh_selection(sim, supports, false, None);
    shown
        .union(&core)
        .copied()
        .chain(nubs)
        .collect::<BTreeSet<_>>()
        .len()
}

pub fn selected_model_elements(sim: &SimView) -> usize {
    (0..sim.len())
        .filter(|&k| {
            sim.cls[k] != AUX_CODE && sim.in_region(k) && MODEL_CODES.contains(&sim.cls[k])
        })
        .count()
}
