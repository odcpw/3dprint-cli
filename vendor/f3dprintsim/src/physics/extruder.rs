//! Pressure advance, melt storage and outlet temperature during one tool's moves.

use super::hotend::{HotEnd, RadiusPosition};
use super::motion::Phase;
use super::pressure_advance::Command;
use super::rheology::Nozzle;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct ExtruderMachine {
    pub pressure_advance_reference_flow_mm3_s: f64,
    pub pressure_advance_reference_temp_c: f64,
    pub pressure_advance_default_s: f64,
    pub melt_path_compliance_m3_pa: Option<f64>,
    pub melt_capacity_mm3_s: f64,
    pub melt_limit_drop_c: f64,
    pub melt_zone_volume_mm3: f64,
    pub delayed_compliance_ratio: f64,
    pub storage_relaxation_s: f64,
}

#[derive(Clone, Debug)]
pub struct Extruder {
    pub nozzle: Nozzle,
    pub hotend: Option<HotEnd>,
    pub area_m2: f64,
    pub pa_s: f64,
    pub pa_source: String,
    pub ambient_c: f64,
    pub compliance_m3_pa: f64,
    pub compliance_source: String,
    rho_cp: f64,
    capacity_m3_s: f64,
    melt_limit_drop_c: f64,
    melt_zone_m3: f64,
    pub stored_m3: f64,
    pub temp_c: Option<f64>,
    pub flow_avg_m3_s: f64,
    pub setpoint_c: Option<f64>,
    pub e_rate_m_s: f64,
    pub max_pressure_pa: f64,
    delayed_compliance: f64,
    relaxation_s: f64,
    pub delayed_m3: f64,
    /// Offline planned motor trajectory. None retains the legacy unsmoothed law.
    pub command: Option<Arc<Command>>,
    pub command_time_s: f64,
    pub command_max_step_s: f64,
}

