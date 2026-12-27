//! Post-deposition print analysis over a completed bead view.

use crate::physics::{bead, mechanics, release};
use crate::simulation::{AUX_CODE, MODEL_CODES, SUPPORT_CODES, SimFailure, SimView};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const KINDS: [&str; 9] = [
    "floating",
    "bridge_sag",
    "dangling_strand",
    "overhang",
    "hot_substrate",
    "weak_weld",
    "support_contact",
    "flow_limit",
    "side_anchored",
];
const ON_MODEL: i8 = 1;
const ON_SUPPORT: i8 = 2;
const ON_BED: i8 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub kind: &'static str,
    pub first: usize,
    pub last: usize,
    pub model: bool,
    pub length_mm: f64,
    pub internal: bool,
    pub chord_mm: f64,
    pub reach_mm: f64,
    pub strand_mm: f64,
    pub value: f64,
    pub severity: i8,
    pub compliance: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct AnalysisResult {
    pub covered: Vec<bool>,
    pub flags: Vec<u16>,
    pub kind_severity: HashMap<&'static str, Vec<i8>>,
    pub spans: Vec<Span>,
}

pub struct AnalysisInput<'a> {
    pub view: &'a mut SimView,
    pub limits: &'a Value,
    pub thermal_mode: &'a str,
    pub first_bottom: f64,
    pub max_flow: Option<f64>,
    pub density_kg_m3: f64,
    pub compliance_scale: f64,
    /// Bead cooling coefficients [theta_inf, b, mu, c, lambda], in bead order.
    pub trajectories: &'a [[f64; 5]],
}

pub struct ReportInput<'a> {
    pub limits: &'a Value,
    pub thermal_mode: &'a str,
    pub field_active: bool,
    pub first_bottom: f64,
    pub clock_end_s: f64,
    pub slicer_estimate_s: Option<f64>,
    pub warnings: &'a [Value],
    pub removal: Option<&'a Value>,
}

fn number(value: &Value, key: &str) -> Result<f64, SimFailure> {
    value
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| SimFailure::new("invalid_model", format!("Missing numeric {key}"), 2))
}
fn numeric(value: &Value, path: &[&str]) -> Option<f64> {
    path.iter()
        .fold(value, |v, k| v.get(*k).unwrap_or(&Value::Null))
        .as_f64()
}
fn rounded(v: f64, digits: i32) -> f64 {
    format!("{v:.precision$}", precision = digits as usize)
        .parse()
        .unwrap_or(v)
}
fn metric(view: &SimView, kind: &str, k: usize) -> f64 {
    match kind {
        "bridge_sag" | "dangling_strand" | "floating" | "side_anchored" => view.value[k],
        "overhang" => 1.0 - view.support[k],
        "hot_substrate" => view.substrate_c[k],
        "weak_weld" => view.weld[k],
        "flow_limit" => view.cmd_flow[k],
        _ => 0.0,
    }
}
fn midpoint(view: &SimView, k: usize) -> [f64; 3] {
    [
        (view.x0[k] + view.x1[k]) / 2.0,
        (view.y0[k] + view.y1[k]) / 2.0,
        view.z[k],
    ]
}
fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}
fn flag(
    result: &mut AnalysisResult,
    view: &mut SimView,
    k: usize,
    kind: &'static str,
    severity: i8,
) {
    let bit = KINDS.iter().position(|v| *v == kind).expect("known kind");
    result.flags[k] |= 1 << bit;
    view.severity[k] = view.severity[k].max(severity);
    let by_kind = result
        .kind_severity
        .entry(kind)
        .or_insert_with(|| vec![0; view.len()]);
    by_kind[k] = by_kind[k].max(severity);
}

/// A later bead covers a bead only when it spans its centre and both visible edges.
pub fn exposure(view: &SimView, cell_mm: f64) -> (Vec<bool>, Vec<i32>) {
    let n = view.len();
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for k in 0..n {
        if view.cls[k] != AUX_CODE {
            let p = midpoint(view, k);
            grid.entry((
                (p[0] / cell_mm).floor() as i32,
                (p[1] / cell_mm).floor() as i32,
            ))
            .or_default()
            .push(k);
        }
    }
    let cover_at = |px: f64, py: f64, k: usize, ix: i32, iy: i32| -> Option<usize> {
        let z = view.z[k];
        let reach = 2.5 * view.height[k].max(0.08);
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(rows) = grid.get(&(ix + dx, iy + dy)) {
                    for &other in rows {
                        if other <= k || !(z + 0.02 < view.z[other] && view.z[other] <= z + reach) {
                            continue;
                        }
                        let (ax, ay, bx, by) = (
                            view.x0[other],
                            view.y0[other],
                            view.x1[other],
                            view.y1[other],
                        );
                        let (vx, vy) = (bx - ax, by - ay);
                        let len2 = vx * vx + vy * vy;
                        let f = if len2 > 0.0 {
                            (((px - ax) * vx + (py - ay) * vy) / len2).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        if (ax + f * vx - px).hypot(ay + f * vy - py) <= view.width[other] / 2.0 {
                            return Some(other);
                        }
                    }
                }
            }
        }
        None
    };
    let mut covered = vec![false; n];
    let mut cover = vec![None; n];
    for k in 0..n {
        let [mx, my, _] = midpoint(view, k);
        let (ux, uy) = (view.x1[k] - view.x0[k], view.y1[k] - view.y0[k]);
        let norm = ux.hypot(uy).max(1e-300);
        let (nx, ny) = (
            -uy / norm * 0.35 * view.width[k],
            ux / norm * 0.35 * view.width[k],
        );
        let (ix, iy) = ((mx / cell_mm).floor() as i32, (my / cell_mm).floor() as i32);
        if let Some(first) = cover_at(mx, my, k, ix, iy)
            && cover_at(mx + nx, my + ny, k, ix, iy).is_some()
            && cover_at(mx - nx, my - ny, k, ix, iy).is_some()
        {
            covered[k] = true;
            cover[k] = Some(first);
        }
    }
    let mut depth = vec![0; n];
    for k in (0..n).rev() {
        if let Some(other) = cover[k] {
            depth[k] = (depth[other] + 1).min(1000);
        }
    }
    (covered, depth)
}

