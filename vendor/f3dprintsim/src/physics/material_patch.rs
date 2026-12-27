//! Conservative, height-averaged flow of an already-wetted periodic thin layer.
//!
//! This is a supported lubrication approximation with a no-slip bed and a
//! shear-free top, not a three-dimensional free-surface or solid-creep solver.
//! Surface coordinates follow transported material volume. Shared faces carry
//! both volume and donor enthalpy; reconstructed depth also changes the next
//! bed resistance and lateral conduction area. All geometry and fluxes use SI.
//!
//! Pressure is rho*g*h - gamma*laplacian(h), with mobility h^3/(3*eta(T)).
//! Viscous/gravitational mechanical work is not deposited as heat. Boundary
//! heat accounts only for bed, convection and radiation; transport/conduction
//! conserve thermal enthalpy. There is no moving wet/dry front or contact line.

use super::{material::Material, rheology::Viscosity};

const SIGMA: f64 = 5.670374419e-8;
const MIN_T_C: f64 = -50.0;
const MAX_T_C: f64 = 500.0;
const MAX_CELLS: usize = 1_048_576;
const MAX_SUBSTEPS: u64 = 1_000_000;

#[derive(Clone, Debug)]
pub struct Config {
    pub nx: usize,
    pub ny: usize,
    pub dx_m: f64,
    pub dy_m: f64,
    pub density_kg_m3: f64,
    pub gravity_m_s2: f64,
    pub surface_tension_n_m: f64,
    pub bed_contact_w_m2_k: f64,
    pub convection_w_m2_k: f64,
    pub emissivity: f64,
    pub flow_enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            nx: 16,
            ny: 16,
            dx_m: 0.001,
            dy_m: 0.001,
            density_kg_m3: 1240.0,
            gravity_m_s2: 9.80665,
            surface_tension_n_m: 0.03,
            bed_contact_w_m2_k: 250.0,
            convection_w_m2_k: 8.0,
            emissivity: 0.92,
            flow_enabled: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Patch {
    config: Config,
    material: Material,
    viscosity: Viscosity,
    heights: Vec<f64>,
    temperatures: Vec<f64>,
    time: f64,
    boundary_heat: f64,
    steps: u64,
}

struct Rates {
    // Each cell owns its positive x and y face. Signed flux is m^3/s.
    flow_x: Vec<f64>,
    flow_y: Vec<f64>,
    power_w: Vec<f64>,
    boundary_power_w: f64,
    stable_dt_s: f64,
}

impl Patch {
    pub fn new(
        config: Config,
        material: Material,
        viscosity: Viscosity,
        heights_m: Vec<f64>,
        temperatures_c: Vec<f64>,
    ) -> Result<Self, String> {
        validate_config(&config)?;
        let n = config.nx * config.ny;
        if heights_m.len() != n || temperatures_c.len() != n {
            return Err("patch cell arrays do not match nx*ny".into());
        }
        if !viscosity.d1_pa_s.is_finite()
            || viscosity.d1_pa_s <= 0.0
            || !viscosity.d2_c.is_finite()
            || !viscosity.a1.is_finite()
            || viscosity.a1 < 0.0
            || !viscosity.a2_k.is_finite()
            || viscosity.a2_k <= 0.0
        {
            return Err("invalid positive WLF viscosity parameters".into());
        }
        let patch = Self {
            config,
            material,
            viscosity,
            heights: heights_m,
            temperatures: temperatures_c,
            time: 0.0,
            boundary_heat: 0.0,
            steps: 0,
        };
        patch.validate_state(&patch.heights, &patch.temperatures)?;
        Ok(patch)
    }

    pub fn time_s(&self) -> f64 {
        self.time
    }

    /// Cell-centred material surface above the flat bed, in row-major order.
    pub fn heights_m(&self) -> &[f64] {
        &self.heights
    }

    pub fn temperatures_c(&self) -> &[f64] {
        &self.temperatures
    }

