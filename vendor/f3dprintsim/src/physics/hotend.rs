//! Radial plug-flow heating of filament in the melt bore (Graetz series).

use std::collections::HashMap;
use std::f64::consts::PI;

use super::material::Material;

pub fn bessel_j(order: usize, x: f64) -> f64 {
    let count = (2.0 * x.abs()) as usize + 48;
    let count = count.max(64);
    let mut total = 0.0;
    for index in 0..count {
        let tau = PI * (index as f64 + 0.5) / count as f64;
        total += ((order as f64) * tau - x * tau.sin()).cos();
    }
    total / count as f64
}

pub fn eigenvalues(biot: f64, count: usize) -> Vec<f64> {
    let f = |lambda: f64| lambda * bessel_j(1, lambda) - biot * bessel_j(0, lambda);
    let mut roots = Vec::with_capacity(count);
    let mut lambda = 1e-6;
    let step = 0.02;
    let mut previous = f(lambda);
    while roots.len() < count {
        let next = lambda + step;
        let value = f(next);
        if previous == 0.0 || (previous < 0.0) != (value < 0.0) {
            let mut lo = lambda;
            let mut hi = next;
            let mut flo = previous;
            for _ in 0..60 {
                let before = (lo.to_bits(), hi.to_bits(), flo.to_bits());
                let mid = (lo + hi) / 2.0;
                let fm = f(mid);
                if (flo < 0.0) != (fm < 0.0) {
                    hi = mid;
                } else {
                    lo = mid;
                    flo = fm;
                }
                // Once the complete state is unchanged, further iterations
                // repeat the same floating-point operations and root bits.
                if before == (lo.to_bits(), hi.to_bits(), flo.to_bits()) {
                    break;
                }
            }
            roots.push((lo + hi) / 2.0);
        }
        lambda = next;
        previous = value;
    }
    roots
}

#[derive(Clone, Copy, Debug)]
pub struct Mode {
    pub lambda: f64,
    pub mean: f64,
    pub centre: f64,
}

#[derive(Clone, Debug)]
pub struct ModeSet {
    pub alpha: f64,
    pub biot: f64,
    pub modes: Vec<Mode>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RadiusPosition {
    Mean,
    Centre,
    Wall,
    Skin,
}

#[derive(Clone, Debug)]
pub struct HotEnd {
    length_m: f64,
    radius_m: f64,
    wall_h_w_m2k: f64,
    material: Material,
    density_kg_m3: f64,
    inlet_c: f64,
    crystallinity: f64,
    latent_j_kg: f64,
    terms: usize,
    cache: HashMap<u64, ModeSet>,
}

impl HotEnd {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        m.map(&self.cache)?;
        for modes in self.cache.values() {
            m.vec(&modes.modes)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        heated_length_mm: f64,
        bore_radius_mm: f64,
        wall_h_w_m2k: f64,
        material: Material,
        density_kg_m3: f64,
        inlet_c: f64,
        crystallinity: f64,
        latent_j_kg: f64,
        terms: usize,
    ) -> Self {
        Self {
            length_m: heated_length_mm * 1e-3,
            radius_m: bore_radius_mm * 1e-3,
            wall_h_w_m2k,
            material,
            density_kg_m3,
            inlet_c,
            crystallinity,
            latent_j_kg,
            terms,
            cache: HashMap::new(),
        }
    }

    pub fn set_inlet_c(&mut self, inlet_c: f64) {
        if self.inlet_c != inlet_c {
            self.inlet_c = inlet_c;
            self.cache.clear();
        }
    }

    pub fn modes(&mut self, wall_c: f64) -> &ModeSet {
        // The solution uses the exact wall temperature, so its identity must too.
        let key = wall_c.to_bits();
        self.cache.entry(key).or_insert_with(|| {
            let span = (wall_c - self.inlet_c).max(1.0);
            let effective_cp = (self.material.enthalpy(wall_c)
                - self.material.enthalpy(self.inlet_c)
                + self.crystallinity * self.latent_j_kg)
                / span;
            let effective_k: f64 = (0..16)
                .map(|index| {
                    self.material
                        .conductivity(self.inlet_c + span * (index as f64 + 0.5) / 16.0)
                })
                .sum::<f64>()
                / 16.0;
            let alpha = effective_k / (self.density_kg_m3 * effective_cp);
            let biot = if self.wall_h_w_m2k.is_finite() {
                self.wall_h_w_m2k * self.radius_m / effective_k
            } else {
                f64::INFINITY
            };
            let modes = eigenvalues(if biot.is_finite() { biot } else { 1e9 }, self.terms)
                .into_iter()
                .map(|lambda| {
                    if biot.is_finite() {
                        let j0 = bessel_j(0, lambda);
                        Mode {
                            lambda,
                            mean: 4.0 * biot * biot
                                / (lambda * lambda * (lambda * lambda + biot * biot)),
                            centre: 2.0 * biot / ((lambda * lambda + biot * biot) * j0),
                        }
                    } else {
                        Mode {
                            lambda,
                            mean: 4.0 / (lambda * lambda),
                            centre: 2.0 / (lambda * bessel_j(1, lambda)),
                        }
                    }
                })
                .collect();
            ModeSet { alpha, biot, modes }
        })
    }