fn theta_at(traj: &[f64; 5], age: f64) -> f64 {
    traj[0]
        + if traj[1] != 0.0 {
            traj[1] * (-traj[2] * age).exp()
        } else {
            0.0
        }
        + traj[3] * (-traj[4] * age).exp()
}
fn viscosity(temp: f64, v: &Value) -> f64 {
    let d2 = numeric(v, &["d2_c"]).unwrap_or(0.0);
    let excess = temp - d2;
    if excess <= 0.0 {
        return f64::INFINITY;
    }
    numeric(v, &["d1_pa_s"]).unwrap_or(1.0)
        * (-numeric(v, &["a1"]).unwrap_or(0.0) * excess
            / (numeric(v, &["a2_k"]).unwrap_or(1.0) + excess))
            .exp()
}
fn sag_from_compliance(
    compliance: f64,
    diameter_mm: f64,
    chord_mm: f64,
    rho: f64,
    scale: f64,
) -> f64 {
    if diameter_mm <= 0.0 || chord_mm <= 0.0 {
        return 0.0;
    }
    let total = compliance * scale;
    let beam = rho * 9.81 * total / (72.0 * (diameter_mm * 1e-3).powi(2));
    let string = (3.0 * rho * 9.81 * total / 128.0).cbrt();
    (beam * 1e3).min(string * 1e3).min(chord_mm / 2.0)
}
fn span_compliance(
    chord_mm: f64,
    traverse_s: f64,
    mid_delay_s: f64,
    traj: &[f64; 5],
    ambient: f64,
    visc: &Value,
    horizon_s: f64,
) -> f64 {
    let traverse_s = traverse_s.max(0.0);
    let mut times = if traverse_s > 0.0 {
        (0..=40)
            .map(|i| traverse_s * i as f64 / 40.0)
            .collect::<Vec<_>>()
    } else {
        vec![0.0]
    };
    let mut after = 1e-3;
    while after < horizon_s {
        times.push(traverse_s + after);
        after *= 1.2;
    }
    times.push(traverse_s + horizon_s);
    let mut previous: Option<(f64, f64)> = None;
    let mut total = 0.0;
    for t in times {
        let (length, age) = if t <= traverse_s && traverse_s > 0.0 {
            (chord_mm * 1e-3 * t / traverse_s, t / 2.0)
        } else {
            (chord_mm * 1e-3, (t - mid_delay_s).max(0.0))
        };
        let temp = ambient + theta_at(traj, age);
        let rate = if temp <= numeric(visc, &["d2_c"]).unwrap_or(0.0) {
            0.0
        } else {
            length.powi(4) / viscosity(temp, visc)
        };
        if let Some((pt, pr)) = previous {
            total += (rate + pr) / 2.0 * (t - pt);
            if rate == 0.0 && t > traverse_s {
                break;
            }
        }
        previous = Some((t, rate));
    }
    total
}
#[derive(Clone, Copy)]
struct SagPhysics<'a> {
    ambient: f64,
    visc: &'a Value,
    rho: f64,
    scale: f64,
}

fn dangling_droop(
    free_mm: f64,
    diameter_mm: f64,
    held_s: f64,
    traj: &[f64; 5],
    release_age: f64,
    physics: SagPhysics<'_>,
) -> f64 {
    if free_mm <= 0.0 || diameter_mm <= 0.0 {
        return 0.0;
    }
    let held = if held_s > 0.0 {
        sag_from_compliance(
            span_compliance(
                free_mm,
                held_s,
                held_s / 2.0,
                traj,
                physics.ambient,
                physics.visc,
                0.0,
            ),
            diameter_mm,
            free_mm,
            physics.rho,
            physics.scale,
        )
    } else {
        0.0
    };
    let k = physics.scale * physics.rho * 9.81 * 2.0 / 3.0 / (diameter_mm * 1e-3).powi(2);
    let length = (free_mm * 1e-3).powi(4);
    let (mut total, mut previous, mut after): (f64, Option<(f64, f64)>, f64) = (0.0, None, 0.0);
    while previous.is_none_or(|(t, _): (f64, f64)| t < 60.0) {
        after = after.min(60.0);
        let temp = physics.ambient + theta_at(traj, release_age + after);
        let rate = if temp <= numeric(physics.visc, &["d2_c"]).unwrap_or(0.0) {
            0.0
        } else {
            k * length / viscosity(temp, physics.visc)
        };
        if let Some((pt, pr)) = previous {
            total += (rate + pr) / 2.0 * (after - pt);
            if rate == 0.0 {
                break;
            }
        }
        previous = Some((after, rate));
        after = if after < 1e-2 {
            after + 1e-3
        } else {
            after * 1.2
        };
    }
    (held + total * 1e3).min(free_mm)
}