    pub fn volume_m3(&self) -> f64 {
        self.heights.iter().sum::<f64>() * self.area()
    }

    /// Thermal enthalpy relative to Material's unchanged reference datum.
    pub fn thermal_energy_j(&self) -> f64 {
        self.heights
            .iter()
            .zip(&self.temperatures)
            .map(|(&h, &t)| self.config.density_kg_m3 * self.area() * h * self.material.enthalpy(t))
            .sum()
    }

    /// Net heat entering the material from all external thermal boundaries.
    pub fn boundary_heat_j(&self) -> f64 {
        self.boundary_heat
    }

    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Total bed-to-height-averaged-material conductance for current geometry.
    pub fn bed_conductance_w_k(&self) -> f64 {
        self.heights
            .iter()
            .zip(&self.temperatures)
            .map(|(&h, &t)| self.bed_g(h, t))
            .sum()
    }

    /// Explicit conservative substeps. A failed step is not installed, while
    /// any earlier successful substeps remain visible through time_s().
    pub fn advance_to(
        &mut self,
        target_s: f64,
        max_step_s: f64,
        bed_c: f64,
        ambient_c: f64,
    ) -> Result<(), String> {
        if !target_s.is_finite() || target_s < self.time {
            return Err("target time must be finite and cannot run backwards".into());
        }
        if !max_step_s.is_finite() || max_step_s <= 0.0 {
            return Err("maximum substep must be finite and positive".into());
        }
        for t in [bed_c, ambient_c] {
            self.validate_temperature(t)?;
        }
        if (target_s - self.time) / max_step_s > MAX_SUBSTEPS as f64 {
            return Err(
                "requested maximum timestep requires more than one million substeps".into(),
            );
        }
        let first_step = self.steps;
        while self.time < target_s {
            if self.steps - first_step >= MAX_SUBSTEPS {
                return Err("patch exceeded one million stable substeps in one advance".into());
            }
            let rates = self.rates(bed_c, ambient_c)?;
            let remaining = target_s - self.time;
            let dt = remaining.min(max_step_s).min(rates.stable_dt_s);
            if !dt.is_finite() || dt <= 0.0 || self.time + dt <= self.time {
                return Err("patch stable timestep cannot make representable progress".into());
            }
            self.step(dt, &rates)?;
            self.time = if dt == remaining {
                target_s
            } else {
                self.time + dt
            };
            self.steps += 1;
        }
        Ok(())
    }

    fn area(&self) -> f64 {
        self.config.dx_m * self.config.dy_m
    }

    fn right(&self, i: usize) -> usize {
        if i % self.config.nx + 1 == self.config.nx {
            i + 1 - self.config.nx
        } else {
            i + 1
        }
    }

    fn up(&self, i: usize) -> usize {
        (i + self.config.nx) % self.heights.len()
    }

    fn validate_temperature(&self, t: f64) -> Result<(), String> {
        if !t.is_finite() || !(MIN_T_C..=MAX_T_C).contains(&t) {
            return Err("patch temperature outside finite -50..500 C domain".into());
        }
        let cp = self.material.cp(t);
        let k = self.material.conductivity(t);
        if !cp.is_finite()
            || cp <= 0.0
            || !k.is_finite()
            || k <= 0.0
            || !self.material.enthalpy(t).is_finite()
        {
            return Err("patch requires positive finite heat capacity and conductivity".into());
        }
        let eta = self.viscosity.eta0(t);
        if eta.is_nan() || eta <= 0.0 {
            return Err("patch viscosity overflow/underflow or invalid parameters".into());
        }
        Ok(())
    }