impl Extruder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        nozzle: Nozzle,
        machine: ExtruderMachine,
        density_kg_m3: f64,
        specific_heat_j_kgk: f64,
        filament_area_mm2: f64,
        pressure_advance_s: f64,
        ambient_c: f64,
        reference_flow_mm3_s: Option<f64>,
        reference_nozzle: Option<&Nozzle>,
    ) -> Self {
        let reference_flow =
            reference_flow_mm3_s.unwrap_or(machine.pressure_advance_reference_flow_mm3_s) * 1e-9;
        let (compliance, source) =
            if let Some(value) = machine.melt_path_compliance_m3_pa.filter(|v| *v != 0.0) {
                (value, "model".to_string())
            } else {
                let tuned_on = reference_nozzle.unwrap_or(&nozzle);
                let basis = machine.pressure_advance_default_s;
                (
                    basis
                        / tuned_on
                            .resistance(reference_flow, machine.pressure_advance_reference_temp_c),
                    format!(
                        "derived: vendor PA {basis} s exact at {} mm3/s, {} degC",
                        reference_flow * 1e9,
                        machine.pressure_advance_reference_temp_c
                    ),
                )
            };
        Self {
            nozzle,
            hotend: None,
            area_m2: filament_area_mm2 * 1e-6,
            pa_s: pressure_advance_s,
            pa_source: String::new(),
            ambient_c,
            compliance_m3_pa: compliance,
            compliance_source: source,
            rho_cp: density_kg_m3 * specific_heat_j_kgk,
            capacity_m3_s: machine.melt_capacity_mm3_s * 1e-9,
            melt_limit_drop_c: machine.melt_limit_drop_c,
            melt_zone_m3: machine.melt_zone_volume_mm3 * 1e-9,
            stored_m3: 0.0,
            temp_c: None,
            flow_avg_m3_s: 0.0,
            setpoint_c: None,
            e_rate_m_s: 0.0,
            max_pressure_pa: 0.0,
            delayed_compliance: compliance * machine.delayed_compliance_ratio,
            relaxation_s: machine.storage_relaxation_s,
            delayed_m3: 0.0,
            command: None,
            command_time_s: 0.,
            command_max_step_s: 0.0025,
        }
    }

    fn heat_conductance(&self, setpoint_c: f64) -> f64 {
        let spread = (setpoint_c - self.ambient_c).max(self.melt_limit_drop_c + 1.0);
        -self.rho_cp * self.capacity_m3_s * (self.melt_limit_drop_c / spread).ln()
    }

    pub fn outlet_temperature(&mut self, flow_m3_s: f64, setpoint_c: f64) -> f64 {
        if flow_m3_s <= 1e-15 {
            return setpoint_c;
        }
        if let Some(hotend) = &mut self.hotend {
            return hotend.exit_temperature(flow_m3_s, setpoint_c, RadiusPosition::Mean);
        }
        let spread = setpoint_c - self.ambient_c;
        setpoint_c - spread * (-self.heat_conductance(setpoint_c) / (self.rho_cp * flow_m3_s)).exp()
    }

    pub fn pressure(&self) -> f64 {
        (self.stored_m3 - self.delayed_m3).max(0.0) / self.compliance_m3_pa
    }

    pub fn time_constant(&self) -> f64 {
        let temp = self.temp_c.unwrap_or(220.0);
        let flow = self.nozzle.flow(self.pressure(), temp).max(1e-11);
        let p1 = self.nozzle.pressure(flow, temp);
        let p2 = self.nozzle.pressure(flow * 1.05, temp);
        let slope = if p2 > p1 {
            (p2 - p1) / (0.05 * flow)
        } else {
            self.nozzle.resistance(flow, temp)
        };
        self.compliance_m3_pa * slope
    }

    fn impulse(&mut self, new_rate_m_s: f64) {
        if self.pa_s != 0.0 {
            self.stored_m3 += self.area_m2 * self.pa_s * (new_rate_m_s - self.e_rate_m_s);
        }
        self.e_rate_m_s = new_rate_m_s;
    }

    pub fn run(
        &mut self,
        phases: &[Phase],
        e_per_mm: f64,
        setpoint_c: f64,
        eligible: bool,
    ) -> (Vec<(f64, f64)>, f64) {
        if setpoint_c != 0.0 && self.setpoint_c != Some(setpoint_c) {
            self.setpoint_c = Some(setpoint_c);
            if self.temp_c.is_none() {
                self.temp_c = Some(setpoint_c);
            }
        }
        let setpoint = self.setpoint_c.unwrap_or(220.0);
        if self.temp_c.is_none() {
            self.temp_c = Some(setpoint);
        }
        let mut samples = vec![(0.0, 0.0)];
        let (mut time, mut volume) = (0.0, 0.0);
        let (mut weighted_temp, mut total_time) = (0.0, 0.0);
        for phase in phases {
            let duration = phase.seconds;
            let accel = if duration > 0.0 {
                (phase.exit_mm_s - phase.entry_mm_s) / duration
            } else {
                0.0
            };
            let rate_start = e_per_mm * phase.entry_mm_s * 1e-3;
            if self.command.is_some() {
                // PA is already in the planned position; do not add an impulse.
            } else if eligible {
                self.impulse(rate_start);
            } else if self.e_rate_m_s != 0.0 {
                self.impulse(0.0);
            }
            let mut elapsed = 0.0;
            while elapsed < duration - 1e-12 {
                let tau = self.time_constant().max(1e-4);
                let mut dt = (duration - elapsed).min(0.25 * tau).min(0.02).min(
                    if self.delayed_compliance != 0.0 {
                        0.2 * self.relaxation_s
                    } else {
                        0.02
                    },
                );
                if let Some(command) = &self.command {
                    dt = dt.min(self.command_max_step_s);
                    let window = command.window_at(self.command_time_s + time);
                    if window > 0. {
                        dt = dt.min(window / 12.);
                    }
                }
                let mid = elapsed + dt / 2.0;
                let rate_mid = e_per_mm * (phase.entry_mm_s + accel * mid) * 1e-3;
                let pa_term = if eligible && self.pa_s != 0.0 {
                    self.pa_s * e_per_mm * accel * 1e-3
                } else {
                    0.0
                };
                let flow_in = if let Some(command) = &self.command {
                    let t = self.command_time_s + time;
                    // Exact commanded displacement over this substep. Its
                    // symmetric lookahead includes neighbouring G-code moves.
                    self.area_m2 * 1e-3 * (command.position(t + dt) - command.position(t)) / dt
                } else {
                    self.area_m2 * (rate_mid + pa_term)
                };
                let temp = self.temp_c.unwrap();
                let out_start = self.nozzle.flow(self.pressure(), temp);
                let delayed_rate = if self.delayed_compliance != 0.0 {
                    (self.delayed_compliance * self.pressure() - self.delayed_m3)
                        / self.relaxation_s
                } else {
                    0.0
                };
                let half = self.stored_m3 + (flow_in - out_start) * dt / 2.0;
                let delayed_half = self.delayed_m3 + delayed_rate * dt / 2.0;
                let half_pressure = (half - delayed_half).max(0.0) / self.compliance_m3_pa;
                let out_mid = self.nozzle.flow(half_pressure, temp);
                self.stored_m3 += (flow_in - out_mid) * dt;
                if self.delayed_compliance != 0.0 {
                    self.delayed_m3 += (self.delayed_compliance * half_pressure - delayed_half)
                        / self.relaxation_s
                        * dt;
                }
                volume += out_mid * dt * 1e9;
                self.max_pressure_pa = self.max_pressure_pa.max(self.pressure());
                self.flow_avg_m3_s += (out_mid - self.flow_avg_m3_s)
                    * (dt * out_mid.max(1e-12) / self.melt_zone_m3 + dt / 5.0).min(1.0);
                let target = self.outlet_temperature(self.flow_avg_m3_s, setpoint);
                let next_temp = temp + (target - temp) * (dt / 0.5).min(1.0);
                self.temp_c = Some(next_temp);
                weighted_temp += next_temp * dt;
                total_time += dt;
                elapsed += dt;
                time += dt;
                samples.push((time, volume));
            }
            if eligible {
                self.e_rate_m_s = e_per_mm * phase.exit_mm_s * 1e-3;
            }
        }
        let mean = if total_time > 0.0 {
            weighted_temp / total_time
        } else {
            self.temp_c.unwrap_or(setpoint)
        };
        (samples, mean)
    }

    pub fn pulse(&mut self, e_mm: f64, duration_s: f64, setpoint_c: f64) -> (Vec<(f64, f64)>, f64) {
        if duration_s <= 0.0 {
            self.stored_m3 += self.area_m2 * e_mm * 1e-3;
            return (vec![(0.0, 0.0)], self.temp_c.unwrap_or(setpoint_c));
        }
        let velocity = e_mm / duration_s;
        self.run(
            &[Phase {
                seconds: duration_s,
                entry_mm_s: velocity,
                exit_mm_s: velocity,
                distance_mm: e_mm.abs(),
            }],
            1.0,
            setpoint_c,
            false,
        )
    }
}

pub fn volume_between(samples: &[(f64, f64)], start_s: f64, end_s: f64) -> f64 {
    (cumulative(samples, end_s) - cumulative(samples, start_s)).max(0.0)
}

pub fn cumulative(samples: &[(f64, f64)], seconds: f64) -> f64 {
    if seconds <= samples[0].0 {
        return samples[0].1;
    }
    let mut lo = 0;
    let mut hi = samples.len() - 1;
    if seconds >= samples[hi].0 {
        return samples[hi].1;
    }
    while hi - lo > 1 {
        let middle = (lo + hi) / 2;
        if samples[middle].0 <= seconds {
            lo = middle;
        } else {
            hi = middle;
        }
    }
    let (ta, va) = samples[lo];
    let (tb, vb) = samples[hi];
    if tb > ta {
        va + (vb - va) * (seconds - ta) / (tb - ta)
    } else {
        vb
    }
}