fn span(
    input: &mut AnalysisInput<'_>,
    result: &mut AnalysisResult,
    i: usize,
    j: usize,
    before: Option<usize>,
    after: Option<usize>,
) -> Result<(), SimFailure> {
    let view = &mut input.view;
    let ids = i..=j;
    let length: f64 = ids.clone().map(|k| view.piece(k)).sum();
    let start = before.map(|_| [view.x0[i], view.y0[i], view.z[i]]);
    let end = after.map(|_| [view.x1[j], view.y1[j], view.z[j]]);
    let chord = dist3(
        [view.x0[i], view.y0[i], view.z[i]],
        [view.x1[j], view.y1[j], view.z[j]],
    );
    let count = (j - i + 1) as f64;
    let diameter = ids.clone().map(|k| view.width[k]).sum::<f64>() / count;
    let lateral = ids.clone().map(|k| view.lateral[k]).sum::<f64>() / count;
    let model = MODEL_CODES.contains(&view.cls[i]);
    let middles = ids.clone().map(|k| midpoint(view, k)).collect::<Vec<_>>();
    let anchors = [start, end].into_iter().flatten().collect::<Vec<_>>();
    let reaches = if anchors.is_empty() {
        Vec::new()
    } else {
        middles
            .iter()
            .map(|p| {
                anchors
                    .iter()
                    .map(|a| dist3(*p, *a))
                    .fold(f64::INFINITY, f64::min)
            })
            .collect::<Vec<_>>()
    };
    let reach = reaches.iter().copied().fold(0.0, f64::max);
    let visc = view.model["material"]["viscosity"].clone();
    let (kind, value, severity, compliance) = if let (Some(start), Some(_end)) = (start, end) {
        if reach <= 0.75 * chord {
            let mid = (i + j) / 2;
            let traj = input.trajectories.get(mid).ok_or_else(|| {
                SimFailure::new("invalid_simulation", "Missing bead cooling trajectory", 2)
            })?;
            let compliance = span_compliance(
                chord,
                view.t[after.unwrap()] - view.t[i],
                view.t[mid] - view.t[i],
                traj,
                view.ambient_at_deposition[mid],
                &visc,
                60.0,
            );
            let sag = sag_from_compliance(
                compliance,
                diameter,
                chord,
                input.density_kg_m3,
                input.compliance_scale,
            );
            for (k, p) in ids.clone().zip(&middles) {
                let s = (dist3(*p, start) / chord.max(1e-9)).clamp(0.0, 1.0);
                view.sag[k] = sag * 16.0 * s * s * (1.0 - s) * (1.0 - s);
                view.value[k] = sag;
            }
            let severity = if sag >= number(input.limits, "bridge_sag_fail_mm")? {
                2
            } else if sag >= number(input.limits, "bridge_sag_warn_mm")? {
                1
            } else {
                0
            };
            ("bridge_sag", sag, severity, Some(compliance))
        } else {
            dangling_case(
                view,
                DanglingCase {
                    trajectories: input.trajectories,
                    limits: input.limits,
                    rho: input.density_kg_m3,
                    scale: input.compliance_scale,
                    i,
                    j,
                    start: Some(start),
                    end,
                    reaches: &reaches,
                    reach,
                    diameter,
                    visc: &visc,
                },
            )?
        }
    } else if start.is_some() || end.is_some() {
        dangling_case(
            view,
            DanglingCase {
                trajectories: input.trajectories,
                limits: input.limits,
                rho: input.density_kg_m3,
                scale: input.compliance_scale,
                i,
                j,
                start,
                end,
                reaches: &reaches,
                reach,
                diameter,
                visc: &visc,
            },
        )?
    } else {
        let kind = if lateral >= 0.5 {
            "side_anchored"
        } else {
            "floating"
        };
        let severity = if kind == "side_anchored" {
            1
        } else if length >= number(input.limits, "floating_fail_mm")? {
            2
        } else {
            1
        };
        for k in ids.clone() {
            view.value[k] = length;
        }
        (kind, length, severity, None)
    };
    for k in ids.clone() {
        view.sag[k] = view.sag[k].min((view.z[k] - view.height[k] - input.first_bottom).max(0.0));
    }
    let internal = ids.clone().all(|k| result.covered[k]);
    let severity = if internal && ["dangling_strand", "floating", "bridge_sag"].contains(&kind) {
        severity.min(1)
    } else {
        severity
    };
    if model {
        for k in ids.clone() {
            flag(result, view, k, kind, severity);
        }
    }
    result.spans.push(Span {
        kind,
        first: i,
        last: j,
        model,
        length_mm: length,
        internal,
        chord_mm: chord,
        reach_mm: reach,
        strand_mm: diameter,
        value,
        severity,
        compliance,
    });
    Ok(())
}

struct DanglingCase<'a> {
    trajectories: &'a [[f64; 5]],
    limits: &'a Value,
    rho: f64,
    scale: f64,
    i: usize,
    j: usize,
    start: Option<[f64; 3]>,
    end: Option<[f64; 3]>,
    reaches: &'a [f64],
    reach: f64,
    diameter: f64,
    visc: &'a Value,
}

fn dangling_case(
    view: &mut SimView,
    case: DanglingCase<'_>,
) -> Result<(&'static str, f64, i8, Option<f64>), SimFailure> {
    let DanglingCase {
        trajectories,
        limits,
        rho,
        scale,
        i,
        j,
        start,
        end,
        reaches,
        reach,
        diameter,
        visc,
    } = case;
    let root = if start.is_some() { i } else { j };
    let (held, release_age) = if start.is_some() && end.is_some() {
        let held = (view.t[j] - view.t[i]) / 2.0;
        (held, held)
    } else {
        let held = if start.is_some() {
            view.t[j] - view.t[i]
        } else {
            0.0
        };
        (held, held)
    };
    let traj = trajectories.get(root).ok_or_else(|| {
        SimFailure::new("invalid_simulation", "Missing bead cooling trajectory", 2)
    })?;
    let droop = dangling_droop(
        reach,
        diameter,
        held,
        traj,
        release_age,
        SagPhysics {
            ambient: view.ambient_at_deposition[root],
            visc,
            rho,
            scale,
        },
    );
    for (k, r) in (i..=j).zip(reaches) {
        let x = (r / reach.max(1e-9)).min(1.0);
        view.sag[k] = droop * x * x * (6.0 - 4.0 * x + x * x) / 3.0;
        view.value[k] = reach;
    }
    let severity = if reach >= number(limits, "dangling_fail_mm")? {
        2
    } else if reach >= number(limits, "dangling_warn_mm")? {
        1
    } else {
        0
    };
    Ok(("dangling_strand", reach, severity, None))
}

