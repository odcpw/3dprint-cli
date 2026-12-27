use super::{Point, Result, error};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccuracyPolicy {
    pub quantum_mm: f64,
    pub max_coordinate_ticks: i64,
    /// Allowed numerical error, excluding unknown source tessellation error.
    pub max_boundary_error_mm: f64,
}
impl Default for AccuracyPolicy {
    fn default() -> Self {
        Self {
            quantum_mm: 1e-5,
            max_coordinate_ticks: 1_000_000_000,
            max_boundary_error_mm: 0.005,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Quantizer {
    policy: AccuracyPolicy,
    decimal_scale: Option<f64>,
}
impl Quantizer {
    pub fn new(policy: &AccuracyPolicy) -> Result<Self> {
        if !policy.quantum_mm.is_finite()
            || policy.quantum_mm <= 0.
            || !(1..=1_000_000_000).contains(&policy.max_coordinate_ticks)
            || !policy.max_boundary_error_mm.is_finite()
            || policy.max_boundary_error_mm < policy.quantum_mm / 2f64.sqrt()
        {
            return Err(error(
                "numeric_policy",
                "Finite positive quantum, <=1e9 tick range and adequate rounding error budget required.",
            ));
        }
        let exponent = -policy.quantum_mm.log10().round();
        let decimal_scale = if (0.0..=12.0).contains(&exponent) {
            let scale = 10_f64.powi(exponent as i32);
            (policy.quantum_mm == 1.0 / scale).then_some(scale)
        } else {
            None
        };
        Ok(Self {
            policy: policy.clone(),
            decimal_scale,
        })
    }
    pub fn tick(&self, mm: f64) -> Result<i64> {
        let scaled = mm / self.policy.quantum_mm;
        let rounded = scaled.round_ties_even();
        if !mm.is_finite()
            || !rounded.is_finite()
            || rounded.abs() > self.policy.max_coordinate_ticks as f64
        {
            return Err(error(
                "coordinate_range",
                "Nonfinite or out-of-range coordinate; supply an explicit local transform, never clamp/coarsen.",
            ));
        }
        Ok(rounded as i64) // checked finite and far inside i64 range before conversion
    }
    pub fn mm(&self, ticks: i64) -> f64 {
        // Decimal grids have an exact integer denominator. Dividing by it
        // rounds once, whereas multiplying by the rounded reciprocal can move
        // an exact source vertex (e.g. Z=7 on the 1e-5 grid) one ULP off-plane.
        // This changes no tick or source point and applies no geometric snap.
        if let Some(scale) = self.decimal_scale {
            return ticks as f64 / scale;
        }
        ticks as f64 * self.policy.quantum_mm
    }
    pub fn point(&self, xy: [f64; 2]) -> Result<Point> {
        Ok(Point {
            x: self.tick(xy[0])?,
            y: self.tick(xy[1])?,
        })
    }
    pub fn check_point(&self, p: Point) -> Result<()> {
        if p.x.unsigned_abs() > self.policy.max_coordinate_ticks as u64
            || p.y.unsigned_abs() > self.policy.max_coordinate_ticks as u64
        {
            Err(error(
                "coordinate_range",
                "Polygon or offset exceeds declared working range.",
            ))
        } else {
            Ok(())
        }
    }
    pub fn rounding_bound_mm(&self) -> f64 {
        self.policy.quantum_mm / 2f64.sqrt()
    }
    /// Z parity lattice unit `ε = quantum/2` (5e-6 mm at the default 1e-5 mm
    /// quantum). Vertex Z lives on even multiples of ε (the ordinary quantum
    /// grid) and section planes on odd multiples, so no section plane ever
    /// contains a vertex and a triangle crosses a plane iff its lattice Z
    /// interval strictly contains it. Invariant re-implemented in original Rust
    /// from Minetto, Volpato, Stolfi, Gregori, da Silva, "An optimal algorithm
    /// for 3D triangle mesh slicing", CAD 92 (2017) §3.1; no source was copied
    /// and no function correspondence is claimed. See
    /// research/fslicer/takeover-20260929/RESEARCH.md §1.2.
    pub fn z_lattice_epsilon_mm(&self) -> f64 {
        self.policy.quantum_mm / 2.
    }
    /// Even lattice coordinate of a vertex Z: `2 * round(z / 2ε)`. The vertex
    /// moves by at most ε in Z; the same round-half-even rule as `tick`.
    pub fn z_vertex_lattice(&self, z_mm: f64) -> Result<i64> {
        Ok(2 * self.tick(z_mm)?)
    }
    /// Odd lattice coordinate of a requested plane: `2 * floor(z / 2ε) + 1`,
    /// i.e. the odd plane at or just above the quantum tick at or below `z`.
    /// The plane moves by at most ε. Exact decimal grids use `mm()` for the
    /// floor comparison, so a plane requested exactly on a tick maps to the
    /// odd plane immediately above that tick (the half-open "solid immediately
    /// above section" rule).
    pub fn z_plane_lattice(&self, z_mm: f64) -> Result<i64> {
        let mut t = self.tick(z_mm)?;
        if self.mm(t) > z_mm {
            t -= 1;
        }
        Ok(2 * t + 1)
    }
    /// Section tick whose odd lattice plane `2 * tick + 1` is `lattice`.
    pub fn section_tick_of_plane_lattice(lattice: i64) -> Result<i64> {
        if lattice.rem_euclid(2) != 1 {
            return Err(error(
                "numeric_policy",
                "Section planes lie on odd multiples of the Z lattice unit.",
            ));
        }
        Ok((lattice - 1) / 2)
    }
}

