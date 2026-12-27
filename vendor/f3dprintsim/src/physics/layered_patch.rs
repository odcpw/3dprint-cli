//! Conservative thin-layer flow with resolved vertical temperature.
//!
//! Equal-volume sigma layers move with the local free surface. Horizontal
//! no-slip/shear-free lubrication velocities are integrated through the actual
//! piecewise-constant depth viscosity. Relative sigma-face transport restores
//! equal layer volumes and advects enthalpy without instantaneous mixing.
//! Lateral Fourier exchange uses actual vertical overlap; vertical conduction
//! and bed/top boundaries use the implicit enthalpy heat-column solver.
//! Vertical minmod reconstruction evaluates lateral temperatures at common
//! physical height. Conservative shared-face heat-flux budgets use the range
//! of that physical reconstructed field, not its cell-mean sample extrema.
//! A boundary cell mean may legitimately pass a previous cell-mean extremum
//! while remaining inside its reconstructed physical temperature range. No
//! cell state is clipped.
//!
//! Transport/lateral heat followed by vertical heat is first-order operator
//! splitting. Timestep refinement is required independently of vertical/grid
//! refinement. This remains an already-wetted, shallow, low-inertia model, not
//! three-dimensional free-surface flow, solid creep, or a melting-front model.
//! Mechanical work is not added as thermal energy. All geometry uses SI.
//! Lateral boundaries may be periodic or reflective/sealed: the latter imposes
//! zero normal height gradient, zero material flux and zero conductive heat
//! flux. It approximates an isolated cut through wetted material, not a dry
//! contact line, exposed sidewall, or the omitted surrounding material.

use super::{
    heat_column::{self, Boundary},
    material::Material,
    material_patch::{self, Config},
    rheology::Viscosity,
};

const MAX_CELLS: usize = 1_048_576;
const MAX_SUBSTEPS: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateralBoundary {
    Periodic,
    /// Reflective height, sealed material and insulated lateral heat boundary.
    Closed,
}

#[derive(Clone, Debug)]
pub struct LayeredPatch {
    config: Config,
    lateral_boundary: LateralBoundary,
    nz: usize,
    material: Material,
    viscosity: Viscosity,
    heights: Vec<f64>,
    // Column-major, bottom-to-top in every column.
    layers: Vec<f64>,
    means: Vec<f64>,
    surfaces: Vec<f64>,
    bottoms: Vec<f64>,
    time: f64,
    bed_heat: f64,
    convection_heat: f64,
    radiation_heat: f64,
    steps: u64,
    limited_faces: u64,
    min_limiter: f64,
    curtailed_heat: f64,
}

struct Rates {
    flow_x: Vec<f64>,
    flow_y: Vec<f64>,
    // Positive upwards relative to sigma faces; last (top) face is zero.
    flow_z: Vec<f64>,
    column_net_in: Vec<f64>,
    lateral_faces: Vec<HeatFace>,
    stable_dt: f64,
}

struct HeatFace {
    a: usize,
    b: usize,
    power_into_a: f64,
}

impl LayeredPatch {
    pub fn new(
        config: Config,
        nz: usize,
        material: Material,
        viscosity: Viscosity,
        heights: Vec<f64>,
        temperatures: Vec<f64>,
    ) -> Result<Self, String> {
        Self::new_with_boundary(
            config,
            nz,
            material,
            viscosity,
            heights,
            temperatures,
            LateralBoundary::Periodic,
            0.0,
        )
    }