pub fn analyse(mut input: AnalysisInput<'_>) -> Result<AnalysisResult, SimFailure> {
    input
        .view
        .validate_lengths()
        .map_err(|e| SimFailure::new("invalid_simulation", e, 2))?;
    let count = input.view.len();
    let (covered, depth) = exposure(input.view, 0.5);
    input.view.depth = depth;
    let mut result = AnalysisResult {
        covered,
        flags: vec![0; count],
        kind_severity: HashMap::new(),
        spans: Vec::new(),
    };
    let floor = number(input.limits, "support_fraction_min")?;
    let soft = input.view.glass + number(input.limits, "substrate_soft_margin_c")?;
    let very_soft = input.view.glass + number(input.limits, "substrate_soft_fail_margin_c")?;
    for k in 0..count {
        if !MODEL_CODES.contains(&input.view.cls[k]) {
            continue;
        }
        let supported = input.view.support[k];
        if floor <= supported && supported < 1.0 && input.view.cls[k] != 3 {
            let unsupported = 1.0 - supported;
            let equivalent = (4.0 * input.view.area[k] / std::f64::consts::PI).sqrt();
            input.view.droop[k] = unsupported * (equivalent - input.view.height[k]).max(0.0);
            if unsupported >= number(input.limits, "overhang_warn_unsupported")? {
                let severity = if unsupported >= number(input.limits, "overhang_fail_unsupported")?
                {
                    2
                } else {
                    1
                };
                flag(&mut result, input.view, k, "overhang", severity);
            }
        }
        if [ON_MODEL, ON_SUPPORT].contains(&input.view.rests[k])
            && input.view.substrate_c[k] >= soft
        {
            let severity = if input.thermal_mode == "field" {
                1
            } else if input.view.substrate_c[k] >= very_soft {
                2
            } else {
                1
            };
            flag(&mut result, input.view, k, "hot_substrate", severity);
        }
        if input.view.rests[k] == ON_MODEL
            && input.view.weld[k] >= 0.0
            && input.view.weld[k] < number(input.limits, "weld_warn_healing")?
        {
            flag(&mut result, input.view, k, "weak_weld", 1);
        }
        if input.view.rests[k] == ON_SUPPORT && supported >= floor {
            flag(&mut result, input.view, k, "support_contact", 0);
        }
        if input.max_flow.is_some_and(|f| {
            f > 0.0
                && input.view.cmd_flow[k]
                    > f * numeric(input.limits, &["flow_warn_factor"]).unwrap_or(1.1)
        }) {
            flag(&mut result, input.view, k, "flow_limit", 1);
        }
    }
    let mut i = 0;
    while i < count {
        if input.view.support[i] >= floor || input.view.cls[i] == AUX_CODE {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < count
            && input.view.chains[j + 1] == input.view.chains[i]
            && input.view.support[j + 1] < floor
        {
            j += 1;
        }
        let before = (i > 0 && input.view.chains[i - 1] == input.view.chains[i])
            .then_some(i.saturating_sub(1));
        let after =
            (j + 1 < count && input.view.chains[j + 1] == input.view.chains[i]).then_some(j + 1);
        span(&mut input, &mut result, i, j, before, after)?;
        i = j + 1;
    }
    Ok(result)
}

fn clusters(view: &SimView, indices: &[usize], cell: f64, z_cell: f64) -> Vec<Vec<usize>> {
    let mut buckets: BTreeMap<(i32, i32, i32), Vec<usize>> = BTreeMap::new();
    for &k in indices {
        let p = midpoint(view, k);
        buckets
            .entry((
                (p[0] / cell).floor() as i32,
                (p[1] / cell).floor() as i32,
                (p[2] / z_cell).floor() as i32,
            ))
            .or_default()
            .push(k);
    }
    let mut parent: HashMap<(i32, i32, i32), (i32, i32, i32)> =
        buckets.keys().map(|&key| (key, key)).collect();
    fn root(
        parent: &mut HashMap<(i32, i32, i32), (i32, i32, i32)>,
        mut key: (i32, i32, i32),
    ) -> (i32, i32, i32) {
        while parent[&key] != key {
            let next = parent[&key];
            let grand = parent[&next];
            parent.insert(key, grand);
            key = grand;
        }
        key
    }
    for &key in buckets.keys() {
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let other = (key.0 + dx, key.1 + dy, key.2 + dz);
                    if parent.contains_key(&other) {
                        let (a, b) = (root(&mut parent, key), root(&mut parent, other));
                        if a != b {
                            parent.insert(a, b);
                        }
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<(i32, i32, i32), Vec<usize>> = BTreeMap::new();
    for (key, members) in buckets {
        groups
            .entry(root(&mut parent, key))
            .or_default()
            .extend(members);
    }
    groups
        .into_values()
        .map(|mut group| {
            group.sort_unstable();
            group
        })
        .collect()
}

fn describe(view: &SimView, result: &AnalysisResult, kind: &'static str, group: &[usize]) -> Value {
    let (mut xmin, mut ymin, mut zmin) = (f64::INFINITY, f64::INFINITY, f64::INFINITY);
    let (mut xmax, mut ymax, mut zmax) = (f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &k in group {
        xmin = xmin.min(view.x0[k]).min(view.x1[k]);
        ymin = ymin.min(view.y0[k]).min(view.y1[k]);
        zmin = zmin.min(view.z[k]);
        xmax = xmax.max(view.x0[k]).max(view.x1[k]);
        ymax = ymax.max(view.y0[k]).max(view.y1[k]);
        zmax = zmax.max(view.z[k]);
    }
    let worst = group
        .iter()
        .copied()
        .reduce(|a, b| {
            if (kind == "weak_weld" && metric(view, kind, b) < metric(view, kind, a))
                || (kind != "weak_weld" && metric(view, kind, b) > metric(view, kind, a))
            {
                b
            } else {
                a
            }
        })
        .unwrap();
    let unit = match kind {
        "bridge_sag" => "mm midspan sag",
        "dangling_strand" => "mm reach of a strand held at one end",
        "floating" => "mm unanchored bead",
        "side_anchored" => "mm bead held only by its neighbours",
        "overhang" => "unsupported fraction of the bead",
        "hot_substrate" => "degC under the bead as it lands",
        "weak_weld" => "healing degree (1 = fully welded)",
        "flow_limit" => "mm3/s commanded",
        _ => "",
    };
    let mut spot = json!({
        "kind":kind,"severity":group.iter().map(|&k|result.kind_severity[kind][k]).max().unwrap_or(0),
        "internal":group.iter().all(|&k|result.covered[k]),"worst":rounded(metric(view,kind,worst),3),"unit":unit,
        "elements":group.len(),"bead_length_mm":rounded(group.iter().map(|&k|view.piece(k)).sum(),2),
        "box_mm":[[rounded(xmin,2),rounded(ymin,2),rounded(zmin-view.height[worst],2)],[rounded(xmax,2),rounded(ymax,2),rounded(zmax,2)]],
        "at_mm":[rounded((view.x0[worst]+view.x1[worst])/2.0,2),rounded((view.y0[worst]+view.y1[worst])/2.0,2),rounded(view.z[worst],2)],
        "gcode_line":view.line[worst],"gcode_lines":[group.iter().map(|&k|view.line[k]).min(),group.iter().map(|&k|view.line[k]).max()],
        "print_time_s":rounded(view.t[worst],1),
    });
    if kind == "bridge_sag" {
        let chord = result
            .spans
            .iter()
            .filter(|s| s.first <= worst && worst <= s.last)
            .map(|s| s.chord_mm)
            .fold(0.0, f64::max);
        spot["span_mm"] = json!(rounded(chord, 2));
    }
    spot
}

pub fn hotspots(view: &SimView, result: &AnalysisResult, limit: usize) -> (Vec<Value>, usize) {
    let mut found = Vec::new();
    for (order, &kind) in KINDS.iter().enumerate() {
        if kind == "support_contact" {
            continue;
        }
        let Some(severity) = result.kind_severity.get(kind) else {
            continue;
        };
        let bit = 1 << order;
        let indices = (0..view.len())
            .filter(|&k| result.flags[k] & bit != 0 && severity[k] > 0 && view.in_region(k))
            .collect::<Vec<_>>();
        for group in clusters(view, &indices, 2.0, 1.0) {
            let spot = describe(view, result, kind, &group);
            if spot["severity"].as_i64().unwrap_or(0) > 0 {
                found.push(spot);
            }
        }
    }
    found.sort_by(|a, b| {
        b["severity"]
            .as_i64()
            .cmp(&a["severity"].as_i64())
            .then_with(|| {
                KINDS
                    .iter()
                    .position(|&k| k == a["kind"].as_str().unwrap())
                    .cmp(&KINDS.iter().position(|&k| k == b["kind"].as_str().unwrap()))
            })
            .then_with(|| {
                b["bead_length_mm"]
                    .as_f64()
                    .unwrap()
                    .total_cmp(&a["bead_length_mm"].as_f64().unwrap())
            })
    });
    let count = found.len();
    found.truncate(limit);
    (found, count)
}
fn contact_groups(view: &SimView, result: &AnalysisResult) -> Vec<Vec<usize>> {
    let bit = 1 << KINDS.iter().position(|&k| k == "support_contact").unwrap();
    let indices = (0..view.len())
        .filter(|&k| result.flags[k] & bit != 0 && view.in_region(k))
        .collect::<Vec<_>>();
    clusters(view, &indices, 1.0, 0.5)
}
pub fn support_contacts(
    view: &SimView,
    result: &AnalysisResult,
    limit: usize,
) -> (Vec<Value>, usize, f64) {
    let mut patches = Vec::new();
    for group in contact_groups(view, result) {
        let area = group
            .iter()
            .map(|&k| view.support[k] * view.width[k] * view.piece(k))
            .sum::<f64>();
        let welds = group
            .iter()
            .map(|&k| view.weld[k])
            .filter(|&w| w >= 0.0)
            .collect::<Vec<_>>();
        let xs = group
            .iter()
            .map(|&k| (view.x0[k] + view.x1[k]) / 2.0)
            .collect::<Vec<_>>();
        let ys = group
            .iter()
            .map(|&k| (view.y0[k] + view.y1[k]) / 2.0)
            .collect::<Vec<_>>();
        let len = group.len() as f64;
        patches.push(json!({
            "contact_area_mm2":rounded(area,2),
            "at_mm":[rounded(xs.iter().sum::<f64>()/len,2),rounded(ys.iter().sum::<f64>()/len,2),rounded(group.iter().map(|&k|view.z[k]).fold(f64::INFINITY,f64::min),2)],
            "box_mm":[[rounded(xs.iter().copied().fold(f64::INFINITY,f64::min),2),rounded(ys.iter().copied().fold(f64::INFINITY,f64::min),2)],
                      [rounded(xs.iter().copied().fold(f64::NEG_INFINITY,f64::max),2),rounded(ys.iter().copied().fold(f64::NEG_INFINITY,f64::max),2)]],
            "mean_gap_mm":rounded(group.iter().map(|&k|view.gap[k]).sum::<f64>()/len,3),
            "bond_index":(!welds.is_empty()).then(||rounded(welds.iter().sum::<f64>()/welds.len() as f64,3)),
            "gcode_line":group.iter().map(|&k|view.line[k]).min(),
        }));
    }
    patches.sort_by(|a, b| {
        b["contact_area_mm2"]
            .as_f64()
            .unwrap()
            .total_cmp(&a["contact_area_mm2"].as_f64().unwrap())
    });
    let count = patches.len();
    let total = rounded(
        patches
            .iter()
            .map(|p| p["contact_area_mm2"].as_f64().unwrap())
            .sum(),
        2,
    );
    patches.truncate(limit);
    (patches, count, total)
}

pub fn layers(view: &SimView) -> Vec<Value> {
    #[derive(Default)]
    struct Row {
        z: f64,
        elements: usize,
        t_first: f64,
        substrate: f64,
        weld: Option<f64>,
        warn: usize,
        fail: usize,
    }
    let mut rows: BTreeMap<i64, Row> = BTreeMap::new();
    for k in 0..view.len() {
        if !MODEL_CODES.contains(&view.cls[k]) || !view.in_region(k) {
            continue;
        }
        let z = rounded(view.z[k], 3);
        let row = rows
            .entry((z * 1000.0).round() as i64)
            .or_insert_with(|| Row {
                z,
                t_first: view.t[k],
                substrate: f64::NEG_INFINITY,
                ..Row::default()
            });
        row.elements += 1;
        row.t_first = row.t_first.min(view.t[k]);
        if [ON_MODEL, ON_SUPPORT].contains(&view.rests[k]) {
            row.substrate = row.substrate.max(view.substrate_c[k]);
        }
        if view.weld[k] >= 0.0 {
            row.weld = Some(row.weld.map_or(view.weld[k], |w| w.min(view.weld[k])));
        }
        if view.severity[k] == 1 {
            row.warn += 1;
        } else if view.severity[k] == 2 {
            row.fail += 1;
        }
    }
    let rows = rows.into_values().collect::<Vec<_>>();
    rows.iter().enumerate().map(|(i,row)|json!({
        "z_mm":row.z,"elements":row.elements,"t_first_s":rounded(row.t_first,2),
        "substrate_max_c":row.substrate.is_finite().then(||rounded(row.substrate,1)),"weld_min":row.weld.map(|w|rounded(w,3)),
        "warn":row.warn,"fail":row.fail,"revisit_s":rows.get(i+1).map(|next|rounded(next.t_first-row.t_first,2)),
    })).collect()
}

pub fn appearance(view: &SimView, result: &AnalysisResult, model_elements: &[usize]) -> Value {
    let mut tops = Vec::new();
    let mut walls = Vec::new();
    let mut ring = Vec::new();
    for &k in model_elements {
        if view.regime[k] == 2 || !view.in_region(k) {
            continue;
        }
        if !result.covered[k] && view.lateral[k] > 0.0 {
            let spacing = view.width[k] - view.height[k] * (1.0 - std::f64::consts::PI / 4.0);
            tops.push((k, spacing));
        }
        if view.outer[k] != 0 {
            walls.push(view.bulge[k] * (1.0 - view.fill_top[k].max(view.fill_bottom[k])));
            ring.push(view.off_x[k].hypot(view.off_y[k]));
        }
    }
    let mut out = json!({});
    if !tops.is_empty() {
        let stride = (tops.len() / 200).max(1);
        let mut depths = tops
            .iter()
            .step_by(stride)
            .map(|&(k, s)| {
                bead::groove_depth(view.width[k], view.height[k], s, view.fill_top[k], 120)
            })
            .collect::<Vec<_>>();
        depths.sort_by(f64::total_cmp);
        out["top_groove_um_p50_p90"] = json!([
            rounded(depths[depths.len() / 2] * 1000.0, 1),
            rounded(depths[9 * depths.len() / 10] * 1000.0, 1)
        ]);
        let mut spacings = tops.iter().map(|(_, s)| *s).collect::<Vec<_>>();
        spacings.sort_by(f64::total_cmp);
        out["top_line_pitch_mm"] = json!(rounded(spacings[spacings.len() / 2], 3));
    }
    if !walls.is_empty() {
        walls.sort_by(f64::total_cmp);
        ring.sort_by(f64::total_cmp);
        out["wall_layer_groove_um_p50"] = json!(rounded(walls[walls.len() / 2] * 1000.0, 1));
        out["wall_ringing_um_p50_p99"] = json!([
            rounded(ring[ring.len() / 2] * 1000.0, 2),
            rounded(ring[99 * ring.len() / 100] * 1000.0, 2)
        ]);
    }
    out
}

pub fn warp_field(view: &SimView, alpha: f64, field_active: bool, cell: f64) -> Option<Value> {
    if !field_active || view.region.is_some() {
        return None;
    }
    type Key = (i32, i32);
    let mut cols: BTreeMap<Key, Vec<(f64, f64, f64, f64)>> = BTreeMap::new();
    for k in 0..view.len() {
        if !MODEL_CODES.contains(&view.cls[k]) || view.vit_sub[k].is_nan() {
            continue;
        }
        let eps = alpha * (view.glass - view.vit_sub[k]).max(0.0);
        let p = midpoint(view, k);
        let key = ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32);
        cols.entry(key).or_default().push((
            view.z[k] - view.height[k] / 2.0,
            view.height[k],
            view.area[k] * view.piece(k),
            eps,
        ));
    }
    let mut kappa: BTreeMap<Key, (f64, f64, f64)> = BTreeMap::new();
    for (key, rows) in cols {
        let v = rows.iter().map(|r| r.2).sum::<f64>();
        if v <= 0.0 {
            continue;
        }
        let zbar = rows.iter().map(|r| r.0 * r.2).sum::<f64>() / v;
        let inertia = rows
            .iter()
            .map(|r| r.2 * ((r.0 - zbar).powi(2) + r.1.powi(2) / 12.0))
            .sum::<f64>();
        if inertia <= 0.0 {
            continue;
        }
        let curv = rows.iter().map(|r| r.2 * r.3 * (r.0 - zbar)).sum::<f64>() / inertia;
        let top = rows
            .iter()
            .map(|r| r.0 + r.1 / 2.0)
            .fold(f64::NEG_INFINITY, f64::max);
        kappa.insert(key, (curv, inertia, top));
    }
    let base = (0..view.len())
        .filter(|&k| MODEL_CODES.contains(&view.cls[k]) && view.rests[k] == ON_BED)
        .map(|k| {
            let p = midpoint(view, k);
            ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32)
        })
        .collect::<HashSet<_>>();
    let mut starts = base.iter().copied().collect::<Vec<_>>();
    starts.sort();
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    for start in starts {
        if !seen.insert(start) {
            continue;
        }
        let (mut todo, mut comp) = (vec![start], Vec::new());
        while let Some(c) = todo.pop() {
            comp.push(c);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let q = (c.0 + dx, c.1 + dy);
                    if base.contains(&q) && seen.insert(q) {
                        todo.push(q);
                    }
                }
            }
        }
        if comp.len() < 4 {
            continue;
        }
        let ks = comp.iter().filter_map(|c| kappa.get(c)).collect::<Vec<_>>();
        if ks.is_empty() {
            continue;
        }
        let weight = ks.iter().map(|v| v.1).sum::<f64>();
        let mean = ks.iter().map(|v| v.0 * v.1).sum::<f64>() / weight;
        let (xmin, xmax, ymin, ymax) = (
            comp.iter().map(|c| c.0).min().unwrap() as f64 * cell,
            comp.iter().map(|c| c.0).max().unwrap() as f64 * cell,
            comp.iter().map(|c| c.1).min().unwrap() as f64 * cell,
            comp.iter().map(|c| c.1).max().unwrap() as f64 * cell,
        );
        let diag = (xmax - xmin + cell).hypot(ymax - ymin + cell);
        let mut top = comp
            .iter()
            .filter_map(|&c| kappa.get(&c).map(|v| (v.0, c)))
            .collect::<Vec<_>>();
        top.sort_by(|a, b| {
            rounded(b.0 * 1e3, 4)
                .total_cmp(&rounded(a.0 * 1e3, 4))
                .then_with(|| b.1.cmp(&a.1))
        });
        top.truncate(5);
        parts.push(json!({
            "footprint_box_mm":[[rounded(xmin,1),rounded(ymin,1)],[rounded(xmax+cell,1),rounded(ymax+cell,1)]],
            "cells":comp.len(),"kappa_mean_per_m":rounded(mean*1e3,4),"free_corner_lift_mm":rounded(mean*diag*diag/8.0,3),
            "diagonal_mm":rounded(diag,1),
            "highest_kappa_cells_mm":top.iter().map(|(kv,c)|json!([rounded((c.0 as f64+0.5)*cell,1),rounded((c.1 as f64+0.5)*cell,1),rounded(kv*1e3,4)])).collect::<Vec<_>>(),
        }));
    }
    parts.sort_by(|a, b| {
        b["free_corner_lift_mm"]
            .as_f64()
            .unwrap()
            .total_cmp(&a["free_corner_lift_mm"].as_f64().unwrap())
    });
    parts.truncate(12);
    let cols = kappa
        .iter()
        .take(20000)
        .map(|(c, v)| {
            json!([
                rounded((c.0 as f64 + 0.5) * cell, 1),
                rounded((c.1 as f64 + 0.5) * cell, 1),
                rounded(v.0 * 1e3, 5),
                rounded(v.2, 2)
            ])
        })
        .collect::<Vec<_>>();
    Some(json!({
        "model":"eigenstrain alpha (Tg - T_substrate at vitrification) from the thermal field; free plate curvature per column; lift = kappa L^2 / 8 over the footprint diagonal (no adhesion, no creep)",
        "cell_mm":cell,"parts":parts,"columns":cols,
    }))
}

