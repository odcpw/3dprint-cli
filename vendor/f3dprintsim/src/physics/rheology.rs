//! Cross WLF melt viscosity and a capillary approximation of nozzle pressure.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct Viscosity {
    pub d1_pa_s: f64,
    pub d2_c: f64,
    pub a1: f64,
    pub a2_k: f64,
}

impl Viscosity {
    /// Zero-shear WLF viscosity. Below the reference transition this reduced
    /// melt law is immobile; it does not resolve glassy solid creep.
    pub fn eta0(&self, temp_c: f64) -> f64 {
        let excess = temp_c - self.d2_c;
        if excess <= 0.0 {
            return f64::INFINITY;
        }
        self.d1_pa_s * (-self.a1 * excess / (self.a2_k + excess)).exp()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Shear {
    pub power_law_index: f64,
    pub tau_star_pa: f64,
}

#[derive(Clone, Debug)]
pub struct Rheology {
    viscosity: Viscosity,
    shear: Shear,
    pub reference_c: f64,
    pub eta_ref: f64,
    taus: Vec<f64>,
    flow_f: Vec<f64>,
}

impl Rheology {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        m.vec(&self.taus)?;
        m.vec(&self.flow_f)?;
        Ok(())
    }

    pub fn new(viscosity: Viscosity, shear: Shear, reference_c: f64) -> Self {
        let mut result = Self {
            viscosity,
            shear,
            reference_c,
            eta_ref: 0.0,
            taus: Vec::with_capacity(400),
            flow_f: Vec::with_capacity(400),
        };
        result.eta_ref = result.eta0(reference_c);
        result.build_table();
        result
    }

    pub fn eta0(&self, temp_c: f64) -> f64 {
        self.viscosity.eta0(temp_c)
    }

    pub fn shift(&self, temp_c: f64) -> f64 {
        self.eta0(temp_c) / self.eta_ref
    }

    pub fn eta(&self, shear_rate: f64, temp_c: f64) -> f64 {
        let eta0 = self.eta0(temp_c);
        if !eta0.is_finite() {
            return f64::INFINITY;
        }
        eta0 / (1.0
            + (eta0 * shear_rate / self.shear.tau_star_pa).powf(1.0 - self.shear.power_law_index))
    }

    pub fn stress_ref(&self, shear_rate: f64) -> f64 {
        self.eta_ref * shear_rate
            / (1.0
                + (self.eta_ref * shear_rate / self.shear.tau_star_pa)
                    .powf(1.0 - self.shear.power_law_index))
    }

    fn build_table(&mut self) {
        const COUNT: usize = 400;
        let tau_lo: f64 = 1e-2;
        let tau_hi: f64 = 5e7;
        let mut shear_rates = Vec::with_capacity(COUNT);
        for index in 0..COUNT {
            let tau = tau_lo * (tau_hi / tau_lo).powf(index as f64 / (COUNT - 1) as f64);
            let (mut lo, mut hi) = (1e-12_f64, 1e9_f64);
            for _ in 0..200 {
                let mid = (lo * hi).sqrt();
                if self.stress_ref(mid) < tau {
                    lo = mid;
                } else {
                    hi = mid;
                }
                if hi / lo < 1.0 + 1e-12 {
                    break;
                }
            }
            self.taus.push(tau);
            shear_rates.push((lo * hi).sqrt());
        }
        let first = self.taus[0];
        let mut integral = first.powi(4) / (4.0 * self.eta_ref);
        self.flow_f.push(integral / first.powi(3));
        for index in 1..COUNT {
            let a = self.taus[index - 1];
            let b = self.taus[index];
            let fa = a * a * shear_rates[index - 1];
            let fb = b * b * shear_rates[index];
            integral += (fa + fb) / 2.0 * (b - a);
            self.flow_f.push(integral / b.powi(3));
        }
    }

    pub fn wall_stress_ref(&self, apparent: f64) -> f64 {
        if apparent <= self.flow_f[0] {
            return apparent * 4.0 * self.eta_ref;
        }
        let last = self.flow_f.len() - 1;
        if apparent >= self.flow_f[last] {
            let slope = (self.taus[last] / self.taus[last - 10]).ln()
                / (self.flow_f[last] / self.flow_f[last - 10]).ln();
            return self.taus[last] * (apparent / self.flow_f[last]).powf(slope);
        }
        let index = self.flow_f.partition_point(|&value| value < apparent);
        let fa = self.flow_f[index - 1];
        let fb = self.flow_f[index];
        let weight = (apparent / fa).ln() / (fb / fa).ln();
        (self.taus[index - 1].ln() * (1.0 - weight) + self.taus[index].ln() * weight).exp()
    }

    pub fn capillary_pressure(
        &self,
        flow_m3_s: f64,
        radius_m: f64,
        length_m: f64,
        temp_c: f64,
    ) -> f64 {
        if flow_m3_s <= 0.0 {
            return 0.0;
        }
        let shift = self.shift(temp_c);
        if !shift.is_finite() {
            return f64::INFINITY;
        }
        let tau = self.wall_stress_ref(shift * flow_m3_s / (PI * radius_m.powi(3)));
        2.0 * length_m * tau / radius_m
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NozzleGeometry {
    pub orifice_diameter_mm: f64,
    pub orifice_length_mm: f64,
    pub entrance_equivalent_length_mm: f64,
    pub bore_diameter_mm: f64,
    pub melt_zone_length_mm: f64,
    pub cone_half_angle_deg: f64,
}

#[derive(Clone, Debug)]
pub struct Nozzle {
    pub rheology: Rheology,
    pub radius_m: f64,
    land_m: f64,
    bore_m: f64,
    melt_length_m: f64,
    tan_alpha: f64,
    flows: Vec<f64>,
    pressures: Vec<f64>,
    pressure_slopes: Vec<f64>,
    flow_slopes: Vec<f64>,
}

impl Nozzle {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        self.rheology.checkpoint_heap(m)?;
        for v in [
            &self.flows,
            &self.pressures,
            &self.pressure_slopes,
            &self.flow_slopes,
        ] {
            m.vec(v)?;
        }
        Ok(())
    }

    pub fn new(rheology: Rheology, geometry: NozzleGeometry) -> Self {
        let mut result = Self {
            rheology,
            radius_m: geometry.orifice_diameter_mm / 2.0 * 1e-3,
            land_m: (geometry.orifice_length_mm + geometry.entrance_equivalent_length_mm) * 1e-3,
            bore_m: geometry.bore_diameter_mm / 2.0 * 1e-3,
            melt_length_m: geometry.melt_zone_length_mm * 1e-3,
            tan_alpha: geometry.cone_half_angle_deg.to_radians().tan(),
            flows: Vec::with_capacity(161),
            pressures: Vec::with_capacity(161),
            pressure_slopes: Vec::new(),
            flow_slopes: Vec::new(),
        };
        for index in 0..161 {
            let flow = 1e-14 * 10.0_f64.powf(index as f64 / 20.0);
            result.flows.push(flow);
            result.pressures.push(result.pressure_ref(flow));
        }
        result.pressure_slopes = log_slopes(&result.flows, &result.pressures);
        result.flow_slopes = log_slopes(&result.pressures, &result.flows);
        result
    }

    pub fn pressure_ref(&self, flow_m3_s: f64) -> f64 {
        if flow_m3_s <= 0.0 {
            return 0.0;
        }
        let rh = &self.rheology;
        let mut total =
            2.0 * self.melt_length_m * rh.wall_stress_ref(flow_m3_s / (PI * self.bore_m.powi(3)))
                / self.bore_m;
        total += 2.0 * self.land_m * rh.wall_stress_ref(flow_m3_s / (PI * self.radius_m.powi(3)))
            / self.radius_m;
        let steps = 48;
        let lo = self.radius_m.ln();
        let hi = self.bore_m.ln();
        let mut previous = None;
        for index in 0..=steps {
            let radius = (lo + (hi - lo) * index as f64 / steps as f64).exp();
            let value =
                2.0 * rh.wall_stress_ref(flow_m3_s / (PI * radius.powi(3))) / self.tan_alpha;
            if let Some(before) = previous {
                total += (value + before) / 2.0 * (hi - lo) / steps as f64;
            }
            previous = Some(value);
        }
        total
    }

    pub fn pressure(&self, flow_m3_s: f64, temp_c: f64) -> f64 {
        if flow_m3_s <= 0.0 {
            return 0.0;
        }
        let shift = self.rheology.shift(temp_c);
        if !shift.is_finite() {
            return f64::INFINITY;
        }
        log_interp(
            &self.flows,
            &self.pressures,
            &self.pressure_slopes,
            shift * flow_m3_s,
        )
    }

    pub fn flow(&self, pressure_pa: f64, temp_c: f64) -> f64 {
        if pressure_pa <= 0.0 {
            return 0.0;
        }
        let shift = self.rheology.shift(temp_c);
        if !shift.is_finite() {
            return 0.0;
        }
        log_interp(&self.pressures, &self.flows, &self.flow_slopes, pressure_pa) / shift
    }

    pub fn resistance(&self, flow_m3_s: f64, temp_c: f64) -> f64 {
        self.pressure(flow_m3_s, temp_c) / flow_m3_s
    }

    pub fn wall_shear_rate(&self, flow_m3_s: f64) -> f64 {
        4.0 * flow_m3_s / (PI * self.radius_m.powi(3))
    }
}

fn log_slopes(xs: &[f64], ys: &[f64]) -> Vec<f64> {
    xs.windows(2)
        .zip(ys.windows(2))
        .map(|(x, y)| (y[1] / y[0]).ln() / (x[1] / x[0]).ln())
        .collect()
}

fn log_interp(xs: &[f64], ys: &[f64], slopes: &[f64], x: f64) -> f64 {
    let index = if x <= xs[0] {
        1
    } else if x >= xs[xs.len() - 1] {
        xs.len() - 1
    } else {
        xs.partition_point(|&value| value < x)
    };
    let (x0, x1, y0, y1) = (xs[index - 1], xs[index], ys[index - 1], ys[index]);
    if y0 <= 0.0 || y1 <= 0.0 {
        return y0 + (y1 - y0) * (x - x0) / (x1 - x0);
    }
    let slope = slopes[index - 1];
    y0 * (x / x0).powf(slope)
}

pub fn tanner_swell(weissenberg: f64) -> f64 {
    0.1 + (1.0 + weissenberg * weissenberg / 2.0).powf(1.0 / 6.0)
}
