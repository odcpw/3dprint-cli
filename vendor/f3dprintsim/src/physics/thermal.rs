//! Enthalpy-conserving, two-way heat conduction across a growing print.

mod solve;
use super::material::Material;
use std::collections::HashMap;
use std::f64::consts::PI;

const SIGMA: f64 = 5.670374419e-8;
pub type Key = (i32, i32);
type Pair = (Key, Key);

#[derive(Clone, Copy, Debug)]
pub struct Properties {
    pub density_kg_m3: f64,
    pub specific_heat_j_kgk: f64,
    pub conductivity_w_mk: f64,
    pub emissivity: f64,
    pub bed_contact_w_m2k: f64,
    pub natural_h_w_m2k: f64,
    pub plate_length_mm: f64,
    pub edge_length_mm: f64,
    pub wind_from_deg: Option<f64>,
    pub fan_penetration_mm: f64,
    pub fan_shadow_cells: usize,
}

impl Default for Properties {
    fn default() -> Self {
        Self {
            density_kg_m3: 1240.0,
            specific_heat_j_kgk: 1800.0,
            conductivity_w_mk: 0.18,
            emissivity: 0.92,
            bed_contact_w_m2k: 250.0,
            natural_h_w_m2k: 8.0,
            plate_length_mm: 10.0,
            edge_length_mm: 0.5,
            wind_from_deg: None,
            fan_penetration_mm: 0.0,
            fan_shadow_cells: 24,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Air {
    pub kinematic_viscosity_m2_s: f64,
    pub conductivity_w_mk: f64,
    pub prandtl: f64,
}

impl Default for Air {
    fn default() -> Self {
        Self {
            kinematic_viscosity_m2_s: 2.1e-5,
            conductivity_w_mk: 0.03,
            prandtl: 0.7,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Viscosity {
    pub d1_pa_s: f64,
    pub d2_c: f64,
    pub a1: f64,
    pub a2_k: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub ambient_c: f64,
    pub bed_c: Option<f64>,
    pub first_bottom_mm: f64,
    pub cell_mm: f64,
    pub sublayers: usize,
    pub keep_cells: usize,
    pub body_below_mm: Option<f64>,
    pub fan_speed_m_s: f64,
    pub air: Air,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ambient_c: 25.0,
            bed_c: Some(60.0),
            first_bottom_mm: 0.0,
            cell_mm: 0.5,
            sublayers: 2,
            keep_cells: 16,
            body_below_mm: None,
            fan_speed_m_s: 4.0,
            air: Air::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Bed,
    Body,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub zl: Vec<f64>,
    pub zh: Vec<f64>,
    pub fraction: Vec<f64>,
    pub temp_c: Vec<f64>,
    pub contact: Vec<f64>,
    pub gap_resistance: Vec<f64>,
    pub accumulators: Vec<isize>,
    pub time_s: f64,
    pub last_deposit_s: f64,
    pub base: Option<Base>,
    pub base_c: Option<f64>,
    pub top_acc: isize,
}

impl Column {
    pub fn new(time_s: f64) -> Self {
        Self {
            zl: Vec::new(),
            zh: Vec::new(),
            fraction: Vec::new(),
            temp_c: Vec::new(),
            contact: Vec::new(),
            gap_resistance: Vec::new(),
            accumulators: Vec::new(),
            time_s,
            last_deposit_s: time_s,
            base: None,
            base_c: None,
            top_acc: -1,
        }
    }

    pub fn top_mm(&self) -> f64 {
        self.zh.last().copied().unwrap_or(f64::NEG_INFINITY)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Handle {
    pub bottom_acc: isize,
    pub bottom_start: f64,
    pub top_acc: isize,
    pub top_start: f64,
    pub share: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Deposition {
    pub time_s: f64,
    pub start_xy: [f64; 2],
    pub end_xy: [f64; 2],
    pub z_top_mm: f64,
    pub height_mm: f64,
    pub volume_mm3: f64,
    pub width_mm: f64,
    pub melt_c: f64,
    pub contact: f64,
    pub gap_mm: f64,
    pub fan_level: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Boundary {
    time_s: f64,
    ambient_c: f64,
    bed_c: Option<f64>,
    fan: f64,
}

#[derive(Clone)]
pub struct Field {
    pub props: Properties,
    pub mat: Material,
    pub visc: Viscosity,
    pub config: Config,
    pub cols: HashMap<Key, Column>,
    order: Vec<Key>,
    pair: HashMap<Pair, f64>,
    pub acc_val: Vec<f64>,
    pub acc_born: Vec<f64>,
    pub acc_vit: Vec<Option<f64>>,
    pub dt_min_s: f64,
    pub dt_grow: f64,
    pub dt_max_s: f64,
    pub exchange_min_s: f64,
    pub loss_j: f64,
    pub added_j: f64,
    pub fan: f64,
    pub steps: usize,
    boundaries: Vec<Boundary>,
    ambient_c: f64,
    bed_c: Option<f64>,
    area_m2: f64,
    h_ambient: f64,
}

impl Field {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        // No `..`: adding a field requires revisiting retained-heap admission.
        let Self {
            props: _,
            mat: _,
            visc: _,
            config: _,
            cols: _,
            order: _,
            pair: _,
            acc_val: _,
            acc_born: _,
            acc_vit: _,
            dt_min_s: _,
            dt_grow: _,
            dt_max_s: _,
            exchange_min_s: _,
            loss_j: _,
            added_j: _,
            fan: _,
            steps: _,
            boundaries: _,
            ambient_c: _,
            bed_c: _,
            area_m2: _,
            h_ambient: _,
        } = self;
        m.restored_map(&self.cols, self.order.len())?;
        m.map(&self.pair)?;
        m.vec(&self.order)?;
        m.vec(&self.boundaries)?;
        m.vec(&self.acc_val)?;
        m.vec(&self.acc_born)?;
        m.vec(&self.acc_vit)?;
        for c in self.cols.values() {
            // No `..`: adding a field requires revisiting retained-heap admission.
            let Column {
                zl: _,
                zh: _,
                fraction: _,
                temp_c: _,
                contact: _,
                gap_resistance: _,
                accumulators: _,
                time_s: _,
                last_deposit_s: _,
                base: _,
                base_c: _,
                top_acc: _,
            } = c;
            for v in [
                &c.zl,
                &c.zh,
                &c.fraction,
                &c.temp_c,
                &c.contact,
                &c.gap_resistance,
            ] {
                m.vec(v)?;
            }
            m.vec(&c.accumulators)?;
        }
        Ok(())
    }

    pub fn new(
        props: Properties,
        visc: Viscosity,
        config: Config,
        material: Option<Material>,
    ) -> Self {
        let mat = material.unwrap_or_else(|| {
            Material::constant(props.specific_heat_j_kgk, props.conductivity_w_mk)
        });
        Self {
            props,
            h_ambient: mat.enthalpy(config.ambient_c),
            mat,
            visc,
            config,
            cols: HashMap::new(),
            order: Vec::new(),
            pair: HashMap::new(),
            acc_val: Vec::new(),
            acc_born: Vec::new(),
            acc_vit: Vec::new(),
            dt_min_s: 0.004,
            dt_grow: 0.3,
            dt_max_s: 20.0,
            exchange_min_s: 0.02,
            loss_j: 0.0,
            added_j: 0.0,
            fan: 0.0,
            steps: 0,
            boundaries: Vec::new(),
            ambient_c: config.ambient_c,
            bed_c: config.bed_c,
            area_m2: (config.cell_mm * 1e-3).powi(2),
        }
    }

    pub fn h_flat(&self, x_m: f64, fan_level: f64) -> f64 {
        let velocity = fan_level * self.config.fan_speed_m_s.max(1e-6);
        let forced = if velocity > 0.0 {
            let reynolds = velocity * x_m / self.config.air.kinematic_viscosity_m2_s;
            0.664
                * reynolds.sqrt()
                * self.config.air.prandtl.powf(1.0 / 3.0)
                * self.config.air.conductivity_w_mk
                / x_m
        } else {
            0.0
        };
        forced.max(self.props.natural_h_w_m2k)
    }

    pub fn h_rad(&self, temp_c: f64) -> f64 {
        let t = temp_c + 273.15;
        let air = self.ambient_c + 273.15;
        self.props.emissivity * SIGMA * (t * t + air * air) * (t + air)
    }

    pub fn inv_eta(&self, temp_c: f64) -> f64 {
        let excess = temp_c - self.visc.d2_c;
        if excess <= 0.0 {
            0.0
        } else {
            (self.visc.a1 * excess / (self.visc.a2_k + excess)).exp() / self.visc.d1_pa_s
        }
    }

    pub fn fluidity_step(&self, mut t0: f64, mut t1: f64, mut dt: f64) -> f64 {
        if t0 <= self.visc.d2_c && t1 <= self.visc.d2_c {
            return 0.0;
        }
        // Integrate only the part of the linear temperature trajectory above
        // vitrification; otherwise all three quadrature nodes can miss it.
        if t0 <= self.visc.d2_c {
            dt *= (t1 - self.visc.d2_c) / (t1 - t0);
            t0 = self.visc.d2_c;
        } else if t1 <= self.visc.d2_c {
            dt *= (t0 - self.visc.d2_c) / (t0 - t1);
            t1 = self.visc.d2_c;
        }
        let mean = (t0 + t1) / 2.0;
        let delta = (t1 - t0) / 2.0;
        let gaussian = 0.7745966692414834;
        dt * (5.0 * self.inv_eta(mean - gaussian * delta)
            + 8.0 * self.inv_eta(mean)
            + 5.0 * self.inv_eta(mean + gaussian * delta))
            / 18.0
    }

    pub fn key(&self, x_mm: f64, y_mm: f64) -> Key {
        (
            (x_mm / self.config.cell_mm).floor() as i32,
            (y_mm / self.config.cell_mm).floor() as i32,
        )
    }

    pub fn mass_kg(&self, col: &Column, index: usize) -> f64 {
        self.props.density_kg_m3
            * col.fraction[index].max(1e-3)
            * self.area_m2
            * (col.zh[index] - col.zl[index])
            * 1e-3
    }

    fn half_resistance(&self, col: &Column, index: usize, temp_c: f64) -> f64 {
        (col.zh[index] - col.zl[index]) * 1e-3
            / (2.0 * self.mat.conductivity(temp_c) * col.fraction[index].clamp(0.05, 1.0))
    }

    fn base_conductance(&self, col: &Column) -> (f64, Option<f64>) {
        let Some(base) = col.base else {
            return (0.0, None);
        };
        if col.zl.is_empty() {
            return (0.0, None);
        }
        let mut resistance = self.half_resistance(col, 0, col.temp_c[0]);
        match base {
            Base::Bed => resistance += 1.0 / self.props.bed_contact_w_m2k,
            Base::Body => {
                resistance += 2e-3 / self.mat.conductivity(col.base_c.unwrap_or(self.ambient_c))
            }
        }
        (self.area_m2 / resistance, col.base_c)
    }

    pub fn set_boundary(
        &mut self,
        time_s: f64,
        ambient_c: Option<f64>,
        bed_c: Option<f64>,
        fan: Option<f64>,
    ) -> Result<(), &'static str> {
        let previous = self.boundaries.last().copied().unwrap_or(Boundary {
            time_s,
            ambient_c: self.ambient_c,
            bed_c: self.bed_c,
            fan: self.fan,
        });
        let next = Boundary {
            time_s,
            ambient_c: ambient_c.unwrap_or(previous.ambient_c),
            bed_c: bed_c.or(previous.bed_c),
            fan: fan.unwrap_or(previous.fan),
        };
        if next.ambient_c == previous.ambient_c
            && next.bed_c == previous.bed_c
            && next.fan == previous.fan
            && !self.boundaries.is_empty()
        {
            return Ok(());
        }
        if self
            .boundaries
            .last()
            .is_some_and(|b| time_s < b.time_s - 1e-9)
        {
            return Err("Thermal boundary updates must be chronological");
        }
        self.boundaries.push(next);
        Ok(())
    }

    fn exposure(&self, key: Key, col: &Column) -> (Vec<f64>, Vec<f64>, f64) {
        let n = col.zl.len();
        let (mut area, mut coefficient) = (vec![0.0; n], vec![0.0; n]);
        if n == 0 {
            return (area, coefficient, 0.0);
        }
        let top = col.top_mm();
        let edge_h = self.h_flat(self.props.edge_length_mm * 1e-3, self.fan);
        let broad_h = self.h_flat(self.props.plate_length_mm * 1e-3, self.fan);
        let layer = (col.zh[n - 1] - col.zl[n - 1]) * self.config.sublayers.max(1) as f64;
        let mut edge = false;
        for neighbour in [
            (key.0 + 1, key.1),
            (key.0 - 1, key.1),
            (key.0, key.1 + 1),
            (key.0, key.1 - 1),
        ] {
            let (neighbour_top, neighbour_floor) = self
                .cols
                .get(&neighbour)
                .filter(|other| !other.zl.is_empty())
                .map(|other| (other.top_mm(), other.zl[0]))
                .unwrap_or((f64::NEG_INFINITY, f64::INFINITY));
            if neighbour_top < top - 0.5 * layer {
                edge = true;
            }
            if neighbour_top >= top - 1e-9 && neighbour_floor <= col.zl[0] + 1e-9 {
                continue;
            }
            for i in 0..n {
                let (lo, hi) = (col.zl[i], col.zh[i]);
                let exposed = if neighbour_top == f64::NEG_INFINITY {
                    hi - lo
                } else {
                    (hi - lo.max(neighbour_top)).max(0.0) + (hi.min(neighbour_floor) - lo).max(0.0)
                };
                if exposed <= 0.0 {
                    continue;
                }
                let side = exposed.min(hi - lo) * 1e-6 * self.config.cell_mm;
                let mut h = if top - hi < layer {
                    edge_h
                } else {
                    self.props.natural_h_w_m2k
                };
                if self.props.fan_penetration_mm > 0.0 {
                    let depth_factor = (-(top - hi).max(0.0) / self.props.fan_penetration_mm).exp();
                    let mut facing = 1.0;
                    let mut blocked = false;
                    if let Some(direction) = self.props.wind_from_deg.filter(|d| *d >= 0.0) {
                        let theta = direction.to_radians();
                        let (wx, wy) = (theta.cos(), theta.sin());
                        facing = ((neighbour.0 - key.0) as f64 * wx
                            + (neighbour.1 - key.1) as f64 * wy)
                            .max(0.0);
                        for q in 1..=self.props.fan_shadow_cells {
                            let up = (
                                (key.0 as f64 + q as f64 * wx).round() as i32,
                                (key.1 as f64 + q as f64 * wy).round() as i32,
                            );
                            if self.cols.get(&up).is_some_and(|other| {
                                !other.zl.is_empty()
                                    && other.zl[0] < (lo + hi) / 2.0
                                    && (lo + hi) / 2.0 < other.top_mm()
                            }) {
                                blocked = true;
                                break;
                            }
                        }
                    }
                    h = self.props.natural_h_w_m2k
                        + (edge_h - self.props.natural_h_w_m2k)
                            * depth_factor
                            * facing
                            * if blocked { 0.0 } else { 1.0 };
                }
                coefficient[i] = (coefficient[i] * area[i] + h * side) / (area[i] + side);
                area[i] += side;
            }
        }
        (area, coefficient, if edge { edge_h } else { broad_h })
    }

    pub fn advance_key(&mut self, key: Key, time_end_s: f64) -> Result<(), &'static str> {
        let Some(mut col) = self.cols.remove(&key) else {
            return Ok(());
        };
        let result = self.advance_column(key, &mut col, time_end_s);
        self.cols.insert(key, col);
        result
    }

    fn advance_column(
        &mut self,
        key: Key,
        col: &mut Column,
        time_end_s: f64,
    ) -> Result<(), &'static str> {
        if self.boundaries.is_empty() {
            return self.advance_interval(key, col, time_end_s);
        }
        let mut index = self
            .boundaries
            .partition_point(|boundary| boundary.time_s <= col.time_s)
            .saturating_sub(1);
        let saved = (self.ambient_c, self.bed_c, self.fan);
        while col.time_s < time_end_s - 1e-9 {
            let boundary = self.boundaries[index];
            self.ambient_c = boundary.ambient_c;
            self.bed_c = boundary.bed_c;
            self.fan = boundary.fan;
            if col.base == Some(Base::Bed) {
                col.base_c = self.bed_c;
            }
            let end = if index + 1 < self.boundaries.len() {
                time_end_s.min(self.boundaries[index + 1].time_s)
            } else {
                time_end_s
            };
            if let Err(error) = self.advance_interval(key, col, end) {
                (self.ambient_c, self.bed_c, self.fan) = saved;
                return Err(error);
            }
            if end >= time_end_s {
                break;
            }
            index += 1;
        }
        (self.ambient_c, self.bed_c, self.fan) = saved;
        Ok(())
    }

    fn advance_interval(
        &mut self,
        key: Key,
        col: &mut Column,
        end_s: f64,
    ) -> Result<(), &'static str> {
        if end_s <= col.time_s + 1e-9 {
            col.time_s = col.time_s.max(end_s);
            return Ok(());
        }
        let count = col.zl.len();
        if count == 0 {
            col.time_s = end_s;
            return Ok(());
        }
        let (side_area, side_h, h_top) = self.exposure(key, col);
        let masses: Vec<_> = (0..count).map(|i| self.mass_kg(col, i)).collect();
        let depths: Vec<_> = (0..count).map(|i| (col.zh[i] - col.zl[i]) * 1e-3).collect();
        let fractions: Vec<_> = col
            .fraction
            .iter()
            .map(|fraction| fraction.clamp(0.05, 1.0))
            .collect();
        let exposed: Vec<_> = (0..count).filter(|&i| side_area[i] != 0.0).collect();
        let mut half = vec![0.0; count];
        let mut faces = vec![0.0; count + 1];
        let mut loss_coeff = vec![0.0; count];
        let mut c_prime = vec![0.0; count];
        let mut d_prime = vec![0.0; count];
        let mut next = vec![0.0; count];
        let mut trial = vec![0.0; count];
        let mut time = col.time_s;
        let ambient = self.ambient_c;
        let ta = ambient + 273.15;
        let ta_sq = ta * ta;
        let rad = self.props.emissivity * SIGMA;
        while time < end_s - 1e-9 {
            let age = (time - col.last_deposit_s).max(0.0);
            let mut dt = self
                .dt_min_s
                .max(self.dt_grow * age)
                .min(self.dt_max_s)
                .min(end_s - time);

            for i in 0..count {
                let t = col.temp_c[i];
                half[i] = depths[i] / (2.0 * self.mat.conductivity(t) * fractions[i]);
            }
            for i in 1..count {
                let resistance = half[i - 1] + half[i];
                let contact = col.contact[i];
                let mut conductance = contact / resistance;
                if contact < 1.0 {
                    conductance += (1.0 - contact) / (resistance + col.gap_resistance[i]);
                }
                faces[i] = conductance * self.area_m2;
            }
            let (base_g, base_temp) = self.base_conductance(col);
            loss_coeff.fill(0.0);
            for &i in &exposed {
                let t = col.temp_c[i] + 273.15;
                loss_coeff[i] = side_area[i] * (side_h[i] + rad * (t * t + ta_sq) * (t + ta));
            }
            let t = col.temp_c[count - 1] + 273.15;
            loss_coeff[count - 1] += (h_top + rad * (t * t + ta_sq) * (t + ta)) * self.area_m2;
            let mut retries = 0;
            loop {
                let equation = solve::ColumnStep {
                    material: &self.mat,
                    masses: &masses,
                    old_c: &col.temp_c,
                    faces: &faces,
                    losses: &loss_coeff,
                    base_g,
                    base_c: base_temp.unwrap_or(ambient),
                    ambient_c: ambient,
                    dt,
                };
                match equation.solve(&mut next, &mut c_prime, &mut d_prime, &mut trial) {
                    Ok(()) => break,
                    Err(error) => {
                        if retries == 16 || time + dt / 2. == time {
                            return Err(error);
                        }
                        dt /= 2.;
                        retries += 1;
                    }
                }
            }
            self.steps += 1;
            let mut step_loss = 0.0;
            for i in 0..count {
                if loss_coeff[i] != 0.0 {
                    step_loss += dt * loss_coeff[i] * (next[i] - ambient);
                }
            }
            if base_g != 0.0 {
                step_loss += dt * base_g * (next[0] - base_temp.unwrap_or(ambient));
            }
            self.loss_j += step_loss;
            for i in 1..count {
                let acc = col.accumulators[i];
                if acc < 0 {
                    continue;
                }
                let a = 1.0 / half[i - 1];
                let b = 1.0 / half[i];
                let face_before = (col.temp_c[i - 1] * a + col.temp_c[i] * b) / (a + b);
                let face_after = (next[i - 1] * a + next[i] * b) / (a + b);
                if face_before > self.visc.d2_c || face_after > self.visc.d2_c {
                    self.acc_val[acc as usize] += self.fluidity_step(face_before, face_after, dt);
                }
                if col.temp_c[i] > self.visc.d2_c
                    && next[i] <= self.visc.d2_c
                    && self.acc_vit[acc as usize].is_none()
                {
                    let fraction = (col.temp_c[i] - self.visc.d2_c) / (col.temp_c[i] - next[i]);
                    self.acc_vit[acc as usize] =
                        Some(col.temp_c[i - 1] + fraction * (next[i - 1] - col.temp_c[i - 1]));
                }
            }
            if col.top_acc >= 0
                && (col.temp_c[count - 1] > self.visc.d2_c || next[count - 1] > self.visc.d2_c)
            {
                self.acc_val[col.top_acc as usize] +=
                    self.fluidity_step(col.temp_c[count - 1], next[count - 1], dt);
            }
            col.temp_c.copy_from_slice(&next);
            time += dt;
            col.time_s = time;
        }
        col.time_s = end_s;
        Ok(())
    }

    pub fn exchange_pair(
        &mut self,
        first: Key,
        second: Key,
        time_end_s: f64,
    ) -> Result<(), &'static str> {
        if first == second {
            return Ok(());
        }
        let key_pair = if first < second {
            (first, second)
        } else {
            (second, first)
        };
        let Some(start) = self.pair.get(&key_pair).copied() else {
            self.pair.insert(key_pair, time_end_s);
            return Ok(());
        };
        let dt = time_end_s - start;
        if dt < self.exchange_min_s {
            return Ok(());
        }
        let Some(mut a) = self.cols.remove(&first) else {
            return Ok(());
        };
        let Some(mut b) = self.cols.remove(&second) else {
            self.cols.insert(first, a);
            return Ok(());
        };
        let (mut i, mut j) = (0, 0);
        while i < a.zl.len() && j < b.zl.len() {
            let lo = a.zl[i].max(b.zl[j]);
            let hi = a.zh[i].min(b.zh[j]);
            let (ta, tb) = (a.temp_c[i], b.temp_c[j]);
            if hi > lo && ta != tb {
                let conductivity =
                    2.0 / (1.0 / self.mat.conductivity(ta) + 1.0 / self.mat.conductivity(tb));
                let g = conductivity
                    * (hi - lo)
                    * 1e-3
                    * a.fraction[i].min(b.fraction[j]).clamp(0.05, 1.0);
                let (ma, mb) = (self.mass_kg(&a, i), self.mass_kg(&b, j));
                let heat = match solve::pair_heat(&self.mat, ta, tb, ma, mb, g, dt) {
                    Ok(heat) => heat,
                    Err(error) => {
                        eprintln!(
                            "thermal pair failure: {error}; ta={ta:?} tb={tb:?} ma={ma:?} mb={mb:?} conductance={g:?} duration={dt:?}"
                        );
                        self.cols.insert(first, a);
                        self.cols.insert(second, b);
                        return Err(error);
                    }
                };
                a.temp_c[i] = self
                    .mat
                    .temperature_of_enthalpy(self.mat.enthalpy(ta) - heat / ma);
                b.temp_c[j] = self
                    .mat
                    .temperature_of_enthalpy(self.mat.enthalpy(tb) + heat / mb);
            }
            if a.zh[i] < b.zh[j] {
                i += 1;
            } else {
                j += 1;
            }
        }
        self.cols.insert(first, a);
        self.cols.insert(second, b);
        self.pair.insert(key_pair, time_end_s);
        Ok(())
    }

    pub fn sync(&mut self, key: Key, time_s: f64) -> Result<(), &'static str> {
        if !self.cols.contains_key(&key) {
            return Ok(());
        }
        self.advance_key(key, time_s)?;
        for neighbour in [
            (key.0 + 1, key.1),
            (key.0 - 1, key.1),
            (key.0, key.1 + 1),
            (key.0, key.1 - 1),
        ] {
            if let Some(other) = self.cols.get(&neighbour) {
                if time_s - other.time_s > 0.02 {
                    self.advance_key(neighbour, time_s)?;
                }
                self.exchange_pair(key, neighbour, time_s)?;
            }
        }
        Ok(())
    }

    fn new_acc(&mut self, time_s: f64) -> isize {
        self.acc_val.push(0.0);
        self.acc_born.push(time_s);
        self.acc_vit.push(None);
        (self.acc_val.len() - 1) as isize
    }

    pub fn footprint(&self, start: [f64; 2], end: [f64; 2], width_mm: f64) -> Vec<(Key, f64)> {
        let length = (end[0] - start[0]).hypot(end[1] - start[1]);
        let along = (length / (self.config.cell_mm / 2.0)).ceil().max(1.0) as usize;
        let across = (width_mm / (self.config.cell_mm / 2.0)).ceil().max(1.0) as usize;
        let (ux, uy) = if length > 0.0 {
            ((end[0] - start[0]) / length, (end[1] - start[1]) / length)
        } else {
            (1.0, 0.0)
        };
        let (nx, ny) = (-uy, ux);
        let mut shares: Vec<(Key, usize)> = Vec::new();
        let mut locations: HashMap<Key, usize> = HashMap::new();
        for a in 0..along {
            let fa = (a as f64 + 0.5) / along as f64;
            let (px, py) = (
                start[0] + (end[0] - start[0]) * fa,
                start[1] + (end[1] - start[1]) * fa,
            );
            for c in 0..across {
                let offset = ((c as f64 + 0.5) / across as f64 - 0.5) * width_mm;
                let key = self.key(px + nx * offset, py + ny * offset);
                if let Some(&index) = locations.get(&key) {
                    shares[index].1 += 1;
                } else {
                    locations.insert(key, shares.len());
                    shares.push((key, 1));
                }
            }
        }
        shares
            .into_iter()
            .map(|(key, count)| (key, count as f64 / (along * across) as f64))
            .collect()
    }

    pub fn deposit(
        &mut self,
        bead: Deposition,
    ) -> Result<(Option<f64>, Vec<Handle>), &'static str> {
        self.set_boundary(bead.time_s, None, None, Some(bead.fan_level))?;
        let bottom = bead.z_top_mm - bead.height_mm;
        let (mut substrate, mut weight) = (0.0, 0.0);
        let mut handles = Vec::new();
        for (key, share) in self.footprint(bead.start_xy, bead.end_xy, bead.width_mm) {
            let volume = bead.volume_mm3 * share;
            if !self.cols.contains_key(&key) {
                let mut col = Column::new(bead.time_s);
                if bottom <= self.config.first_bottom_mm + 0.05 {
                    if let Some(bed) = self.bed_c {
                        col.base = Some(Base::Bed);
                        col.base_c = Some(bed);
                    }
                } else if self
                    .config
                    .body_below_mm
                    .is_some_and(|limit| bottom < limit)
                {
                    col.base = Some(Base::Body);
                    col.base_c = Some(self.body_temperature(bottom));
                }
                self.cols.insert(key, col);
                self.order.push(key);
            }
            self.sync(key, bead.time_s)?;
            let mut col = self.cols.remove(&key).expect("column just created");
            let below = (0..col.zl.len())
                .rev()
                .find(|&i| col.zh[i] <= bottom + 0.05 * bead.height_mm + 1e-9)
                .map(|i| col.temp_c[i])
                .or(col.base_c);
            if let Some(temp) = below {
                substrate += temp * share;
                weight += share;
            }
            let bottom_acc = self.place(&mut col, bottom, volume, &bead);
            let top_acc = col.top_acc;
            handles.push(Handle {
                bottom_acc,
                bottom_start: if bottom_acc >= 0 {
                    self.acc_val[bottom_acc as usize]
                } else {
                    0.0
                },
                top_acc,
                top_start: if top_acc >= 0 {
                    self.acc_val[top_acc as usize]
                } else {
                    0.0
                },
                share,
            });
            col.last_deposit_s = bead.time_s;
            self.added_j += self.props.density_kg_m3
                * volume
                * 1e-9
                * (self.mat.enthalpy(bead.melt_c) - self.h_ambient);
            self.cols.insert(key, col);
        }
        Ok((
            if weight > 0.0 {
                Some(substrate / weight)
            } else {
                None
            },
            handles,
        ))
    }

    pub fn body_temperature(&self, z_mm: f64) -> f64 {
        let bed = self.bed_c.unwrap_or(self.ambient_c);
        self.ambient_c
            + (bed - self.ambient_c) * (-(z_mm - self.config.first_bottom_mm).max(0.0) / 5.0).exp()
    }

    fn place(&mut self, col: &mut Column, bottom: f64, volume: f64, bead: &Deposition) -> isize {
        let time_s = bead.time_s;
        let top = bead.z_top_mm;
        let temp_c = bead.melt_c;
        let height = (top - bottom).max(1e-3);
        let current_top = col.top_mm();
        let mut bottom_acc = -1;
        if current_top <= bottom + 0.02 * height {
            let fraction = volume / (self.config.cell_mm * self.config.cell_mm * height);
            let first = col.zl.len();
            for sub in 0..self.config.sublayers.max(1) {
                let cells = self.config.sublayers.max(1) as f64;
                col.zl.push(bottom + height * sub as f64 / cells);
                col.zh.push(bottom + height * (sub + 1) as f64 / cells);
                col.fraction.push(fraction);
                col.temp_c.push(temp_c);
                col.accumulators.push(-1);
                if sub == 0 && first > 0 {
                    let gap = (bottom - current_top).max(bead.gap_mm).max(0.0);
                    col.contact.push(bead.contact.clamp(0.0, 1.0));
                    col.gap_resistance
                        .push(gap.max(0.02) * 1e-3 / self.config.air.conductivity_w_mk);
                } else {
                    col.contact.push(1.0);
                    col.gap_resistance.push(0.0);
                }
            }
            if first > 0 {
                bottom_acc = self.new_acc(time_s);
                col.accumulators[first] = bottom_acc;
            }
            col.top_acc = self.new_acc(time_s);
        } else {
            let above = (top - current_top).max(0.0);
            let in_old = volume * (1.0 - above / height);
            let spread: Vec<_> = (0..col.zl.len())
                .filter(|&i| col.zh[i] > bottom + 1e-6)
                .collect();
            let span = spread
                .iter()
                .map(|&i| col.zh[i] - col.zl[i].max(bottom))
                .sum::<f64>();
            let span = if span != 0.0 { span } else { 1.0 };
            let new_enthalpy = self.mat.enthalpy(temp_c);
            for &i in &spread {
                let part = in_old * (col.zh[i] - col.zl[i].max(bottom)) / span;
                let old = col.fraction[i] * (col.zh[i] - col.zl[i]);
                let added = part / (self.config.cell_mm * self.config.cell_mm);
                let h = (self.mat.enthalpy(col.temp_c[i]) * old + new_enthalpy * added)
                    / (old + added).max(1e-12);
                col.temp_c[i] = self.mat.temperature_of_enthalpy(h);
                col.fraction[i] += added / (col.zh[i] - col.zl[i]);
            }
            let first_spread = spread
                .first()
                .copied()
                .unwrap_or(col.zl.len().saturating_sub(1));
            if first_spread >= 1 {
                if col.accumulators[first_spread] < 0 {
                    col.accumulators[first_spread] = self.new_acc(time_s);
                }
                bottom_acc = col.accumulators[first_spread];
            }
            if above > 0.02 * height {
                let fraction = volume / (self.config.cell_mm * self.config.cell_mm * height);
                let count = ((self.config.sublayers.max(1) as f64 * above / height).round()
                    as usize)
                    .max(1);
                for s in 0..count {
                    col.zl.push(current_top + above * s as f64 / count as f64);
                    col.zh
                        .push(current_top + above * (s + 1) as f64 / count as f64);
                    col.fraction.push(fraction);
                    col.temp_c.push(temp_c);
                    col.accumulators.push(-1);
                    col.contact.push(1.0);
                    col.gap_resistance.push(0.0);
                }
                col.top_acc = self.new_acc(time_s);
            } else if above > 0.0 {
                let i = col.zl.len() - 1;
                let old = col.fraction[i] * (col.zh[i] - col.zl[i]);
                let added = volume * above / height / (self.config.cell_mm * self.config.cell_mm);
                let h = (self.mat.enthalpy(col.temp_c[i]) * old + new_enthalpy * added)
                    / (old + added).max(1e-12);
                col.temp_c[i] = self.mat.temperature_of_enthalpy(h);
                col.fraction[i] += added / (col.zh[i] - col.zl[i]);
            }
        }
        self.coarsen(col);
        bottom_acc
    }

    fn coarsen(&self, col: &mut Column) {
        let keep = self.config.keep_cells;
        while col.zl.len() > keep {
            let limit = col.zl.len() - keep / 2;
            let mut best = None;
            let mut size = f64::INFINITY;
            for i in 0..limit.saturating_sub(1) {
                if col.temp_c[i] > self.visc.d2_c + 5.0 || col.temp_c[i + 1] > self.visc.d2_c + 5.0
                {
                    continue;
                }
                let span = col.zh[i + 1] - col.zl[i];
                if span < size {
                    best = Some(i);
                    size = span;
                }
            }
            let Some(i) = best else { return };
            let a = col.fraction[i] * (col.zh[i] - col.zl[i]);
            let b = col.fraction[i + 1] * (col.zh[i + 1] - col.zl[i + 1]);
            let enthalpy = (self.mat.enthalpy(col.temp_c[i]) * a
                + self.mat.enthalpy(col.temp_c[i + 1]) * b)
                / (a + b).max(1e-12);
            col.temp_c[i] = self.mat.temperature_of_enthalpy(enthalpy);
            col.fraction[i] = (a + b) / (col.zh[i + 1] - col.zl[i]);
            col.zh[i] = col.zh[i + 1];
            col.zl.remove(i + 1);
            col.zh.remove(i + 1);
            col.fraction.remove(i + 1);
            col.temp_c.remove(i + 1);
            col.contact.remove(i + 1);
            col.gap_resistance.remove(i + 1);
            col.accumulators.remove(i + 1);
        }
    }

    pub fn finish(&mut self, time_end_s: f64, cool_s: f64) -> Result<(), &'static str> {
        let mut marks = vec![time_end_s];
        for delay in [0.5, 2.0, 5.0, 15.0, 45.0, 120.0, cool_s] {
            if delay <= cool_s {
                marks.push(time_end_s + delay);
            }
        }
        for mark in marks {
            for &key in &self.order.clone() {
                self.advance_key(key, mark)?;
            }
            for &key in &self.order.clone() {
                for next in [(key.0 + 1, key.1), (key.0, key.1 + 1)] {
                    if self.cols.contains_key(&next) {
                        self.exchange_pair(key, next, mark)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn energy_j(&self) -> f64 {
        self.cols
            .values()
            .map(|col| {
                (0..col.zl.len())
                    .map(|i| {
                        self.mass_kg(col, i) * (self.mat.enthalpy(col.temp_c[i]) - self.h_ambient)
                    })
                    .sum::<f64>()
            })
            .sum()
    }

    pub fn probe(&self, x_mm: f64, y_mm: f64, z_mm: f64) -> Option<f64> {
        let col = self.cols.get(&self.key(x_mm, y_mm))?;
        (0..col.zl.len())
            .find(|&i| col.zl[i] - 1e-9 <= z_mm && z_mm <= col.zh[i] + 1e-9)
            .map(|i| col.temp_c[i])
    }

    pub fn interface(&self, x_mm: f64, y_mm: f64, z_mm: f64) -> Option<f64> {
        let col = self.cols.get(&self.key(x_mm, y_mm))?;
        if col.zl.len() < 2 {
            return None;
        }
        let index = (1..col.zl.len()).min_by(|&i, &j| {
            (col.zl[i] - z_mm)
                .abs()
                .total_cmp(&(col.zl[j] - z_mm).abs())
        })?;
        let a = 1.0 / self.half_resistance(col, index - 1, col.temp_c[index - 1]);
        let b = 1.0 / self.half_resistance(col, index, col.temp_c[index]);
        Some((col.temp_c[index - 1] * a + col.temp_c[index] * b) / (a + b))
    }

    pub fn vitrification_substrate(&self, handles: &[Handle]) -> Option<f64> {
        let (mut total, mut weight) = (0.0, 0.0);
        for handle in handles {
            if handle.bottom_acc >= 0
                && let Some(temp) = self.acc_vit[handle.bottom_acc as usize]
            {
                total += temp * handle.share;
                weight += handle.share;
            }
        }
        (weight > 0.0).then(|| total / weight)
    }

    /// Returns (healing degree, exposed-top fluidity integral, bottom-interface fluidity integral).
    pub fn healing(&self, handles: &[Handle], plateau_pa: f64) -> (f64, f64, f64) {
        let (mut bottom, mut top, mut weight) = (0.0, 0.0, 0.0);
        for handle in handles {
            if handle.bottom_acc >= 0 {
                bottom +=
                    (self.acc_val[handle.bottom_acc as usize] - handle.bottom_start) * handle.share;
                weight += handle.share;
            }
            if handle.top_acc >= 0 {
                top += (self.acc_val[handle.top_acc as usize] - handle.top_start) * handle.share;
            }
        }
        if weight > 0.0 {
            bottom /= weight;
        }
        let degree = if weight > 0.0 {
            (PI * PI * plateau_pa / 12.0 * bottom).min(1.0).powf(0.25)
        } else {
            -1.0
        };
        (degree, top, bottom)
    }
}