pub fn dimensions(view: &SimView, field_active: bool, first_bottom: f64) -> Option<Value> {
    let alpha = numeric(&view.model, &["material", "expansion", "cte_per_k"])?;
    let room = numeric(&view.model, &["material", "expansion", "room_c"]).unwrap_or(22.0);
    let model = (0..view.len())
        .filter(|&k| MODEL_CODES.contains(&view.cls[k]))
        .collect::<Vec<_>>();
    if alpha == 0.0 || model.is_empty() {
        return None;
    }
    let bounds = |ids: &[usize]| -> (f64, f64, f64, f64, f64) {
        let xs = ids
            .iter()
            .flat_map(|&k| [view.x0[k], view.x1[k]])
            .collect::<Vec<_>>();
        let ys = ids
            .iter()
            .flat_map(|&k| [view.y0[k], view.y1[k]])
            .collect::<Vec<_>>();
        (
            xs.iter().copied().fold(f64::INFINITY, f64::min),
            xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ys.iter().copied().fold(f64::INFINITY, f64::min),
            ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ids.iter()
                .map(|&k| view.z[k])
                .fold(f64::NEG_INFINITY, f64::max),
        )
    };
    if view.region.is_some() {
        let inside = model
            .iter()
            .copied()
            .filter(|&k| view.in_region(k))
            .collect::<Vec<_>>();
        if inside.is_empty() {
            return Some(json!({"scope":"region","warp_mm":null}));
        }
        let (xmin, xmax, ymin, ymax, zmax) = bounds(&inside);
        let zmin = inside
            .iter()
            .map(|&k| view.z[k] - view.height[k])
            .fold(f64::INFINITY, f64::min);
        return Some(
            json!({"scope":"region","region_model_extent_mm":[[rounded(xmin,2),rounded(ymin,2),rounded(zmin,2)],[rounded(xmax,2),rounded(ymax,2),rounded(zmax,2)]],
            "shrink_percent":rounded(alpha*(view.glass-room)*100.0,3),"warp_mm":null,
            "note":"Region run: printed size and warp are part-level quantities and are not estimated from a crop. Run the whole plate without --region for them."}),
        );
    }
    let (xmin, xmax, ymin, ymax, top) = bounds(&model);
    let bottom = first_bottom;
    let shrink = alpha * (view.glass - room);
    let mut out = json!({
        "scope":"whole_plate","shrink_percent":rounded(shrink*100.0,3),
        "printed_size_mm":[rounded(xmax-xmin,2),rounded(ymax-ymin,2),rounded(top-bottom,2)],
        "predicted_size_mm":[rounded((xmax-xmin)*(1.0-shrink),2),rounded((ymax-ymin)*(1.0-shrink),2),rounded((top-bottom)*(1.0-shrink),2)],
        "model":"isotropic alpha (Tg - room); warp after Armillotta et al. 2018",
    });
    if let Some(mut field) = warp_field(view, alpha, field_active, 2.0) {
        let modulus = numeric(
            &view.model,
            &["material", "mechanical", "modulus_along_mpa"],
        )
        .unwrap_or(0.0);
        for part in field["parts"].as_array_mut().unwrap() {
            let adhesion = if modulus > 0.0 {
                let estimate = mechanics::adhesion(
                    part["kappa_mean_per_m"].as_f64().unwrap_or(0.0),
                    top - bottom,
                    modulus,
                    numeric(&view.model, &["material", "mechanical", "poisson_ratio"])
                        .unwrap_or(0.35),
                    numeric(&view.model, &["machine", "bed_fracture_energy_j_m2"]),
                );
                serde_json::to_value(estimate).unwrap_or(Value::Null)
            } else {
                json!({"status":"material_modulus_missing","energy_ratio":null})
            };
            part["adhesion"] = adhesion;
        }
        out["field_warp"] = field;
    }
    let base = model
        .iter()
        .copied()
        .filter(|&k| view.rests[k] == ON_BED)
        .collect::<Vec<_>>();
    if !base.is_empty() {
        let (bx0, bx1, by0, by1, _) = bounds(&base);
        let length = (bx1 - bx0).hypot(by1 - by0);
        let height = (top - bottom).max(1e-3);
        let mut layers = model.iter().map(|&k| view.height[k]).collect::<Vec<_>>();
        layers.sort_by(f64::total_cmp);
        let ratio = (layers[layers.len() / 2] / height).min(0.5);
        out["base_diagonal_mm"] = json!(rounded(length, 2));
        out["warp_mm"] = json!(rounded(
            0.75 * alpha * (view.glass - view.ambient).max(0.0) * length.powi(2) / height
                * ratio
                * (1.0 - ratio),
            3
        ));
    }
    Some(out)
}