    pub fn peclet(&mut self, flow_m3_s: f64, wall_c: f64) -> f64 {
        let alpha = self.modes(wall_c).alpha;
        flow_m3_s / (PI * self.length_m * alpha)
    }

    pub fn theta(
        &mut self,
        flow_m3_s: f64,
        wall_c: f64,
        where_at: RadiusPosition,
        shell: f64,
    ) -> f64 {
        if flow_m3_s <= 0.0 {
            return 0.0;
        }
        let length = self.length_m;
        let modes = self.modes(wall_c);
        let z = PI * modes.alpha * length / flow_m3_s;
        let a = (1.0 - shell).sqrt();
        let mut total = 0.0;
        for mode in &modes.modes {
            let decay = (-mode.lambda * mode.lambda * z).exp();
            if decay < 1e-16 {
                break;
            }
            total += match where_at {
                RadiusPosition::Mean => mode.mean * decay,
                RadiusPosition::Centre => mode.centre * decay,
                RadiusPosition::Wall => mode.centre * bessel_j(0, mode.lambda) * decay,
                RadiusPosition::Skin => {
                    let shell_mean = 2.0
                        * (bessel_j(1, mode.lambda) - a * bessel_j(1, a * mode.lambda))
                        / (mode.lambda * (1.0 - a * a));
                    mode.centre * shell_mean * decay
                }
            };
        }
        total
    }

    pub fn exit_temperature(
        &mut self,
        flow_m3_s: f64,
        wall_c: f64,
        where_at: RadiusPosition,
    ) -> f64 {
        wall_c - (wall_c - self.inlet_c) * self.theta(flow_m3_s, wall_c, where_at, 0.2)
    }

    /// Temperature inside the equivalent straight heated bore. Coordinates are
    /// fractions of heated length and radius. This is the same plug-flow series
    /// as `exit_temperature`, not a resolved nozzle/cone or melting front.
    pub fn temperature_at(&mut self, flow_m3_s: f64, wall_c: f64, axial: f64, radial: f64) -> f64 {
        assert!((0.0..=1.0).contains(&axial) && (0.0..=1.0).contains(&radial));
        if axial == 0.0 {
            return self.inlet_c;
        }
        if flow_m3_s <= 0.0 {
            return wall_c;
        }
        let length = self.length_m;
        let inlet = self.inlet_c;
        let modes = self.modes(wall_c);
        let z = PI * modes.alpha * length * axial / flow_m3_s;
        let theta: f64 = modes
            .modes
            .iter()
            .map(|mode| {
                mode.centre * bessel_j(0, mode.lambda * radial) * (-mode.lambda.powi(2) * z).exp()
            })
            .sum();
        wall_c - (wall_c - inlet) * theta
    }

    /// Stationary, initially uniform cylinder after an imposed wall-temperature
    /// step. Axial conduction and heater/controller dynamics are absent.
    pub fn temperature_after_dwell(
        &mut self,
        seconds: f64,
        wall_c: f64,
        position: RadiusPosition,
    ) -> f64 {
        assert!(seconds.is_finite() && seconds >= 0.0);
        if seconds == 0.0 {
            return self.inlet_c;
        }
        let radius = self.radius_m;
        let inlet = self.inlet_c;
        let modes = self.modes(wall_c);
        let fourier = modes.alpha * seconds / radius.powi(2);
        let theta: f64 = modes
            .modes
            .iter()
            .map(|mode| {
                let coefficient = match position {
                    RadiusPosition::Mean => mode.mean,
                    RadiusPosition::Centre => mode.centre,
                    RadiusPosition::Wall => mode.centre * bessel_j(0, mode.lambda),
                    RadiusPosition::Skin => {
                        let a = 0.8_f64.sqrt();
                        mode.centre
                            * 2.0
                            * (bessel_j(1, mode.lambda) - a * bessel_j(1, a * mode.lambda))
                            / (mode.lambda * 0.2)
                    }
                };
                coefficient * (-mode.lambda.powi(2) * fourier).exp()
            })
            .sum();
        wall_c - (wall_c - inlet) * theta
    }
}