    fn validate_state(&self, heights: &[f64], temperatures: &[f64]) -> Result<(), String> {
        let c = &self.config;
        // Explicit scope bounds: shallow relative to both periodic dimensions,
        // and modest local slope. No heights or fill fractions are clipped.
        let max_depth = 0.1 * (c.nx as f64 * c.dx_m).min(c.ny as f64 * c.dy_m);
        for i in 0..heights.len() {
            let h = heights[i];
            if !h.is_finite() || h <= 0.0 || h > max_depth {
                return Err(
                    "patch needs strictly positive shallow-layer heights (depth/domain <= 0.1)"
                        .into(),
                );
            }
            if (heights[self.right(i)] - h).abs() > 0.25 * c.dx_m
                || (heights[self.up(i)] - h).abs() > 0.25 * c.dy_m
            {
                return Err("patch surface slope exceeds the 0.25 thin-layer domain".into());
            }
            self.validate_temperature(temperatures[i])?;
        }
        Ok(())
    }

    fn bed_g(&self, h: f64, t: f64) -> f64 {
        if self.config.bed_contact_w_m2_k == 0.0 {
            return 0.0;
        }
        self.area()
            / (h / (2.0 * self.material.conductivity(t)) + 1.0 / self.config.bed_contact_w_m2_k)
    }

    fn rates(&self, bed_c: f64, ambient_c: f64) -> Result<Rates, String> {
        let c = &self.config;
        let n = self.heights.len();
        let area = self.area();
        let mut result = Rates {
            flow_x: vec![0.0; n],
            flow_y: vec![0.0; n],
            power_w: vec![0.0; n],
            boundary_power_w: 0.0,
            stable_dt_s: f64::INFINITY,
        };
        let mut pressure = vec![0.0; n];
        let mut mobility = vec![0.0; n];
        let mut thermal_g = vec![0.0; n];
        let mut outgoing = vec![0.0; n];
        let mut max_mobility: f64 = 0.0;
        let min_t = self
            .temperatures
            .iter()
            .copied()
            .fold(bed_c.min(ambient_c), f64::min);
        let max_t = self
            .temperatures
            .iter()
            .copied()
            .fold(bed_c.max(ambient_c), f64::max);
        let min_cp = self.material.minimum_cp_between(min_t, max_t);
        if !min_cp.is_finite() || min_cp <= 0.0 {
            return Err("nonpositive material heat capacity inside thermal interval".into());
        }
        for i in 0..n {
            let h = self.heights[i];
            let t = self.temperatures[i];
            if c.flow_enabled {
                let left = if i % c.nx == 0 { i + c.nx - 1 } else { i - 1 };
                let down = (i + n - c.nx) % n;
                let lap = (self.heights[self.right(i)] - 2.0 * h + self.heights[left])
                    / c.dx_m.powi(2)
                    + (self.heights[self.up(i)] - 2.0 * h + self.heights[down]) / c.dy_m.powi(2);
                pressure[i] = c.density_kg_m3 * c.gravity_m_s2 * h - c.surface_tension_n_m * lap;
                mobility[i] = h.powi(3) / (3.0 * self.viscosity.eta0(t));
                max_mobility = max_mobility.max(mobility[i]);
            }
            let bed_g = self.bed_g(h, t);
            let ambient_k = ambient_c + 273.15;
            let tk = t + 273.15;
            // Secant form avoids subtracting nearly equal fourth powers.
            let radiation_g =
                c.emissivity * SIGMA * area * (tk + ambient_k) * (tk * tk + ambient_k * ambient_k);
            let top_g = c.convection_w_m2_k * area + radiation_g;
            let power = bed_g * (bed_c - t) + top_g * (ambient_c - t);
            result.power_w[i] = power;
            result.boundary_power_w += power;
            thermal_g[i] = bed_g
                + c.convection_w_m2_k * area
                + 4.0 * c.emissivity * SIGMA * area * tk.max(ambient_k).powi(3);
        }
        for i in 0..n {
            for (axis, j, distance, width) in [
                (0, self.right(i), c.dx_m, c.dy_m),
                (1, self.up(i), c.dy_m, c.dx_m),
            ] {
                let flow = -(mobility[i] + mobility[j]) * 0.5 * (pressure[j] - pressure[i])
                    / distance
                    * width;
                if !flow.is_finite() {
                    return Err("nonfinite patch face flux".into());
                }
                if axis == 0 {
                    result.flow_x[i] = flow;
                } else {
                    result.flow_y[i] = flow;
                }
                outgoing[if flow >= 0.0 { i } else { j }] += flow.abs();
                let ki = self.material.conductivity(self.temperatures[i]);
                let kj = self.material.conductivity(self.temperatures[j]);
                let g = 2.0 / (1.0 / ki + 1.0 / kj) * self.heights[i].min(self.heights[j]) * width
                    / distance;
                let heat = g * (self.temperatures[j] - self.temperatures[i]);
                result.power_w[i] += heat;
                result.power_w[j] -= heat;
                thermal_g[i] += g;
                thermal_g[j] += g;
            }
        }
        let spectral_lap = 4.0 / c.dx_m.powi(2) + 4.0 / c.dy_m.powi(2);
        let mechanical_rate = max_mobility
            * (c.density_kg_m3 * c.gravity_m_s2 * spectral_lap
                + c.surface_tension_n_m * spectral_lap.powi(2));
        if mechanical_rate > 0.0 {
            result.stable_dt_s = result.stable_dt_s.min(0.2 / mechanical_rate);
        }
        for i in 0..n {
            let volume = self.heights[i] * area;
            if outgoing[i] > 0.0 {
                // Total donor outflow is bounded before simultaneous transfers.
                result.stable_dt_s = result.stable_dt_s.min(0.2 * volume / outgoing[i]);
            }
            if thermal_g[i] > 0.0 {
                result.stable_dt_s = result
                    .stable_dt_s
                    .min(0.2 * c.density_kg_m3 * volume * min_cp / thermal_g[i]);
            }
        }
        if result.power_w.iter().any(|p| !p.is_finite())
            || !result.boundary_power_w.is_finite()
            || result.stable_dt_s.is_nan()
        {
            return Err("nonfinite patch thermal/stability calculation".into());
        }
        Ok(result)
    }