pub fn removal(view: &SimView, result: &AnalysisResult, limit: usize) -> Value {
    let sigma = numeric(&view.model, &["material", "healing", "weld_strength_mpa"]).unwrap_or(30.0);
    let mut groups = contact_groups(view, result);
    groups.sort_by_key(|b| std::cmp::Reverse(b.len()));
    groups.truncate(limit);
    let beads = (0..view.len())
        .map(|k| release::Bead {
            start: [view.x0[k], view.y0[k]],
            end: [view.x1[k], view.y1[k]],
            z_mm: view.z[k],
            width_mm: view.width[k],
            height_mm: view.height[k],
            contact: view.contact[k],
            weld: view.weld[k],
            class_code: view.cls[k],
            in_region: view.in_region(k),
            gcode_line: view.line[k],
        })
        .collect::<Vec<_>>();
    let model: HashSet<i8> = MODEL_CODES.into_iter().collect();
    let support: HashSet<i8> = SUPPORT_CODES.into_iter().collect();
    let mut patches = release::release_risk(
        &beads,
        &groups,
        &model,
        sigma,
        release::TraceSettings::default(),
        0.3,
    );
    patches.sort_by(|a, b| {
        b["risk"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["risk"].as_f64().unwrap_or(0.0))
    });
    json!({
        "weld_strength_mpa":sigma,"patches":patches,"side_contacts":release::side_contacts(&beads,&support,&model,1.0),
        "model":"bond = sigma_w sum D_h A_touching; feature = min over sections above the contact of sigma_w D_h min(A, S_min / lever); risk = bond / feature",
        "not_modelled":["pull direction and tool access (the weakest axis is assumed)","load sharing between the tips of one tree","crack initiation at notches and layer seams","residual stress from cooling"],
    })
}