    /// Transfer an already-deposited, fully wetted state at its existing clock.
    /// The supplied temperatures are cell enthalpy-equivalent temperatures;
    /// changing the initial clock does not age or otherwise evolve the state.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_boundary(
        config: Config,
        nz: usize,
        material: Material,
        viscosity: Viscosity,
        heights: Vec<f64>,
        temperatures: Vec<f64>,
        lateral_boundary: LateralBoundary,
        initial_time_s: f64,
    ) -> Result<Self, String> {
        material_patch::validate_config(&config)?;
        if !initial_time_s.is_finite() || initial_time_s < 0.0 {
            return Err("initial layered patch time must be finite and nonnegative".into());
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
        let n = config
            .nx
            .checked_mul(config.ny)
            .ok_or("patch dimensions overflow")?;
        let count = n
            .checked_mul(nz)
            .ok_or("layered patch dimensions overflow")?;
        if nz == 0 || nz > 256 || count > MAX_CELLS || heights.len() != n {
            return Err("layered patch needs 1..256 vertical cells, matching heights, and <=1048576 total cells".into());
        }
        let layers = if temperatures.len() == n {
            temperatures
                .into_iter()
                .flat_map(|t| std::iter::repeat_n(t, nz))
                .collect()
        } else if temperatures.len() == count {
            temperatures
        } else {
            return Err("temperatures must contain nXY or nXY*nz entries".into());
        };
        for &t in &layers {
            validate_temperature(&material, &viscosity, t)?;
        }
        let means: Vec<_> = layers
            .chunks(nz)
            .map(|t| enthalpy_mean(&material, t))
            .collect();
        for &t in &means {
            validate_temperature(&material, &viscosity, t)?;
        }
        let surfaces = layers.chunks(nz).map(|t| t[nz - 1]).collect();
        let bottoms = layers.chunks(nz).map(|t| t[0]).collect();
        let patch = Self {
            config,
            lateral_boundary,
            nz,
            material,
            viscosity,
            heights,
            layers,
            means,
            surfaces,
            bottoms,
            time: initial_time_s,
            bed_heat: 0.0,
            convection_heat: 0.0,
            radiation_heat: 0.0,
            steps: 0,
            limited_faces: 0,
            min_limiter: 1.0,
            curtailed_heat: 0.0,
        };
        patch.validate_state(&patch.heights, &patch.layers)?;
        Ok(patch)
    }

    pub fn time_s(&self) -> f64 {
        self.time
    }
    pub fn heights_m(&self) -> &[f64] {
        &self.heights
    }
    /// Enthalpy-equivalent column mean; not the top surface temperature.
    pub fn temperatures_c(&self) -> &[f64] {
        &self.means
    }
    /// Column-major bottom-to-top cell temperatures.
    pub fn layer_temperatures_c(&self) -> &[f64] {
        &self.layers
    }
    pub fn vertical_cells(&self) -> usize {
        self.nz
    }
    /// Initial adjacent-cell temperatures until a boundary is first applied;
    /// thereafter the most recent heat-column boundary surface solution.
    pub fn surface_temperatures_c(&self) -> &[f64] {
        &self.surfaces
    }
    pub fn bottom_surface_temperatures_c(&self) -> &[f64] {
        &self.bottoms
    }
    pub fn volume_m3(&self) -> f64 {
        self.heights.iter().sum::<f64>() * self.area()
    }
    pub fn thermal_energy_j(&self) -> f64 {
        self.heights
            .iter()
            .enumerate()
            .map(|(i, &h)| {
                self.config.density_kg_m3 * self.area() * h / self.nz as f64
                    * self.layers[i * self.nz..(i + 1) * self.nz]
                        .iter()
                        .map(|t| self.material.enthalpy(*t))
                        .sum::<f64>()
            })
            .sum()
    }
    pub fn bed_heat_j(&self) -> f64 {
        self.bed_heat
    }
    pub fn convection_heat_j(&self) -> f64 {
        self.convection_heat
    }
    pub fn radiation_heat_j(&self) -> f64 {
        self.radiation_heat
    }
    pub fn boundary_heat_j(&self) -> f64 {
        self.bed_heat + self.convection_heat + self.radiation_heat
    }
    pub fn steps(&self) -> u64 {
        self.steps
    }
    pub fn lateral_limited_faces(&self) -> u64 {
        self.limited_faces
    }
    pub fn lateral_min_limiter(&self) -> f64 {
        self.min_limiter
    }
    /// Sum of absolute requested lateral face heat withheld by the conservative
    /// range limiter, counting each shared face once. This is not lost energy.
    pub fn lateral_curtailed_heat_j(&self) -> f64 {
        self.curtailed_heat
    }
    /// Integrated depth mobility, including the no-slip influence of every
    /// underlying viscosity layer, in m^3/(Pa s).
    pub fn mobility_m3_pa_s(&self) -> Vec<f64> {
        self.heights
            .iter()
            .enumerate()
            .map(|(i, &h)| {
                let inverse: Vec<_> = self.layers[i * self.nz..(i + 1) * self.nz]
                    .iter()
                    .map(|t| 1.0 / self.viscosity.eta0(*t))
                    .collect();
                depth_mobilities(h, &inverse).iter().sum()
            })
            .collect()
    }

    /// Each substep is transactional, including all implicit column solves.
    /// Previous successful substeps remain visible if a later substep fails.
    pub fn advance_to(
        &mut self,
        target: f64,
        maxdt: f64,
        bed_c: f64,
        ambient_c: f64,
        radiant_c: f64,
    ) -> Result<(), String> {
        if !target.is_finite() || target < self.time || !maxdt.is_finite() || maxdt <= 0.0 {
            return Err(
                "target must be finite and forward, maximum timestep finite and positive".into(),
            );
        }
        if (target - self.time) / maxdt > MAX_SUBSTEPS as f64 {
            return Err("requested timestep requires more than one million substeps".into());
        }
        for t in [bed_c, ambient_c, radiant_c] {
            validate_temperature(&self.material, &self.viscosity, t)?;
        }
        let boundary = Boundary {
            bed_c,
            ambient_c,
            radiant_c,
            bed_contact_w_m2_k: self.config.bed_contact_w_m2_k,
            convection_w_m2_k: self.config.convection_w_m2_k,
            emissivity: self.config.emissivity,
        };
        let first_step = self.steps;
        if target == self.time {
            let mut surfaces = Vec::with_capacity(self.heights.len());
            let mut bottoms = Vec::with_capacity(self.heights.len());
            for (i, &h) in self.heights.iter().enumerate() {
                let temperatures = heat_column::boundary_temperatures(
                    &self.material,
                    h,
                    &self.layers[i * self.nz..(i + 1) * self.nz],
                    &boundary,
                )?;
                surfaces.push(temperatures.top_c);
                bottoms.push(temperatures.bottom_c);
            }
            self.surfaces = surfaces;
            self.bottoms = bottoms;
        }
        while self.time < target {
            if self.steps - first_step >= MAX_SUBSTEPS {
                return Err("layered patch exceeded one million stable substeps".into());
            }
            let rates = self.rates()?;
            let remaining = target - self.time;
            let dt = remaining.min(maxdt).min(rates.stable_dt);
            if !dt.is_finite() || dt <= 0.0 || self.time + dt <= self.time {
                return Err(
                    "layered patch stable timestep cannot make representable progress".into(),
                );
            }
            self.step(dt, &rates, &boundary)?;
            self.time = if dt == remaining {
                target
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
            match self.lateral_boundary {
                LateralBoundary::Periodic => i + 1 - self.config.nx,
                LateralBoundary::Closed => i,
            }
        } else {
            i + 1
        }
    }
    fn up(&self, i: usize) -> usize {
        if i + self.config.nx >= self.heights.len() {
            match self.lateral_boundary {
                LateralBoundary::Periodic => i + self.config.nx - self.heights.len(),
                LateralBoundary::Closed => i,
            }
        } else {
            i + self.config.nx
        }
    }
    fn left(&self, i: usize) -> usize {
        if i % self.config.nx == 0 {
            match self.lateral_boundary {
                LateralBoundary::Periodic => i + self.config.nx - 1,
                LateralBoundary::Closed => i,
            }
        } else {
            i - 1
        }
    }
    fn down(&self, i: usize) -> usize {
        if i < self.config.nx {
            match self.lateral_boundary {
                LateralBoundary::Periodic => i + self.heights.len() - self.config.nx,
                LateralBoundary::Closed => i,
            }
        } else {
            i - self.config.nx
        }
    }

    fn validate_state(&self, heights: &[f64], layers: &[f64]) -> Result<(), String> {
        let c = &self.config;
        let maxh = 0.1 * (c.nx as f64 * c.dx_m).min(c.ny as f64 * c.dy_m);
        for (i, &h) in heights.iter().enumerate() {
            if !h.is_finite() || h <= 0.0 || h > maxh {
                return Err("layered patch left the strictly positive shallow-depth domain".into());
            }
            if (heights[self.right(i)] - h).abs() > 0.25 * c.dx_m
                || (heights[self.up(i)] - h).abs() > 0.25 * c.dy_m
            {
                return Err("layered patch slope exceeds the 0.25 shallow-layer domain".into());
            }
        }
        for &t in layers {
            validate_temperature(&self.material, &self.viscosity, t)?;
        }
        Ok(())
    }

    fn temperature_at_z(&self, column: usize, layer: usize, z: f64) -> f64 {
        let t = &self.layers[column * self.nz..(column + 1) * self.nz];
        if self.nz == 1 {
            return t[0];
        }
        let dz = self.heights[column] / self.nz as f64;
        let slope = if layer == 0 {
            if self.nz == 2 {
                (t[1] - t[0]) / dz
            } else {
                minmod((t[1] - t[0]) / dz, (t[2] - t[1]) / dz)
            }
        } else if layer + 1 == self.nz {
            if self.nz == 2 {
                (t[1] - t[0]) / dz
            } else {
                minmod(
                    (t[layer] - t[layer - 1]) / dz,
                    (t[layer - 1] - t[layer - 2]) / dz,
                )
            }
        } else {
            minmod(
                (t[layer] - t[layer - 1]) / dz,
                (t[layer + 1] - t[layer]) / dz,
            )
        };
        t[layer] + slope * (z - (layer as f64 + 0.5) * dz)
    }

    fn lateral_temperature_bounds(&self) -> (f64, f64) {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        // Extrema of each piecewise-linear reconstruction occur at its
        // endpoints. At bed/top this includes legitimate half-cell
        // extrapolation beyond the extrema of the cell-centre samples.
        // These are the same functions supplying the common-z face fluxes.
        for (i, &h) in self.heights.iter().enumerate() {
            for l in 0..self.nz {
                for z in [
                    h * l as f64 / self.nz as f64,
                    h * (l + 1) as f64 / self.nz as f64,
                ] {
                    let t = self.temperature_at_z(i, l, z);
                    low = low.min(t);
                    high = high.max(t);
                }
            }
        }
        (low, high)
    }

    fn apply_lateral_heat(
        &self,
        dt: f64,
        rates: &Rates,
        heights: &[f64],
        temperatures: &mut [f64],
    ) -> Result<(u64, f64, f64), String> {
        let count = self.layers.len();
        let mut incoming = vec![0.0; count];
        let mut outgoing = vec![0.0; count];
        for face in &rates.lateral_faces {
            let (donor, receiver) = if face.power_into_a >= 0.0 {
                (face.b, face.a)
            } else {
                (face.a, face.b)
            };
            incoming[receiver] += face.power_into_a.abs();
            outgoing[donor] += face.power_into_a.abs();
        }
        let (low, high) = self.lateral_temperature_bounds();
        let mut in_limit = vec![1.0; count];
        let mut out_limit = vec![1.0; count];
        for a in 0..count {
            let mass =
                self.config.density_kg_m3 * self.area() * heights[a / self.nz] / self.nz as f64;
            // Limit shared fluxes, never the resulting cell temperature. Tiny
            // negative headroom from inversion roundoff admits zero flux.
            if incoming[a] > 0.0 {
                let budget = mass
                    * self
                        .material
                        .enthalpy_change(temperatures[a], high)
                        .max(0.0);
                in_limit[a] = (budget / (dt * incoming[a])).min(1.0);
            }
            if outgoing[a] > 0.0 {
                let budget = mass * self.material.enthalpy_change(low, temperatures[a]).max(0.0);
                out_limit[a] = (budget / (dt * outgoing[a])).min(1.0);
            }
        }
        let mut energy = vec![0.0; count];
        let mut limited_faces = 0;
        let mut min_limiter: f64 = 1.0;
        let mut curtailed_heat = 0.0;
        for face in &rates.lateral_faces {
            let (donor, receiver) = if face.power_into_a >= 0.0 {
                (face.b, face.a)
            } else {
                (face.a, face.b)
            };
            let limiter = out_limit[donor].min(in_limit[receiver]);
            if limiter < 1.0 && face.power_into_a != 0.0 {
                limited_faces += 1;
                min_limiter = min_limiter.min(limiter);
            }
            let heat = dt * face.power_into_a * limiter;
            curtailed_heat += dt * face.power_into_a.abs() * (1.0 - limiter);
            energy[face.a] += heat;
            energy[face.b] -= heat;
        }
        for a in 0..count {
            if energy[a] != 0.0 {
                let mass =
                    self.config.density_kg_m3 * self.area() * heights[a / self.nz] / self.nz as f64;
                temperatures[a] = self.material.temperature_of_enthalpy(
                    self.material.enthalpy(temperatures[a]) + energy[a] / mass,
                );
                validate_temperature(&self.material, &self.viscosity, temperatures[a])?;
            }
        }
        Ok((limited_faces, min_limiter, curtailed_heat))
    }

    fn rates(&self) -> Result<Rates, String> {
        let c = &self.config;
        let n = self.heights.len();
        let count = n * self.nz;
        let area = self.area();
        let mut rates = Rates {
            flow_x: vec![0.0; count],
            flow_y: vec![0.0; count],
            flow_z: vec![0.0; count],
            column_net_in: vec![0.0; n],
            lateral_faces: Vec::with_capacity(4 * count),
            stable_dt: f64::INFINITY,
        };
        let mut mobility = vec![0.0; count];
        let mut pressure = vec![0.0; n];
        let mut net_in = vec![0.0; count];
        let mut outgoing = vec![0.0; count];
        let mut heat_g = vec![0.0; count];
        let mut max_mobility: f64 = 0.0;
        if c.flow_enabled {
            for i in 0..n {
                let h = self.heights[i];
                let lap = (self.heights[self.right(i)] - 2.0 * h + self.heights[self.left(i)])
                    / c.dx_m.powi(2)
                    + (self.heights[self.up(i)] - 2.0 * h + self.heights[self.down(i)])
                        / c.dy_m.powi(2);
                pressure[i] = c.density_kg_m3 * c.gravity_m_s2 * h - c.surface_tension_n_m * lap;
                let inverse: Vec<_> = self.layers[i * self.nz..(i + 1) * self.nz]
                    .iter()
                    .map(|t| 1.0 / self.viscosity.eta0(*t))
                    .collect();
                let m = depth_mobilities(h, &inverse);
                max_mobility = max_mobility.max(m.iter().sum());
                mobility[i * self.nz..(i + 1) * self.nz].copy_from_slice(&m);
            }
        }
        for i in 0..n {
            for (axis, j, distance, width) in [
                (0, self.right(i), c.dx_m, c.dy_m),
                (1, self.up(i), c.dy_m, c.dx_m),
            ] {
                if j == i {
                    continue;
                }
                for l in 0..self.nz {
                    let a = i * self.nz + l;
                    let b = j * self.nz + l;
                    let flow = -0.5 * (mobility[a] + mobility[b]) * (pressure[j] - pressure[i])
                        / distance
                        * width;
                    if !flow.is_finite() {
                        return Err("nonfinite horizontal layer flux".into());
                    }
                    if axis == 0 {
                        rates.flow_x[a] = flow;
                    } else {
                        rates.flow_y[a] = flow;
                    }
                    net_in[a] -= flow;
                    net_in[b] += flow;
                    outgoing[if flow >= 0.0 { a } else { b }] += flow.abs();
                }
                // Different surface heights produce different physical sigma
                // intervals; exchange only across their geometric overlap.
                let (mut la, mut lb) = (0, 0);
                while la < self.nz && lb < self.nz {
                    let a = i * self.nz + la;
                    let b = j * self.nz + lb;
                    let za0 = self.heights[i] * la as f64 / self.nz as f64;
                    let za1 = self.heights[i] * (la + 1) as f64 / self.nz as f64;
                    let zb0 = self.heights[j] * lb as f64 / self.nz as f64;
                    let zb1 = self.heights[j] * (lb + 1) as f64 / self.nz as f64;
                    let overlap = za1.min(zb1) - za0.max(zb0);
                    if overlap > 0.0 {
                        let ka = self.material.conductivity(self.layers[a]);
                        let kb = self.material.conductivity(self.layers[b]);
                        let g = overlap * width / (distance / (2.0 * ka) + distance / (2.0 * kb));
                        let z = 0.5 * (za1.min(zb1) + za0.max(zb0));
                        let power =
                            g * (self.temperature_at_z(j, lb, z) - self.temperature_at_z(i, la, z));
                        if !power.is_finite() {
                            return Err("nonfinite reconstructed lateral heat flux".into());
                        }
                        rates.lateral_faces.push(HeatFace {
                            a,
                            b,
                            power_into_a: power,
                        });
                        heat_g[a] += g;
                        heat_g[b] += g;
                    }
                    if za1 <= zb1 {
                        la += 1;
                    } else {
                        lb += 1;
                    }
                }
            }
        }
        for i in 0..n {
            let total: f64 = net_in[i * self.nz..(i + 1) * self.nz].iter().sum();
            rates.column_net_in[i] = total;
            let mean = total / self.nz as f64;
            let mut upwards = 0.0;
            for l in 0..self.nz - 1 {
                let a = i * self.nz + l;
                upwards += net_in[a] - mean;
                rates.flow_z[a] = upwards;
                outgoing[if upwards >= 0.0 { a } else { a + 1 }] += upwards.abs();
            }
        }
        let spectral = 4.0 / c.dx_m.powi(2) + 4.0 / c.dy_m.powi(2);
        let mechanical = max_mobility
            * (c.density_kg_m3 * c.gravity_m_s2 * spectral
                + c.surface_tension_n_m * spectral.powi(2));
        if mechanical > 0.0 {
            rates.stable_dt = rates.stable_dt.min(0.2 / mechanical);
        }
        let min_t = self.layers.iter().copied().fold(f64::INFINITY, f64::min);
        let max_t = self
            .layers
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let cp = self.material.minimum_cp_between(min_t, max_t);
        if !cp.is_finite() || cp <= 0.0 {
            return Err("nonpositive layer heat capacity".into());
        }
        for a in 0..count {
            let volume = area * self.heights[a / self.nz] / self.nz as f64;
            if outgoing[a] > 0.0 {
                rates.stable_dt = rates.stable_dt.min(0.2 * volume / outgoing[a]);
            }
            if heat_g[a] > 0.0 {
                rates.stable_dt = rates
                    .stable_dt
                    .min(0.2 * c.density_kg_m3 * volume * cp / heat_g[a]);
            }
        }
        if rates
            .flow_z
            .iter()
            .chain(&rates.column_net_in)
            .any(|v| !v.is_finite())
            || rates.stable_dt.is_nan()
        {
            return Err("nonfinite layered transport/stability calculation".into());
        }
        Ok(rates)
    }

    fn step(&mut self, dt: f64, rates: &Rates, boundary: &Boundary) -> Result<(), String> {
        let n = self.heights.len();
        let area = self.area();
        let rho = self.config.density_kg_m3;
        let mut relative = vec![0.0; self.layers.len()];
        // Each shared transfer is applied once. Outgoing enthalpy cancels the
        // donor's mass change; incoming enthalpy differences update the receiver.
        let mut transfer = |a: usize, b: usize, flow: f64| {
            let (donor, receiver) = if flow >= 0.0 { (a, b) } else { (b, a) };
            relative[receiver] += rho
                * dt
                * flow.abs()
                * self
                    .material
                    .enthalpy_change(self.layers[receiver], self.layers[donor]);
        };
        for i in 0..n {
            for l in 0..self.nz {
                let a = i * self.nz + l;
                transfer(a, self.right(i) * self.nz + l, rates.flow_x[a]);
                transfer(a, self.up(i) * self.nz + l, rates.flow_y[a]);
                if l + 1 < self.nz {
                    transfer(a, a + 1, rates.flow_z[a]);
                }
            }
        }
        let mut heights = Vec::with_capacity(n);
        let mut transported = Vec::with_capacity(self.layers.len());
        for i in 0..n {
            let delta = dt * rates.column_net_in[i];
            let h = if delta == 0.0 {
                self.heights[i]
            } else {
                (self.heights[i] * area + delta) / area
            };
            if !h.is_finite() || h <= 0.0 {
                return Err("transport emptied a wetted layer column".into());
            }
            heights.push(h);
            let mass = rho * area * h / self.nz as f64;
            for l in 0..self.nz {
                let a = i * self.nz + l;
                transported.push(if relative[a] == 0.0 {
                    self.layers[a]
                } else {
                    self.material.temperature_of_enthalpy(
                        self.material.enthalpy(self.layers[a]) + relative[a] / mass,
                    )
                });
            }
        }
        self.validate_state(&heights, &transported)?;
        let (limited_faces, min_limiter, curtailed_heat) =
            self.apply_lateral_heat(dt, rates, &heights, &mut transported)?;
        let mut layers = Vec::with_capacity(self.layers.len());
        let mut surfaces = Vec::with_capacity(n);
        let mut bottoms = Vec::with_capacity(n);
        let (mut bed, mut convection, mut radiation) = (0.0, 0.0, 0.0);
        for (i, &h) in heights.iter().enumerate() {
            let heat = heat_column::advance(
                &self.material,
                rho,
                h,
                &transported[i * self.nz..(i + 1) * self.nz],
                dt,
                boundary,
            )?;
            if heat.temperatures_c.len() != self.nz {
                return Err("heat-column returned inconsistent vertical size".into());
            }
            layers.extend(heat.temperatures_c);
            bed += heat.bed_heat_j_m2 * area;
            convection += heat.convection_heat_j_m2 * area;
            radiation += heat.radiation_heat_j_m2 * area;
            surfaces.push(heat.surface_c);
            bottoms.push(heat.bottom_surface_c);
        }
        self.validate_state(&heights, &layers)?;
        let means: Vec<_> = layers
            .chunks(self.nz)
            .map(|t| enthalpy_mean(&self.material, t))
            .collect();
        let ledgers = [
            self.bed_heat + bed,
            self.convection_heat + convection,
            self.radiation_heat + radiation,
        ];
        if ledgers
            .iter()
            .chain(&surfaces)
            .chain(&bottoms)
            .chain(&means)
            .any(|v| !v.is_finite())
        {
            return Err("nonfinite layered heat ledger or surface temperature".into());
        }
        let limited_faces = self
            .limited_faces
            .checked_add(limited_faces)
            .ok_or("lateral limiter counter overflow")?;
        let curtailed_heat = self.curtailed_heat + curtailed_heat;
        if !curtailed_heat.is_finite() {
            return Err("lateral limiter heat diagnostic overflow".into());
        }
        self.heights = heights;
        self.layers = layers;
        self.means = means;
        self.surfaces = surfaces;
        self.bottoms = bottoms;
        self.bed_heat = ledgers[0];
        self.convection_heat = ledgers[1];
        self.radiation_heat = ledgers[2];
        self.limited_faces = limited_faces;
        self.min_limiter = self.min_limiter.min(min_limiter);
        self.curtailed_heat = curtailed_heat;
        Ok(())
    }
}

/// Exact integral for each layer of integral_0^z (h-s)/eta(s) ds.
fn depth_mobilities(h: f64, inverse_viscosities: &[f64]) -> Vec<f64> {
    let dz = h / inverse_viscosities.len() as f64;
    let mut prefix = 0.0;
    let mut result = Vec::with_capacity(inverse_viscosities.len());
    for (l, &inverse) in inverse_viscosities.iter().enumerate() {
        let remaining = h - l as f64 * dz;
        result.push(prefix * dz + inverse * (remaining * dz * dz / 2.0 - dz.powi(3) / 6.0));
        prefix += inverse * (remaining * dz - dz * dz / 2.0);
    }
    result
}

fn minmod(a: f64, b: f64) -> f64 {
    if a > 0.0 && b > 0.0 {
        a.min(b)
    } else if a < 0.0 && b < 0.0 {
        a.max(b)
    } else {
        0.0
    }
}

fn enthalpy_mean(material: &Material, temperatures: &[f64]) -> f64 {
    if temperatures.iter().all(|t| *t == temperatures[0]) {
        return temperatures[0];
    }
    let reference = temperatures[0];
    let delta = temperatures
        .iter()
        .map(|t| material.enthalpy_change(reference, *t))
        .sum::<f64>()
        / temperatures.len() as f64;
    material.temperature_of_enthalpy(material.enthalpy(reference) + delta)
}

fn validate_temperature(material: &Material, viscosity: &Viscosity, t: f64) -> Result<(), String> {
    if !t.is_finite()
        || !(-50.0..=500.0).contains(&t)
        || !material.cp(t).is_finite()
        || material.cp(t) <= 0.0
        || !material.conductivity(t).is_finite()
        || material.conductivity(t) <= 0.0
        || !material.enthalpy(t).is_finite()
        || viscosity.eta0(t).is_nan()
        || viscosity.eta0(t) <= 0.0
    {
        return Err(
            "invalid layered material temperature/properties outside finite -50..500 C domain"
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::material_patch::Patch;
    use std::f64::consts::TAU;

    fn config(nx: usize) -> Config {
        Config {
            nx,
            ny: 3,
            dx_m: 0.02 / nx as f64,
            dy_m: 0.005,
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
            a2_k: 80.0,
        }
    }
    fn wave(c: &Config, amp: f64) -> Vec<f64> {
        (0..c.nx * c.ny)
            .map(|i| 0.001 * (1.0 + amp * (TAU * (i % c.nx) as f64 / c.nx as f64).cos()))
            .collect()
    }
    fn patch(c: Config, nz: usize, h: Vec<f64>, t: Vec<f64>) -> LayeredPatch {
        LayeredPatch::new(
            c,
            nz,
            Material::constant(1800.0, 0.18),
            viscosity(2.0),
            h,
            t,
        )
        .unwrap()
    }
    fn amplitude(p: &LayeredPatch) -> f64 {
        2.0 / p.heights.len() as f64
            * p.heights
                .iter()
                .enumerate()
                .map(|(i, h)| h * (TAU * (i % p.config.nx) as f64 / p.config.nx as f64).cos())
                .sum::<f64>()
    }

    #[test]
    fn exact_depth_mobility_matches_uniform_and_two_layer_integrals() {
        let h = 0.001_f64;
        for nz in [1, 2, 8, 32] {
            let m = depth_mobilities(h, &vec![0.25; nz]);
            assert!((m.iter().sum::<f64>() / (h.powi(3) / (3.0 * 4.0)) - 1.0).abs() < 2e-14);
        }
        let m = depth_mobilities(h, &[0.25, 0.5]);
        assert!((m[0] - 5.0 * h.powi(3) / (48.0 * 4.0)).abs() < 1e-24);
        assert!((m[1] - (3.0 * h.powi(3) / (16.0 * 4.0) + h.powi(3) / (24.0 * 2.0))).abs() < 1e-24);
        let total = 7.0 * h.powi(3) / (24.0 * 4.0) + h.powi(3) / (24.0 * 2.0);
        assert!((m.iter().sum::<f64>() - total).abs() < 1e-24);
        assert!(depth_mobilities(h, &[0.5, 0.25]).iter().sum::<f64>() > total);
    }

    #[test]
    fn uniform_temperature_is_preserved_exactly_during_layered_advection() {
        let c = config(12);
        let h = wave(&c, 0.1);
        let n = h.len();
        let mut p = patch(c, 4, h.clone(), vec![183.125; n]);
        let v = p.volume_m3();
        let e = p.thermal_energy_j();
        p.advance_to(0.1, 0.001, 183.125, 183.125, 183.125).unwrap();
        assert_ne!(p.heights, h);
        assert_eq!(p.layers, vec![183.125; n * 4]);
        assert_eq!(p.means, vec![183.125; n]);
        assert!((p.volume_m3() - v).abs() < v * 2e-13);
        assert!((p.thermal_energy_j() - e).abs() < e.abs() * 2e-13);
        assert_eq!(p.boundary_heat_j(), 0.0);
    }

    #[test]
    fn stratified_transport_and_overlap_conduction_conserve_enthalpy() {
        let c = config(12);
        let h = wave(&c, 0.15);
        let t: Vec<_> = (0..h.len())
            .flat_map(|i| [120.0 + (i % 3) as f64 * 10.0, 160.0, 195.0, 210.0])
            .collect();
        let mut p = patch(c, 4, h.clone(), t.clone());
        let v = p.volume_m3();
        let e = p.thermal_energy_j();
        let rates = p.rates().unwrap();
        assert!(
            rates.flow_z.iter().any(|f| f.abs() > 1e-15),
            "sigma rebalance must carry real material"
        );
        p.advance_to(0.1, 0.001, 180.0, 180.0, 180.0).unwrap();
        assert_ne!(p.heights, h);
        assert_ne!(p.layers, t);
        assert!(p.layers.iter().all(|t| *t >= 120.0 && *t <= 210.0));
        assert!((p.volume_m3() - v).abs() < v * 2e-13);
        assert!((p.thermal_energy_j() - e).abs() < e.abs() * 2e-12);
        assert_eq!(p.boundary_heat_j(), 0.0);
        assert!(p.layers.chunks(4).any(|t| (t[3] - t[0]).abs() > 10.0));
    }

    #[test]
    fn common_physical_linear_temperature_has_no_horizontal_heat_flux() {
        let mut c = config(8);
        c.flow_enabled = false;
        let h = wave(&c, 0.2);
        let nz = 6;
        let t: Vec<_> = h
            .iter()
            .flat_map(|height| {
                (0..nz).map(move |l| 120.0 + 50_000.0 * height * (l as f64 + 0.5) / nz as f64)
            })
            .collect();
        let p = patch(c, nz, h.clone(), t.clone());
        let rates = p.rates().unwrap();
        assert!(
            rates.lateral_faces.iter().any(|f| f.a % nz != f.b % nz),
            "unequal-height layers must intersect across layer identities"
        );
        let absolute_power: f64 = rates
            .lateral_faces
            .iter()
            .map(|f| f.power_into_a.abs())
            .sum();
        assert!(
            absolute_power < 1e-12,
            "spurious horizontal power in T(z) null: {absolute_power}"
        );
        let mut next = t.clone();
        p.apply_lateral_heat(0.01, &rates, &h, &mut next).unwrap();
        for (before, after) in t.iter().zip(&next) {
            assert!((before - after).abs() < 1e-10);
        }
    }

    #[test]
    fn smooth_slab_lateral_heat_is_not_limited_by_boundary_cell_mean_extrema() {
        let mut c = config(12);
        c.flow_enabled = false;
        c.bed_contact_w_m2_k = 250.0;
        c.convection_w_m2_k = 8.0;
        let h = wave(&c, 0.05);
        let nz = 8;
        let (bed, air, k) = (220.0, 35.0, 0.18);
        // Exact steady vertical Robin slab for each local depth, sampled at
        // the sigma centres. At a shared physical z the taller slab is warmer,
        // although its top cell mean is colder than the shorter slab's mean.
        let t: Vec<_> = h
            .iter()
            .flat_map(|&depth| {
                let flux = (bed - air) / (1.0 / 250.0 + depth / k + 1.0 / 8.0);
                (0..nz).map(move |l| {
                    bed - flux * (1.0 / 250.0 + depth * (l as f64 + 0.5) / (nz as f64 * k))
                })
            })
            .collect();
        let mut p = patch(c, nz, h, t.clone());
        let cell_min = t.iter().copied().fold(f64::INFINITY, f64::min);
        let (physical_min, physical_max) = p.lateral_temperature_bounds();
        assert!(physical_min < cell_min);
        let energy = p.thermal_energy_j();
        let rates = p.rates().unwrap();
        let mut next = t;
        let (limited, minimum, curtailed) = p
            .apply_lateral_heat(0.05, &rates, &p.heights, &mut next)
            .unwrap();
        assert_eq!(
            limited, 0,
            "smooth physically admissible Fourier heat must be unmodified"
        );
        assert_eq!(minimum, 1.0);
        assert_eq!(curtailed, 0.0);
        assert!(
            next.iter().any(|t| *t < cell_min),
            "a boundary mean may cool below the previous mean minimum"
        );
        assert!(
            next.iter()
                .all(|t| *t >= physical_min && *t <= physical_max)
        );
        p.layers = next;
        assert!((p.thermal_energy_j() - energy).abs() < energy.abs() * 1e-13);
    }

    #[test]
    fn sharp_stratification_conduction_limits_shared_flux_conservatively_and_refines() {
        let mut c = config(8);
        c.flow_enabled = false;
        let h = wave(&c, 0.2);
        let nz = 6;
        let t: Vec<_> = (0..h.len())
            .flat_map(|i| (0..nz).map(move |l| if (i % 8 < 4) == (l < 3) { 100.0 } else { 220.0 }))
            .collect();
        let base = patch(c, nz, h, t);
        let initial = base.thermal_energy_j();
        let mut predictions = Vec::new();
        for step in [0.004, 0.002, 0.001] {
            let mut p = base.clone();
            p.advance_to(0.04, step, 180.0, 180.0, 180.0).unwrap();
            assert!(
                p.layers
                    .iter()
                    .all(|t| *t >= 100.0 - 1e-10 && *t <= 220.0 + 1e-10)
            );
            assert!((p.thermal_energy_j() - initial).abs() < initial.abs() * 2e-11);
            predictions.push(p.layers);
        }
        let difference =
            |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f64>();
        let coarse = difference(&predictions[0], &predictions[1]);
        let fine = difference(&predictions[1], &predictions[2]);
        assert!(
            fine < 0.7 * coarse,
            "split time refinement: coarse={coarse}, fine={fine}"
        );
    }

    #[test]
    fn exchanging_xy_axes_preserves_two_dimensional_flow_and_heat() {
        let c = config(8);
        let nz = 4;
        let h: Vec<_> = (0..c.nx * c.ny)
            .map(|i| {
                0.001
                    * (1.0
                        + 0.08 * (TAU * (i % c.nx) as f64 / c.nx as f64).cos()
                        + 0.04 * (TAU * (i / c.nx) as f64 / c.ny as f64).sin())
            })
            .collect();
        let t: Vec<_> = (0..h.len())
            .flat_map(|i| (0..nz).map(move |l| 150.0 + 10.0 * l as f64 + 2.0 * (i % 3) as f64))
            .collect();
        let mut transposed = c.clone();
        transposed.nx = c.ny;
        transposed.ny = c.nx;
        transposed.dx_m = c.dy_m;
        transposed.dy_m = c.dx_m;
        let mut ht = vec![0.0; h.len()];
        let mut tt = vec![0.0; t.len()];
        for y in 0..c.ny {
            for x in 0..c.nx {
                let old = y * c.nx + x;
                let new = x * c.ny + y;
                ht[new] = h[old];
                tt[new * nz..(new + 1) * nz].copy_from_slice(&t[old * nz..(old + 1) * nz]);
            }
        }
        let mut a = patch(c.clone(), nz, h.clone(), t);
        let mut b = patch(transposed, nz, ht, tt);
        let r = a.rates().unwrap();
        assert!(r.flow_x.iter().any(|f| f.abs() > 1e-15));
        assert!(r.flow_y.iter().any(|f| f.abs() > 1e-15));
        a.advance_to(0.05, 0.001, 180.0, 180.0, 180.0).unwrap();
        b.advance_to(0.05, 0.001, 180.0, 180.0, 180.0).unwrap();
        assert_ne!(a.heights, h);
        for y in 0..c.ny {
            for x in 0..c.nx {
                let old = y * c.nx + x;
                let new = x * c.ny + y;
                assert!((a.heights[old] - b.heights[new]).abs() < 1e-14);
                for l in 0..nz {
                    assert!((a.layers[old * nz + l] - b.layers[new * nz + l]).abs() < 1e-10);
                }
            }
        }
    }

    #[test]
    fn isothermal_leveling_matches_original_solver_and_analytic_decay() {
        let c = config(32);
        let h = wave(&c, 1e-4);
        let n = h.len();
        let mut old = Patch::new(
            c.clone(),
            Material::constant(1800.0, 0.18),
            viscosity(2.0),
            h.clone(),
            vec![180.0; n],
        )
        .unwrap();
        let mut p = patch(c.clone(), 6, h, vec![180.0; n]);
        let a0 = amplitude(&p);
        old.advance_to(0.1, 0.0005, 180.0, 180.0).unwrap();
        p.advance_to(0.1, 0.0005, 180.0, 180.0, 180.0).unwrap();
        for (a, b) in p.heights.iter().zip(old.heights_m()) {
            assert!((a - b).abs() < 1e-14);
        }
        let rate = c.density_kg_m3 * c.gravity_m_s2 * 0.001_f64.powi(3) / (3.0 * 2.0)
            * (TAU / 0.02).powi(2);
        assert!((amplitude(&p) / a0 - (-0.1 * rate).exp()).abs() < 1e-4);
    }

    #[test]
    fn zero_drive_keeps_geometry_but_vertical_profile_diffuses_without_instant_mixing() {
        let mut c = config(8);
        c.gravity_m_s2 = 0.0;
        let h = vec![0.001; c.nx * c.ny];
        let t: Vec<_> = h
            .iter()
            .flat_map(|_| [140.0, 160.0, 180.0, 200.0])
            .collect();
        let mut p = patch(c, 4, h.clone(), t.clone());
        let e = p.thermal_energy_j();
        p.advance_to(0.001, 0.001, 180.0, 180.0, 180.0).unwrap();
        assert_eq!(p.heights, h);
        assert_ne!(p.layers, t);
        assert!(p.layers.chunks(4).all(|t| t[3] - t[0] > 59.0));
        assert!((p.thermal_energy_j() - e).abs() < e.abs() * 2e-12);
    }

    #[test]
    fn reheating_changes_layer_viscosity_flow_and_subsequent_boundary_heat() {
        let mut c = config(8);
        c.bed_contact_w_m2_k = 250.0;
        let h = wave(&c, 0.2);
        let n = h.len();
        let v = Viscosity {
            d1_pa_s: 20.0,
            d2_c: 60.0,
            a1: 4.0,
            a2_k: 80.0,
        };
        let material = Material::constant(1800.0, 0.18);
        let mut hot =
            LayeredPatch::new(c.clone(), 4, material.clone(), v, h.clone(), vec![50.0; n]).unwrap();
        let mut cold = hot.clone();
        c.flow_enabled = false;
        let mut fixed = LayeredPatch::new(c, 4, material, v, h.clone(), vec![50.0; n]).unwrap();
        let volume = hot.volume_m3();
        let energy = hot.thermal_energy_j();
        hot.advance_to(20.0, 0.02, 220.0, 50.0, 50.0).unwrap();
        fixed.advance_to(20.0, 0.02, 220.0, 50.0, 50.0).unwrap();
        cold.advance_to(20.0, 0.02, 50.0, 50.0, 50.0).unwrap();
        assert_eq!(cold.heights, h);
        assert_eq!(fixed.heights, h);
        assert_eq!(cold.layers, vec![50.0; n * 4]);
        assert!(amplitude(&hot).abs() < 0.8 * amplitude(&fixed).abs());
        assert!((hot.boundary_heat_j() - fixed.boundary_heat_j()).abs() > 1e-4);
        assert!(hot.layers.chunks(4).any(|t| t[0] - t[3] > 1.0));
        assert!((hot.volume_m3() - volume).abs() < volume * 2e-13);
        assert!((hot.thermal_energy_j() - energy - hot.boundary_heat_j()).abs() < 1e-8);
    }

    #[test]
    fn failure_is_transactional_and_invalid_inputs_are_rejected() {
        let c = config(8);
        let h = wave(&c, 0.1);
        let n = h.len();
        assert!(
            LayeredPatch::new(
                c.clone(),
                0,
                Material::constant(1800.0, 0.18),
                viscosity(2.0),
                h.clone(),
                vec![180.0; n]
            )
            .is_err()
        );
        assert!(
            LayeredPatch::new(
                c.clone(),
                4,
                Material::constant(1800.0, 0.18),
                viscosity(2.0),
                h.clone(),
                vec![180.0; n + 1]
            )
            .is_err()
        );
        let mut p = patch(c, 4, h, vec![180.0; n]);
        p.time = 1.0;
        let before = p.clone();
        assert!(
            p.advance_to(1.0 + f64::EPSILON, f64::EPSILON / 4.0, 180.0, 180.0, 180.0)
                .unwrap_err()
                .contains("representable")
        );
        assert_eq!(p.heights, before.heights);
        assert_eq!(p.layers, before.layers);
        assert_eq!(p.time, before.time);
        assert_eq!(p.steps, before.steps);
        assert_eq!(p.boundary_heat_j(), before.boundary_heat_j());
        assert!(p.advance_to(2.0, 0.01, 180.0, 180.0, f64::NAN).is_err());

        // Plant a column-boundary failure after valid nonzero transport has
        // been calculated. A premature geometry commit would fail this check.
        let rates = p.rates().unwrap();
        assert!(rates.flow_x.iter().any(|f| *f != 0.0));
        let boundary = Boundary {
            bed_c: 220.0,
            ambient_c: 25.0,
            radiant_c: 25.0,
            bed_contact_w_m2_k: f64::NAN,
            convection_w_m2_k: 8.0,
            emissivity: 0.92,
        };
        assert!(p.step(0.001, &rates, &boundary).is_err());
        assert_eq!(p.heights, before.heights);
        assert_eq!(p.layers, before.layers);
        assert_eq!(p.means, before.means);
        assert_eq!(p.surfaces, before.surfaces);
        assert_eq!(p.bottoms, before.bottoms);
        assert_eq!(p.time, before.time);
        assert_eq!(p.steps, before.steps);
        assert_eq!(p.boundary_heat_j(), before.boundary_heat_j());
        assert_eq!(p.limited_faces, before.limited_faces);
        assert_eq!(p.curtailed_heat, before.curtailed_heat);
    }

    #[test]
    fn initial_boundary_surface_refresh_does_not_advance_material_or_heat_ledger() {
        let mut c = config(8);
        c.bed_contact_w_m2_k = 250.0;
        c.convection_w_m2_k = 8.0;
        c.emissivity = 0.92;
        let h = vec![0.001; c.nx * c.ny];
        let n = h.len();
        let mut p = patch(c, 4, h, vec![180.0; n]);
        let before = p.layers.clone();
        p.advance_to(0.0, 0.01, 220.0, 25.0, 25.0).unwrap();
        assert_eq!(p.layers, before);
        assert_eq!(p.steps, 0);
        assert_eq!(p.time, 0.0);
        assert_eq!(p.boundary_heat_j(), 0.0);
        assert!(p.surfaces.iter().all(|t| *t < 180.0 && *t > 25.0));
        assert!(p.bottoms.iter().all(|t| *t > 180.0 && *t < 220.0));
    }

    fn closed_patch(c: Config, nz: usize, h: Vec<f64>, t: Vec<f64>, time: f64) -> LayeredPatch {
        LayeredPatch::new_with_boundary(
            c,
            nz,
            Material::constant(1800.0, 0.18),
            viscosity(2.0),
            h,
            t,
            LateralBoundary::Closed,
            time,
        )
        .unwrap()
    }

    #[test]
    fn closed_edge_heat_matches_one_internal_face_and_does_not_wrap() {
        let mut c = config(6);
        c.flow_enabled = false;
        let h = vec![0.0005; c.nx * c.ny];
        let t: Vec<_> = (0..h.len())
            .map(|i| 80.0 + 20.0 * (i % c.nx) as f64)
            .collect();
        let mut closed = closed_patch(c.clone(), 1, h.clone(), t.clone(), 0.0);
        let mut periodic = patch(c.clone(), 1, h, t.clone());
        let initial = closed.thermal_energy_j();
        let dt = 0.05;
        let expected_change = 0.18 * dt * 20.0 / (c.density_kg_m3 * 1800.0 * c.dx_m.powi(2));
        closed.advance_to(dt, dt, 80.0, 80.0, 80.0).unwrap();
        periodic.advance_to(dt, dt, 80.0, 80.0, 80.0).unwrap();
        assert!((closed.layers[0] - t[0] - expected_change).abs() < 1e-11);
        assert!(periodic.layers[0] - t[0] > 5.0 * expected_change);
        assert!((closed.layers[5] - t[5] + expected_change).abs() < 1e-11);
        assert_eq!(closed.layers[2], t[2]);
        assert!((closed.thermal_energy_j() - initial).abs() < initial.abs() * 2e-13);
        assert_eq!(closed.boundary_heat_j(), 0.0);
    }

    #[test]
    fn closed_two_dimensional_flow_conserves_volume_and_donor_enthalpy() {
        let mut c = config(8);
        c.surface_tension_n_m = 0.03;
        let h: Vec<_> = (0..c.nx * c.ny)
            .map(|i| 0.0004 + 0.0001 * (i % c.nx) as f64 + 0.00002 * (i / c.nx) as f64)
            .collect();
        // The internal slope is admissible, while the periodic edge jump is
        // too steep. A closed crop must not compare opposite cut edges.
        assert!(
            LayeredPatch::new(
                c.clone(),
                4,
                Material::constant(1800.0, 0.18),
                viscosity(2.0),
                h.clone(),
                vec![183.125; h.len()],
            )
            .is_err()
        );
        for stratified in [false, true] {
            let t = if stratified {
                (0..h.len())
                    .flat_map(|i| (0..4).map(move |l| 120.0 + 20.0 * l as f64 + (i % 3) as f64))
                    .collect()
            } else {
                vec![183.125; h.len() * 4]
            };
            let mut p = closed_patch(c.clone(), 4, h.clone(), t.clone(), 17.0);
            let volume = p.volume_m3();
            let energy = p.thermal_energy_j();
            let (thermal_low, thermal_high) = p.lateral_temperature_bounds();
            let rates = p.rates().unwrap();
            assert!(rates.flow_x.iter().any(|f| f.abs() > 1e-15));
            assert!(rates.flow_y.iter().any(|f| f.abs() > 1e-15));
            p.advance_to(17.05, 0.001, 180.0, 180.0, 180.0).unwrap();
            assert_ne!(p.heights, h);
            assert!((p.volume_m3() - volume).abs() < volume * 2e-13);
            assert!((p.thermal_energy_j() - energy).abs() < energy.abs() * 2e-12);
            assert_eq!(p.boundary_heat_j(), 0.0);
            if stratified {
                assert_ne!(p.layers, t);
                assert!(
                    p.layers
                        .iter()
                        .all(|t| (thermal_low..=thermal_high).contains(t))
                );
            } else {
                assert_eq!(p.layers, t);
            }
        }
    }

    #[test]
    fn closed_capillary_gravity_mode_matches_neumann_decay_and_refines() {
        let mut errors = Vec::new();
        let mean = 0.001_f64;
        let length = 0.02;
        let wavenumber = std::f64::consts::PI / length;
        let mut time_case = None;
        for nx in [16, 32, 64] {
            let mut c = config(nx);
            c.surface_tension_n_m = 0.03;
            let mode: Vec<_> = (0..c.nx * c.ny)
                .map(|i| (std::f64::consts::PI * ((i % nx) as f64 + 0.5) / nx as f64).cos())
                .collect();
            let h: Vec<_> = mode.iter().map(|m| mean + 1e-7 * m).collect();
            let p = closed_patch(c.clone(), 4, h, vec![180.0; c.nx * c.ny], 0.0);
            let project = |values: &[f64]| {
                2.0 / values.len() as f64
                    * values.iter().zip(&mode).map(|(v, m)| v * m).sum::<f64>()
            };
            let rate = mean.powi(3) / (3.0 * 2.0)
                * (c.density_kg_m3 * c.gravity_m_s2 * wavenumber.powi(2)
                    + c.surface_tension_n_m * wavenumber.powi(4));
            let rates = p.rates().unwrap();
            let derivative = project(&rates.column_net_in) / p.area();
            let amplitude = project(&p.heights);
            errors.push((derivative / amplitude + rate).abs());
            if nx == 32 {
                time_case = Some((p, mode, rate, amplitude));
            }
        }
        assert!(
            errors[1] < 0.3 * errors[0],
            "Neumann mode errors: {errors:?}"
        );
        assert!(
            errors[2] < 0.3 * errors[1],
            "Neumann mode errors: {errors:?}"
        );
        let (mut p, mode, rate, initial) = time_case.unwrap();
        p.advance_to(0.1, 0.0001, 180.0, 180.0, 180.0).unwrap();
        let final_amplitude = 2.0 / p.heights.len() as f64
            * p.heights.iter().zip(mode).map(|(h, m)| h * m).sum::<f64>();
        assert!((final_amplitude / initial - (-0.1 * rate).exp()).abs() < 2e-5);
        assert!(final_amplitude < initial);
    }

    #[test]
    fn transferred_absolute_clock_preserves_state_and_elapsed_evolution() {
        let mut c = config(6);
        c.bed_contact_w_m2_k = 250.0;
        c.convection_w_m2_k = 8.0;
        c.emissivity = 0.92;
        let h = vec![0.001; c.nx * c.ny];
        let t: Vec<_> = h
            .iter()
            .flat_map(|_| [140.0, 160.0, 180.0, 200.0])
            .collect();
        let mut relative = closed_patch(c.clone(), 4, h.clone(), t.clone(), 0.0);
        let mut absolute = closed_patch(c.clone(), 4, h.clone(), t.clone(), 37.125);
        assert_eq!(absolute.time_s(), 37.125);
        assert_eq!(absolute.heights, h);
        assert_eq!(absolute.layers, t);
        assert_eq!(absolute.steps(), 0);
        assert_eq!(absolute.boundary_heat_j(), 0.0);
        relative.advance_to(0.25, 0.001, 220.0, 25.0, 25.0).unwrap();
        absolute
            .advance_to(37.375, 0.001, 220.0, 25.0, 25.0)
            .unwrap();
        assert_eq!(relative.heights, absolute.heights);
        for (a, b) in relative.layers.iter().zip(&absolute.layers) {
            assert!((a - b).abs() < 1e-10);
        }
        assert!((relative.boundary_heat_j() - absolute.boundary_heat_j()).abs() < 1e-10);
        for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                LayeredPatch::new_with_boundary(
                    c.clone(),
                    4,
                    Material::constant(1800.0, 0.18),
                    viscosity(2.0),
                    h.clone(),
                    t.clone(),
                    LateralBoundary::Closed,
                    invalid,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn closed_boundary_still_rejects_dry_deep_and_steep_material() {
        let c = config(8);
        let n = c.nx * c.ny;
        let valid = vec![0.001; n];
        let mut dry = valid.clone();
        dry[0] = 0.0;
        let mut deep = valid.clone();
        deep[0] = 0.0016;
        let mut steep = valid;
        steep[0] = 0.0003;
        for h in [dry, deep, steep] {
            assert!(
                LayeredPatch::new_with_boundary(
                    c.clone(),
                    4,
                    Material::constant(1800.0, 0.18),
                    viscosity(2.0),
                    h,
                    vec![180.0; n],
                    LateralBoundary::Closed,
                    5.0,
                )
                .is_err()
            );
        }
    }
}