    fn step(&mut self, dt: f64, rates: &Rates) -> Result<(), String> {
        let n = self.heights.len();
        let area = self.area();
        let rho = self.config.density_kg_m3;
        let mut delta_volume = vec![0.0; n];
        // Relative enthalpy update avoids subtracting a large reference energy.
        // Donor outflow cancels exactly against the donor mass change. Only
        // incoming material with different enthalpy changes specific enthalpy.
        let mut delta_relative_energy: Vec<f64> = rates.power_w.iter().map(|p| dt * p).collect();
        for i in 0..n {
            for (j, flow) in [
                (self.right(i), rates.flow_x[i]),
                (self.up(i), rates.flow_y[i]),
            ] {
                let volume = dt * flow;
                delta_volume[i] -= volume;
                delta_volume[j] += volume;
                let (donor, receiver) = if volume >= 0.0 { (i, j) } else { (j, i) };
                delta_relative_energy[receiver] += rho
                    * volume.abs()
                    * self
                        .material
                        .enthalpy_change(self.temperatures[receiver], self.temperatures[donor]);
            }
        }
        let mut heights = Vec::with_capacity(n);
        let mut temperatures = Vec::with_capacity(n);
        for i in 0..n {
            let volume = self.heights[i] * area + delta_volume[i];
            if !volume.is_finite() || volume <= 0.0 {
                return Err("patch step would remove all material from a wetted cell".into());
            }
            heights.push(if delta_volume[i] == 0.0 {
                self.heights[i]
            } else {
                volume / area
            });
            let delta = delta_relative_energy[i];
            temperatures.push(if delta == 0.0 {
                self.temperatures[i]
            } else {
                self.material.temperature_of_enthalpy(
                    self.material.enthalpy(self.temperatures[i]) + delta / (rho * volume),
                )
            });
        }
        self.validate_state(&heights, &temperatures)?;
        let next_boundary_heat = self.boundary_heat + dt * rates.boundary_power_w;
        if !next_boundary_heat.is_finite() {
            return Err("patch boundary energy overflow".into());
        }
        self.heights = heights;
        self.temperatures = temperatures;
        self.boundary_heat = next_boundary_heat;
        Ok(())
    }
}

pub(super) fn validate_config(c: &Config) -> Result<(), String> {
    let count = c.nx.checked_mul(c.ny);
    if c.nx < 3 || c.ny < 3 || count.is_none_or(|n| n > MAX_CELLS) {
        return Err("periodic patch needs nx,ny >= 3 and at most 1048576 cells".into());
    }
    for spacing in [c.dx_m, c.dy_m] {
        if !spacing.is_finite() || !(1e-8..=1.0).contains(&spacing) {
            return Err("patch cell spacing outside finite 1e-8..1 m domain".into());
        }
    }
    for (value, limit, name) in [
        (c.density_kg_m3, 1e5, "density"),
        (c.gravity_m_s2, 1e4, "gravity"),
        (c.surface_tension_n_m, 10.0, "surface tension"),
        (c.bed_contact_w_m2_k, 1e8, "bed contact coefficient"),
        (c.convection_w_m2_k, 1e6, "convection coefficient"),
        (c.emissivity, 1.0, "emissivity"),
    ] {
        if !value.is_finite() || value < 0.0 || value > limit {
            return Err(format!("patch {name} outside finite 0..{limit} domain"));
        }
    }
    if c.density_kg_m3 == 0.0 {
        return Err("patch density must be positive".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn config(nx: usize) -> Config {
        Config {
            nx,
            ny: 4,
            dx_m: 0.016 / nx as f64,
            dy_m: 0.004,
            density_kg_m3: 1200.0,
            gravity_m_s2: 9.81,
            surface_tension_n_m: 0.0,
            bed_contact_w_m2_k: 0.0,
            convection_w_m2_k: 0.0,
            emissivity: 0.0,
            flow_enabled: true,
        }
    }

    fn viscosity(eta: f64) -> Viscosity {
        Viscosity {
            d1_pa_s: eta,
            d2_c: 0.0,
            a1: 0.0,
            a2_k: 50.0,
        }
    }

    fn wave(c: &Config, amplitude: f64) -> Vec<f64> {
        (0..c.nx * c.ny)
            .map(|i| 0.001 * (1.0 + amplitude * (TAU * (i % c.nx) as f64 / c.nx as f64).cos()))
            .collect()
    }

    fn make(c: Config, heights: Vec<f64>, temperatures: Vec<f64>, eta: f64) -> Patch {
        Patch::new(
            c,
            Material::constant(1800.0, 0.18),
            viscosity(eta),
            heights,
            temperatures,
        )
        .unwrap()
    }

    fn amplitude(p: &Patch) -> f64 {
        2.0 / p.heights.len() as f64
            * p.heights
                .iter()
                .enumerate()
                .map(|(i, &h)| h * (TAU * (i % p.config.nx) as f64 / p.config.nx as f64).cos())
                .sum::<f64>()
    }

    #[test]
    fn small_amplitude_gravity_and_capillary_decay_refine_to_analytic_rate() {
        for gamma in [0.0, 0.03] {
            let mut errors = Vec::new();
            for nx in [16, 32, 64] {
                let mut c = config(nx);
                c.surface_tension_n_m = gamma;
                let n = c.nx * c.ny;
                let mut p = make(c.clone(), wave(&c, 1e-4), vec![180.0; n], 2.0);
                let a0 = amplitude(&p);
                let k = TAU / 0.016;
                let rate = 0.001_f64.powi(3) / (3.0 * 2.0)
                    * (c.density_kg_m3 * c.gravity_m_s2 * k * k + gamma * k.powi(4));
                let end = 0.2 / rate;
                p.advance_to(end, end / 10_000.0, 180.0, 180.0).unwrap();
                let actual = amplitude(&p) / a0;
                let expected = (-0.2_f64).exp();
                errors.push((actual - expected).abs());
                assert!((p.volume_m3() / (0.016 * 0.016 * 0.001) - 1.0).abs() < 2e-12);
            }
            assert!(
                errors[1] < 0.3 * errors[0],
                "spatial refinement: {errors:?}"
            );
            assert!(
                errors[2] < 0.35 * errors[1],
                "spatial refinement: {errors:?}"
            );
            assert!(errors[2] < 2e-4, "analytic error: {errors:?}");
        }
    }

    #[test]
    fn viscosity_scales_flow_clock_and_temperature_controls_viscosity() {
        let c = config(16);
        let n = c.nx * c.ny;
        let h = wave(&c, 0.05);
        let mut a = make(c.clone(), h.clone(), vec![180.0; n], 2.0);
        let mut b = make(c.clone(), h.clone(), vec![180.0; n], 4.0);
        a.advance_to(0.1, 0.001, 180.0, 180.0).unwrap();
        b.advance_to(0.2, 0.002, 180.0, 180.0).unwrap();
        for (ha, hb) in a.heights.iter().zip(&b.heights) {
            assert!((ha - hb).abs() < 1e-14);
        }
        let v = Viscosity {
            d1_pa_s: 20.0,
            d2_c: 60.0,
            a1: 4.0,
            a2_k: 80.0,
        };
        let mut cold = Patch::new(
            c.clone(),
            Material::constant(1800.0, 0.18),
            v,
            h.clone(),
            vec![50.0; n],
        )
        .unwrap();
        let mut hot = Patch::new(
            c,
            Material::constant(1800.0, 0.18),
            v,
            h.clone(),
            vec![180.0; n],
        )
        .unwrap();
        cold.advance_to(0.1, 0.001, 50.0, 50.0).unwrap();
        hot.advance_to(0.1, 0.001, 180.0, 180.0).unwrap();
        assert_eq!(cold.heights, h);
        assert!(amplitude(&hot).abs() < amplitude(&cold).abs());
    }

    #[test]
    fn uniform_temperature_survives_actual_advection_exactly() {
        let c = config(16);
        let n = c.nx * c.ny;
        let h = wave(&c, 0.1);
        let mut p = make(c, h.clone(), vec![183.125; n], 2.0);
        let volume = p.volume_m3();
        let energy = p.thermal_energy_j();
        p.advance_to(0.2, 0.001, 183.125, 183.125).unwrap();
        assert_ne!(p.heights, h);
        assert_eq!(p.temperatures, vec![183.125; n]);
        assert!((p.volume_m3() - volume).abs() < volume * 1e-13);
        assert!((p.thermal_energy_j() - energy).abs() < energy.abs() * 1e-13);
        assert_eq!(p.boundary_heat_j(), 0.0);
    }

    #[test]
    fn unequal_temperature_shared_advection_and_conduction_conserve_enthalpy() {
        let c = config(16);
        let h = wave(&c, 0.1);
        let t: Vec<_> = (0..h.len())
            .map(|i| if i % c.nx < c.nx / 2 { 140.0 } else { 210.0 })
            .collect();
        let mut p = make(c, h.clone(), t.clone(), 2.0);
        let volume = p.volume_m3();
        let energy = p.thermal_energy_j();
        p.advance_to(0.2, 0.002, 140.0, 210.0).unwrap();
        assert_ne!(p.heights, h);
        assert_ne!(p.temperatures, t);
        assert!(p.temperatures.iter().all(|t| (140.0..=210.0).contains(t)));
        assert!((p.volume_m3() - volume).abs() < volume * 1e-13);
        assert!((p.thermal_energy_j() - energy).abs() < energy.abs() * 2e-13);
        assert_eq!(p.boundary_heat_j(), 0.0);
    }

    #[test]
    fn zero_forcing_is_stationary_and_flow_off_is_a_negative_control() {
        let mut c = config(16);
        let h = wave(&c, 0.1);
        let n = h.len();
        c.gravity_m_s2 = 0.0;
        let mut p = make(c.clone(), h.clone(), vec![180.0; n], 2.0);
        p.advance_to(1.0, 1.0, 180.0, 180.0).unwrap();
        assert_eq!(p.heights, h);
        c.gravity_m_s2 = 9.81;
        c.flow_enabled = false;
        let mut off = make(c, h.clone(), vec![180.0; n], 2.0);
        off.advance_to(1.0, 1.0, 180.0, 180.0).unwrap();
        assert_eq!(off.heights, h);
        assert_eq!(off.temperatures, vec![180.0; n]);
    }

    #[test]
    fn changed_material_geometry_changes_subsequent_bed_heat_transfer() {
        let c = config(16);
        let h = wave(&c, 0.2);
        let n = h.len();
        let mut flowed = make(c.clone(), h.clone(), vec![180.0; n], 0.1);
        flowed.advance_to(1.0, 0.001, 180.0, 180.0).unwrap();
        flowed.config.flow_enabled = false;
        flowed.config.bed_contact_w_m2_k = 250.0;
        let mut original = make(c, h, vec![180.0; n], 0.1);
        original.config.flow_enabled = false;
        original.config.bed_contact_w_m2_k = 250.0;
        assert!((flowed.bed_conductance_w_k() - original.bed_conductance_w_k()).abs() > 1e-6);
        let initial = flowed.thermal_energy_j();
        flowed.advance_to(1.1, 0.0001, 220.0, 180.0).unwrap();
        original.advance_to(0.1, 0.0001, 220.0, 180.0).unwrap();
        assert!((flowed.boundary_heat_j() - original.boundary_heat_j()).abs() > 1e-6);
        assert!((flowed.thermal_energy_j() - initial - flowed.boundary_heat_j()).abs() < 1e-10);
    }

    #[test]
    fn thermal_boundaries_balance_energy_with_variable_heat_capacity() {
        let mut c = config(16);
        c.bed_contact_w_m2_k = 250.0;
        c.convection_w_m2_k = 8.0;
        c.emissivity = 0.92;
        let h = wave(&c, 0.1);
        let n = h.len();
        let material = Material::new(60.0, 1200.0, 2.0, 1700.0, 1.0, 0.15, 0.2, 6.0);
        let mut p = Patch::new(c, material, viscosity(2.0), h, vec![55.0; n]).unwrap();
        let initial = p.thermal_energy_j();
        p.advance_to(5.0, 0.02, 220.0, 25.0).unwrap();
        assert!(p.temperatures.iter().all(|t| *t > 60.0 && *t < 220.0));
        assert!(p.boundary_heat_j() > 0.0);
        assert!((p.thermal_energy_j() - initial - p.boundary_heat_j()).abs() < 1e-10);
    }

    #[test]
    fn bed_reheating_drives_wlf_flow_and_geometry_changes_ongoing_heat_transfer() {
        let mut c = config(16);
        c.bed_contact_w_m2_k = 250.0;
        let h = wave(&c, 0.2);
        let n = h.len();
        let v = Viscosity {
            d1_pa_s: 20.0,
            d2_c: 60.0,
            a1: 4.0,
            a2_k: 80.0,
        };
        let material = Material::new(60.0, 1200.0, 2.0, 1700.0, 1.0, 0.15, 0.2, 6.0);
        let mut coupled =
            Patch::new(c.clone(), material.clone(), v, h.clone(), vec![50.0; n]).unwrap();
        let mut no_reheat = coupled.clone();
        c.flow_enabled = false;
        let mut fixed = Patch::new(c, material, v, h.clone(), vec![50.0; n]).unwrap();
        let volume = coupled.volume_m3();
        let energy = coupled.thermal_energy_j();
        coupled.advance_to(20.0, 0.02, 220.0, 50.0).unwrap();
        fixed.advance_to(20.0, 0.02, 220.0, 50.0).unwrap();
        no_reheat.advance_to(20.0, 0.02, 50.0, 50.0).unwrap();
        assert_eq!(fixed.heights, h);
        assert_eq!(no_reheat.heights, h);
        assert_eq!(no_reheat.temperatures, vec![50.0; n]);
        assert!(coupled.temperatures.iter().all(|t| *t > 60.0 && *t < 220.0));
        assert!(amplitude(&coupled).abs() < 0.5 * amplitude(&fixed).abs());
        assert!((coupled.bed_conductance_w_k() - fixed.bed_conductance_w_k()).abs() > 1e-5);
        assert!((coupled.boundary_heat_j() - fixed.boundary_heat_j()).abs() > 1e-4);
        assert!((coupled.volume_m3() - volume).abs() < volume * 2e-13);
        assert!((coupled.thermal_energy_j() - energy - coupled.boundary_heat_j()).abs() < 1e-9);
    }

    #[test]
    fn stability_substeps_large_requested_step_and_matches_refinement() {
        let mut c = config(16);
        c.surface_tension_n_m = 0.03;
        c.bed_contact_w_m2_k = 500.0;
        let h = wave(&c, 0.05);
        let n = h.len();
        let mut a = make(c.clone(), h.clone(), vec![180.0; n], 0.1);
        let mut b = make(c, h, vec![180.0; n], 0.1);
        a.advance_to(0.02, 10.0, 210.0, 25.0).unwrap();
        b.advance_to(0.02, 0.00001, 210.0, 25.0).unwrap();
        assert!(a.steps() > 1);
        for (ha, hb) in a.heights.iter().zip(&b.heights) {
            assert!((ha - hb).abs() < 1e-6);
        }
        for (ta, tb) in a.temperatures.iter().zip(&b.temperatures) {
            assert!((ta - tb).abs() < 0.01);
        }
    }

    #[test]
    fn invalid_inputs_and_unrepresentable_time_fail_explicitly() {
        let c = config(16);
        let n = c.nx * c.ny;
        let h = wave(&c, 0.1);
        let new = |c: Config, h: Vec<f64>, t: Vec<f64>| {
            Patch::new(c, Material::constant(1800.0, 0.18), viscosity(2.0), h, t)
        };
        let mut bad = c.clone();
        bad.dx_m = f64::NAN;
        assert!(new(bad, h.clone(), vec![180.0; n]).is_err());
        let mut dry = h.clone();
        dry[0] = 0.0;
        assert!(new(c.clone(), dry, vec![180.0; n]).is_err());
        assert!(new(c.clone(), vec![0.002; n], vec![180.0; n]).is_err());
        assert!(new(c.clone(), h[..n - 1].to_vec(), vec![180.0; n]).is_err());
        assert!(new(c.clone(), h.clone(), vec![f64::INFINITY; n]).is_err());
        let mut p = new(c, h, vec![180.0; n]).unwrap();
        assert!(p.advance_to(-1.0, 1.0, 180.0, 25.0).is_err());
        assert!(p.advance_to(1.0, 0.0, 180.0, 25.0).is_err());
        assert!(p.advance_to(1.0, 1.0, -273.15, 25.0).is_err());
        // An impossible maximum-step budget rejects without running a million
        // substeps. Separately test the clock's representability guard.
        p.time = 1.0;
        let before = p.clone();
        assert!(
            p.advance_to(2.0, f64::MIN_POSITIVE, 180.0, 25.0)
                .unwrap_err()
                .contains("million")
        );
        assert!(
            p.advance_to(1.0 + f64::EPSILON, f64::EPSILON / 4.0, 180.0, 25.0)
                .unwrap_err()
                .contains("representable")
        );
        assert_eq!(p.time, before.time);
        assert_eq!(p.steps, before.steps);
        assert_eq!(p.heights, before.heights);
        assert_eq!(p.temperatures, before.temperatures);
    }
}