/// Report fields derived solely from deposited beads. The caller adds source, parser, and engine provenance.
pub fn report_sections(view: &SimView, result: &AnalysisResult, input: ReportInput<'_>) -> Value {
    let (mut spots, mut spot_count) = hotspots(view, result, 64);
    let release = if (0..view.len()).any(|k| SUPPORT_CODES.contains(&view.cls[k])) {
        input
            .removal
            .cloned()
            .or_else(|| Some(removal(view, result, 48)))
    } else {
        None
    };
    if let Some(ref release) = release {
        for patch in release["patches"].as_array().into_iter().flatten() {
            let risk = patch["risk"].as_f64().unwrap_or(0.0);
            if risk >= numeric(input.limits, &["removal_risk_warn"]).unwrap_or(0.5) {
                let severity =
                    if risk >= numeric(input.limits, &["removal_risk_fail"]).unwrap_or(1.0) {
                        2
                    } else {
                        1
                    };
                spots.push(json!({
                    "kind":"removal_risk","severity":severity,"internal":false,"worst":risk,
                    "unit":"support bond over the strength of the feature it holds",
                    "elements":patch["elements"],"bead_length_mm":null,"at_mm":patch["at_mm"],"gcode_line":patch["gcode_line"],
                    "bond_n":patch["bond_n"],"feature_n":patch["feature_n"],"limit":patch["limit"],
                }));
                spot_count += 1;
            }
        }
    }
    let (contacts, contact_count, contact_area) = support_contacts(view, result, 32);
    let layer_rows = layers(view);
    let region = (0..view.len())
        .filter(|&k| view.in_region(k))
        .collect::<Vec<_>>();
    let model = region
        .iter()
        .copied()
        .filter(|&k| MODEL_CODES.contains(&view.cls[k]))
        .collect::<Vec<_>>();
    let mut severities: BTreeMap<i8, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for spot in &spots {
        *severities
            .entry(spot["severity"].as_i64().unwrap_or(0) as i8)
            .or_default() += 1;
        *kinds
            .entry(spot["kind"].as_str().unwrap_or("").to_owned())
            .or_default() += 1;
    }
    let spans = result
        .spans
        .iter()
        .filter(|s| s.model && view.in_region(s.first))
        .collect::<Vec<_>>();
    let mut bridges = spans
        .iter()
        .copied()
        .filter(|s| s.kind == "bridge_sag")
        .collect::<Vec<_>>();
    bridges.sort_by(|a, b| {
        rounded(b.value, 12)
            .total_cmp(&rounded(a.value, 12))
            .then_with(|| a.first.cmp(&b.first))
    });
    let bridge_rows=bridges.iter().take(256).map(|s|json!({
        "chord_mm":rounded(s.chord_mm,2),"sag_mm":rounded(s.value,3),"strand_mm":rounded(s.strand_mm,3),
        "compliance_m4_pa":s.compliance,"severity":s.severity,"gcode_line":view.line[s.first],
        "at_mm":[rounded((view.x0[s.first]+view.x1[s.last])/2.0,2),rounded((view.y0[s.first]+view.y1[s.last])/2.0,2),rounded(view.z[s.first],2)],
    })).collect::<Vec<_>>();
    let mut welds = model
        .iter()
        .copied()
        .filter(|&k| view.weld[k] >= 0.0 && view.rests[k] == ON_MODEL)
        .map(|k| view.weld[k])
        .collect::<Vec<_>>();
    welds.sort_by(f64::total_cmp);
    let substrates = model
        .iter()
        .copied()
        .filter(|&k| [ON_MODEL, ON_SUPPORT].contains(&view.rests[k]))
        .map(|k| view.substrate_c[k])
        .collect::<Vec<_>>();
    let revisits = layer_rows
        .iter()
        .filter_map(|row| row["revisit_s"].as_f64())
        .collect::<Vec<_>>();
    let verdict = if severities.get(&2).copied().unwrap_or(0) > 0 {
        "fail"
    } else if severities.get(&1).copied().unwrap_or(0) > 0 {
        "warn"
    } else if input.warnings.iter().any(|w| w["code"] == "partial_parse") {
        "incomplete"
    } else {
        "ok"
    };
    let summary = json!({
        "verdict":verdict,"hotspots":spot_count,"fail":severities.get(&2).copied().unwrap_or(0),"warn":severities.get(&1).copied().unwrap_or(0),
        "by_kind":kinds,"elements":region.len(),"model_bead_m":rounded(model.iter().map(|&k|view.piece(k)).sum::<f64>()/1000.0,3),
        "bridge_spans":bridges.len(),"max_bridge_sag_mm":bridges.iter().map(|s|s.value).reduce(f64::max).map(|v|rounded(v,3)),
        "longest_bridge_mm":bridges.iter().map(|s|s.chord_mm).reduce(f64::max).map(|v|rounded(v,2)),
        "max_substrate_c":substrates.into_iter().reduce(f64::max).map(|v|rounded(v,1)),
        "min_weld_healing":welds.first().map(|v|rounded(*v,3)),"median_weld_healing":(!welds.is_empty()).then(||rounded(welds[welds.len()/2],3)),
        "support_contact_patches":contact_count,"support_contact_area_mm2":if contact_area == 0.0 { json!(0) } else { json!(contact_area) },
        "min_layer_revisit_s":revisits.into_iter().reduce(f64::min).map(|v|rounded(v,2)),
        "simulated_print_s":rounded(input.clock_end_s,1),"slicer_estimate_s":input.slicer_estimate_s.map(|v|rounded(v,1)),
        "time_ratio_to_slicer":input.slicer_estimate_s.filter(|v|*v!=0.0).map(|v|rounded(input.clock_end_s/v,3)),
    });
    json!({"summary":summary,"hotspots":spots,"support_contacts":contacts,"bridges":bridge_rows,"layers":layer_rows,
        "appearance":appearance(view,result,&model),"dimensions":dimensions(view,input.field_active,input.first_bottom),"support_release":release})
}
