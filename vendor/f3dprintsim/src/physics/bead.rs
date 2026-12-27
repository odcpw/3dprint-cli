//! Deposited bead cross sections, gap contact and corner coalescence.

use std::f64::consts::PI;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Regime {
    Squished,
    Starved,
    Free,
}

#[derive(Clone, Copy, Debug)]
pub struct Section {
    pub regime: Regime,
    pub width_mm: f64,
    pub height_mm: f64,
    pub bulge_mm: f64,
}

pub fn cross_section(area_mm2: f64, gap_mm: f64, supported: bool) -> Section {
    if area_mm2 <= 0.0 {
        return Section {
            regime: Regime::Free,
            width_mm: 0.0,
            height_mm: 0.0,
            bulge_mm: 0.0,
        };
    }
    let equivalent = (4.0 * area_mm2 / PI).sqrt();
    if !supported {
        return Section {
            regime: Regime::Free,
            width_mm: equivalent,
            height_mm: equivalent,
            bulge_mm: equivalent / 2.0,
        };
    }
    if area_mm2 >= PI * gap_mm * gap_mm / 4.0 {
        return Section {
            regime: Regime::Squished,
            width_mm: (area_mm2 - PI * gap_mm * gap_mm / 4.0) / gap_mm + gap_mm,
            height_mm: gap_mm,
            bulge_mm: gap_mm / 2.0,
        };
    }
    let height = gap_mm.min(equivalent);
    Section {
        regime: Regime::Starved,
        width_mm: 4.0 * area_mm2 / (PI * height),
        height_mm: height,
        bulge_mm: height / 2.0,
    }
}

pub fn gap_contact(area_mm2: f64, height_mm: f64, gap_mm: f64, swell: f64, spread_mm: f64) -> f64 {
    if gap_mm <= 1e-6 {
        return 1.0;
    }
    let reach = swell * (4.0 * area_mm2 / PI).sqrt() - (height_mm + gap_mm);
    let x = (reach / (2.0 * spread_mm) + 0.5).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn pokluda_rate(theta: f64) -> f64 {
    let c = theta.cos();
    let s = theta.sin();
    2.0_f64.powf(-5.0 / 3.0) * c * s * (2.0 - c).powf(1.0 / 3.0)
        / ((1.0 - c) * (1.0 + c).powf(1.0 / 3.0))
}

fn neck_table() -> &'static Vec<(f64, f64)> {
    static TABLE: OnceLock<Vec<(f64, f64)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![(0.0, 0.0), (1e-6, 1e-3)];
        let mut time = 1e-6;
        let mut theta = 1e-3;
        let mut step = 1e-6;
        while theta < PI / 2.0 - 1e-4 && time < 1e3 {
            let k1 = pokluda_rate(theta);
            let k2 = pokluda_rate((theta + step * k1 / 2.0).min(PI / 2.0 - 1e-9));
            let k3 = pokluda_rate((theta + step * k2 / 2.0).min(PI / 2.0 - 1e-9));
            let k4 = pokluda_rate((theta + step * k3).min(PI / 2.0 - 1e-9));
            theta = (theta + step / 6.0 * (k1 + 2.0 * k2 + 2.0 * k3 + k4)).min(PI / 2.0);
            time += step;
            table.push((time, theta));
            step = (step * 1.05_f64).min(0.01);
        }
        table
    })
}

pub fn neck_angle(dimensionless_time: f64) -> f64 {
    if dimensionless_time <= 0.0 {
        return 0.0;
    }
    let table = neck_table();
    if dimensionless_time >= table.last().unwrap().0 {
        return table.last().unwrap().1;
    }
    let mut lo = 0;
    let mut hi = table.len() - 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if table[mid].0 <= dimensionless_time {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return dimensionless_time.sqrt();
    }
    let (s0, t0) = table[lo];
    let (s1, t1) = table[hi];
    t0 + (t1 - t0) * (dimensionless_time - s0) / (s1 - s0)
}

pub fn corner_fill(
    squeeze: f64,
    fluidity_integral: f64,
    surface_tension: f64,
    bulge_mm: f64,
) -> f64 {
    if bulge_mm <= 0.0 {
        return 1.0;
    }
    let theta = neck_angle(surface_tension / (bulge_mm * 1e-3) * fluidity_integral);
    1.0 - (1.0 - squeeze) * (1.0 - theta.sin())
}

pub fn profile(
    width: f64,
    height: f64,
    fill_top: f64,
    fill_bottom: f64,
    bulge: Option<f64>,
    sides: usize,
) -> Vec<(f64, f64)> {
    let b = height / 2.0;
    let a = bulge.unwrap_or(b).min(width / 2.0);
    let c = (width / 2.0 - a).max(0.0);
    let top_edge = c + a * fill_top;
    let bottom_edge = c + a * fill_bottom;
    let mut points = vec![(-top_edge, b), (top_edge, b)];
    for k in 1..sides {
        let beta = PI / 2.0 - PI * k as f64 / sides as f64;
        let n = a * if beta >= 0.0 { fill_top } else { fill_bottom };
        points.push((c + n + (a - n) * beta.cos(), b * beta.sin()));
    }
    points.extend([(bottom_edge, -b), (-bottom_edge, -b)]);
    for k in 1..sides {
        let beta = -PI / 2.0 + PI * k as f64 / sides as f64;
        let n = a * if beta >= 0.0 { fill_top } else { fill_bottom };
        points.push((-(c + n + (a - n) * beta.cos()), b * beta.sin()));
    }
    points
}

pub fn polygon_area(points: &[(f64, f64)]) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .take(points.len())
        .map(|(&(x0, y0), &(x1, y1))| x0 * y1 - x1 * y0)
        .sum::<f64>()
        .abs()
        / 2.0
}

pub fn groove_depth(width: f64, height: f64, spacing: f64, fill_top: f64, samples: usize) -> f64 {
    let points = profile(width, height, fill_top, fill_top, None, 24);
    let b = height / 2.0;
    let half = spacing / 2.0;
    let top_at = |x: f64| {
        let x = x.abs();
        let mut best = f64::NEG_INFINITY;
        for (&(x0, y0), &(x1, y1)) in points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .take(points.len())
        {
            if y0 < 0.0 && y1 < 0.0 {
                continue;
            }
            if (x0 - x) * (x1 - x) <= 0.0 && x0 != x1 {
                let y = y0 + (y1 - y0) * (x - x0) / (x1 - x0);
                best = best.max(y);
            }
        }
        best
    };
    let mut lowest = b;
    for k in 0..=samples {
        let x = -half + spacing * k as f64 / samples as f64;
        lowest = lowest.min(top_at(x + half).max(top_at(x - half)));
    }
    (b - lowest).max(0.0)
}
