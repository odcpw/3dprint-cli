//! Conservative reduced hotend history. A cylindrical enthalpy finite-volume
//! field supplies the outlet temperature to a compliant pressure/flow balance.
//! This is an exploratory model, not a Q2 calibration or a free-surface solver.
use super::{EVIDENCE, Model, PROFILE, Settings, hash};
use crate::physics::{material::Material, rheology::Nozzle};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::f64::consts::PI;

const G: f64 = 9.80665;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub duration_s: f64,
    pub wall_c: f64,
    pub feed_mm3_s: f64,
    /// Effective orifice diameter divided by the unobstructed diameter.
    pub opening: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub settings: Settings,
    pub initial_c: f64,
    pub initial_pressure_mpa: f64,
    pub force_limit_n: f64,
    pub gravity: bool,
    pub surface_mn_m_at_200: f64,
    pub surface_slope_mn_m_k: f64,
    pub wetted_diameter_mm: f64,
    pub drop_factor: f64,
    pub steps: Vec<Step>,
}
impl Default for Request {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            initial_c: 220.,
            initial_pressure_mpa: 0.,
            force_limit_n: 25.,
            gravity: true,
            surface_mn_m_at_200: 26.,
            surface_slope_mn_m_k: -0.06,
            wetted_diameter_mm: 0.6,
            drop_factor: 0.7,
            steps: vec![
                Step {
                    duration_s: 8.,
                    wall_c: 220.,
                    feed_mm3_s: 8.,
                    opening: 1.,
                },
                Step {
                    duration_s: 8.,
                    wall_c: 250.,
                    feed_mm3_s: 0.,
                    opening: 1.,
                },
                Step {
                    duration_s: 8.,
                    wall_c: 280.,
                    feed_mm3_s: 0.,
                    opening: 1.,
                },
                Step {
                    duration_s: 8.,
                    wall_c: 280.,
                    feed_mm3_s: 8.,
                    opening: 1.,
                },
                Step {
                    duration_s: 8.,
                    wall_c: 220.,
                    feed_mm3_s: 8.,
                    opening: 1.,
                },
                Step {
                    duration_s: 0.2,
                    wall_c: 220.,
                    feed_mm3_s: -9.62,
                    opening: 1.,
                },
                Step {
                    duration_s: 4.8,
                    wall_c: 220.,
                    feed_mm3_s: 0.,
                    opening: 1.,
                },
            ],
        }
    }
}
fn range(name: &str, x: f64, lo: f64, hi: f64) -> Result<(), String> {
    if !x.is_finite() || !(lo..=hi).contains(&x) {
        Err(format!("{name} must be finite and in {lo}..{hi}"))
    } else {
        Ok(())
    }
}
impl Request {
    fn gamma(&self, temp: f64) -> f64 {
        if self.surface_mn_m_at_200 == 0. {
            0.
        } else {
            (self.surface_mn_m_at_200 + self.surface_slope_mn_m_k * (temp - 200.)).max(0.) * 1e-3
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        self.settings.validate()?;
        for (name, x, lo, hi) in [
            ("initial_c", self.initial_c, 25., 300.),
            ("initial_pressure_mpa", self.initial_pressure_mpa, 0., 30.),
            ("force_limit_n", self.force_limit_n, 0.5, 80.),
            ("surface_mn_m_at_200", self.surface_mn_m_at_200, 0., 45.),
            ("surface_slope_mn_m_k", self.surface_slope_mn_m_k, -0.1, 0.),
            ("wetted_diameter_mm", self.wetted_diameter_mm, 0.2, 3.),
            ("drop_factor", self.drop_factor, 0.3, 1.),
        ] {
            range(name, x, lo, hi)?;
        }
        if self.steps.is_empty() || self.steps.len() > 16 {
            return Err("Use 1..16 sequence steps".into());
        }
        let mut duration = 0.;
        for s in &self.steps {
            range("duration_s", s.duration_s, 0.1, 60.)?;
            range("step wall_c", s.wall_c, 25., 300.)?;
            range("feed_mm3_s", s.feed_mm3_s, -20., 40.)?;
            if s.opening != 0. {
                range(
                    "opening (diameter fraction, or 0 for sealed)",
                    s.opening,
                    0.25,
                    1.,
                )?;
            }
            duration += s.duration_s;
        }
        if duration > 120. {
            return Err("Sequence must be at most 120 seconds".into());
        }
        if self.initial_pressure_mpa * PI * 1.75_f64.powi(2) / 4. > self.force_limit_n {
            return Err("Initial hydraulic force exceeds the selected force ceiling".into());
        }
        Ok(())
    }
}

/// Annular radial cells, axial plug transport, insulated axis, prescribed Robin
/// wall. Compliance changes reference mass uniformly; geometry remains fixed.
/// Shared face fluxes conserve mass and advected enthalpy even during retraction.
struct Field {
    nz: usize,
    nr: usize,
    dr: f64,
    dz: f64,
    radius: f64,
    volumes: Vec<f64>,
    weights: Vec<f64>,
    h: Vec<f64>,
    material: Material,
    rho: f64,
    volume: f64,
}
impl Field {
    fn new(m: &Model, s: &Settings, initial: f64, nz: usize, nr: usize) -> Self {
        let radius = m.bore_radius * 1e-3;
        let dz = s.heated_length_mm * 1e-3 / nz as f64;
        let dr = radius / nr as f64;
        let weights: Vec<_> = (0..nr)
            .map(|j| ((j + 1).pow(2) - j.pow(2)) as f64 / (nr * nr) as f64)
            .collect();
        let volume = PI * radius * radius * dz * nz as f64;
        let volumes = weights.iter().map(|w| volume * w / nz as f64).collect();
        Self {
            nz,
            nr,
            dr,
            dz,
            radius,
            volumes,
            weights,
            h: vec![m.material.enthalpy(initial); nz * nr],
            material: m.material.clone(),
            rho: m.density,
            volume,
        }
    }
    fn temperatures(&self) -> Vec<f64> {
        self.h
            .iter()
            .map(|&h| self.material.temperature_of_enthalpy(h))
            .collect()
    }
    fn energy(&self, stored: f64) -> f64 {
        self.h
            .iter()
            .enumerate()
            .map(|(i, h)| h * self.rho * self.volumes[i % self.nr] * (1. + stored / self.volume))
            .sum()
    }
    fn exit(&self) -> (f64, f64) {
        let start = (self.nz - 1) * self.nr;
        let h: f64 = self.h[start..]
            .iter()
            .zip(&self.weights)
            .map(|(h, w)| h * w)
            .sum();
        (
            self.material.temperature_of_enthalpy(h),
            self.material.temperature_of_enthalpy(self.h[start]),
        )
    }
    /// Returns integrated wall heat and signed advected enthalpy in joules.
    fn advance(
        &mut self,
        old: f64,
        new: f64,
        qin: f64,
        qout: f64,
        wall: f64,
        inlet: f64,
        conductance: f64,
        dt: f64,
    ) -> (f64, f64) {
        let temp = self.temperatures();
        let mut delta = vec![0.; self.h.len()];
        let inlet_h = self.material.enthalpy(inlet);
        let (mut wall_j, mut adv_j) = (0., 0.);
        for j in 0..self.nr {
            for z in 0..=self.nz {
                // Uniform reference-volume dilation gives a linear axial flux.
                let q = (qin + (qout - qin) * z as f64 / self.nz as f64) * self.weights[j];
                let hu = if q >= 0. {
                    if z == 0 {
                        inlet_h
                    } else {
                        self.h[(z - 1) * self.nr + j]
                    }
                } else if z == self.nz {
                    self.h[(self.nz - 1) * self.nr + j]
                } else {
                    self.h[z * self.nr + j]
                };
                let joules = dt * self.rho * q * hu;
                if z > 0 {
                    delta[(z - 1) * self.nr + j] -= joules;
                } else {
                    adv_j += joules;
                }
                if z < self.nz {
                    delta[z * self.nr + j] += joules;
                } else {
                    adv_j -= joules;
                }
            }
        }
        for z in 0..self.nz {
            for j in 0..self.nr - 1 {
                let a = z * self.nr + j;
                let b = a + 1;
                let ka = self.material.conductivity(temp[a]);
                let kb = self.material.conductivity(temp[b]);
                let k = 2. * ka * kb / (ka + kb);
                let heat = dt * k * 2. * PI * (j + 1) as f64 * self.dr * self.dz / self.dr
                    * (temp[b] - temp[a]);
                delta[a] += heat;
                delta[b] -= heat;
            }
            let i = (z + 1) * self.nr - 1;
            let k = self.material.conductivity(temp[i]);
            let wall_g = 2. * PI * self.radius * self.dz / (1. / conductance + self.dr / (2. * k));
            let heat = dt * wall_g * (wall - temp[i]);
            delta[i] += heat;
            wall_j += heat;
        }
        for (i, h) in self.h.iter_mut().enumerate() {
            let base = self.rho * self.volumes[i % self.nr];
            *h = (*h * base * (1. + old / self.volume) + delta[i])
                / (base * (1. + new / self.volume));
        }
        (wall_j, adv_j)
    }
}

/// Spherical-cap threshold 2 gamma/r. No contact-angle or dynamic-neck solution.
pub fn capillary_pressure(gamma_n_m: f64, diameter_m: f64) -> f64 {
    4. * gamma_n_m / diameter_m
}
/// Quasi-static force balance with an explicitly assumed correction factor.
pub fn drop_volume(gamma_n_m: f64, wetted_diameter_m: f64, density: f64, factor: f64) -> f64 {
    factor * PI * wetted_diameter_m * gamma_n_m / (density * G)
}
struct Flow<'a> {
    nozzle: &'a Nozzle,
    c: f64,
    temp: f64,
    head: f64,
    cap: f64,
    allowed: bool,
}
impl Flow<'_> {
    fn q(&self, v: f64) -> f64 {
        if self.allowed {
            self.nozzle
                .flow((v / self.c + self.head - self.cap).max(0.), self.temp)
        } else {
            0.
        }
    }
    fn step(&self, stored: f64, command: f64, dt: f64, lower: f64, upper: f64) -> (f64, f64, f64) {
        let rhs = stored + command * dt;
        let mut lo = rhs.min(self.c * (self.cap - self.head));
        let mut hi = rhs;
        for _ in 0..48 {
            let mid = (lo + hi) * 0.5;
            if mid + dt * self.q(mid) > rhs {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let raw = (lo + hi) * 0.5;
        let next = raw.clamp(lower, upper);
        let out = self.q(next) * dt;
        let accepted = (next + out - stored) / dt;
        (next, out, accepted)
    }
}

pub fn evaluate(request: &Request) -> Result<Value, String> {
    run(request, 18, 6, 0.01)
}

fn run(r: &Request, nz: usize, nr: usize, dt_max: f64) -> Result<Value, String> {
    r.validate()?;
    let m = Model::new(&r.settings);
    let mut field = Field::new(&m, &r.settings, r.initial_c, nz, nr);
    let c = m.compliance(&r.settings);
    let mut stored = r.initial_pressure_mpa * 1e6 * c;
    let initial_stored = stored;
    let initial_energy = field.energy(stored);
    let upper = r.force_limit_n / (m.filament_area * 1e-6) * c;
    let lower = -0.08 * field.volume;
    let head = if r.gravity {
        m.density * G * r.settings.heated_length_mm * 1e-3
    } else {
        0.
    };
    let (mut t, mut wall_j, mut adv_j, mut fed, mut out, mut command_total) =
        (0., 0., 0., 0., 0., 0.);
    let (mut drop, mut detached, mut drops) = (0., 0., 0_u64);
    let (mut cold_time, mut limited_time, mut iterations) = (0., 0., 0_usize);
    let mut rows = vec![];
    let mut events = vec![];
    let mut max_balance: f64 = 0.;
    let mut max_energy_error: f64 = 0.;
    let mut next_sample = 0.;
    let mut max_inventory_fraction = stored.abs() / field.volume;
    // Initial sample carries the first command but no historical flow.
    let frame = |t: f64,
                 step: usize,
                 wall: f64,
                 command: f64,
                 accepted: f64,
                 flow: f64,
                 stored: f64,
                 field: &Field,
                 drop: f64,
                 drops: u64,
                 out: f64,
                 cap: f64,
                 cold: bool| {
        let (mean, core) = field.exit();
        json!({"t":t,"step":step,"wall_c":wall,"command":command,"accepted":accepted,
            "out":flow,"mean_c":mean,"core_c":core,"pressure_mpa":stored/c*1e-6,
            "stored_mm3":stored*1e9,"output_mm3":out*1e9,"drop_mm3":drop*1e9,"drops":drops,
            "capillary_pa":cap,"gravity_pa":head,"liquid_model_limited":cold,
            "field_c":field.temperatures()})
    };
    let initial_diameter = r.settings.nozzle_mm
        * 1e-3
        * if r.steps[0].opening > 0. {
            r.steps[0].opening
        } else {
            1.
        };
    rows.push(frame(
        0.,
        0,
        r.steps[0].wall_c,
        r.steps[0].feed_mm3_s,
        0.,
        0.,
        stored,
        &field,
        drop,
        drops,
        out,
        capillary_pressure(r.gamma(r.initial_c), initial_diameter),
        r.initial_c < 160.,
    ));
    for (si, step) in r.steps.iter().enumerate() {
        let start = t;
        let end = t + step.duration_s;
        let nozzle = if step.opening > 0. {
            m.restricted_nozzle(&r.settings, step.opening)
        } else {
            m.nozzle.clone()
        };
        events.push(json!({"start_s":start,"end_s":end,"wall_c":step.wall_c,"feed_mm3_s":step.feed_mm3_s,"opening":step.opening}));
        while t < end - 1e-10 {
            let (mean, core) = field.exit();
            let cold = core < 160.;
            // RSC 2018 Table 5 is an extrapolated estimate, not Q2 melt data.
            let gamma = r.gamma(mean);
            let cap = capillary_pressure(gamma, 2. * nozzle.radius_m);
            let flow = Flow {
                nozzle: &nozzle,
                c,
                temp: mean,
                head,
                cap,
                allowed: !cold && step.opening > 0.,
            };
            let mut dt = dt_max.min(0.01 * (6. / nr as f64).powi(2)).min(end - t);
            let command = step.feed_mm3_s * 1e-9;
            let mut result = flow.step(stored, command, dt, lower, upper);
            // Limit advected fraction of each axial cell; thermal explicit step
            // is separately bounded above for the permitted k, cp and grid.
            for _ in 0..12 {
                let rate = result.2.abs().max(result.1 / dt);
                let stable =
                    0.2 * (field.volume + stored.min(result.0)) / nz as f64 / rate.max(1e-20);
                if dt <= stable {
                    break;
                }
                dt = stable;
                result = flow.step(stored, command, dt, lower, upper);
            }
            let (next, amount, accepted) = result;
            let (wj, aj) = field.advance(
                stored,
                next,
                accepted,
                amount / dt,
                step.wall_c,
                r.settings.inlet_c,
                r.settings.wall_h_w_m2k,
                dt,
            );
            stored = next;
            max_inventory_fraction = max_inventory_fraction.max(stored.abs() / field.volume);
            wall_j += wj;
            adv_j += aj;
            fed += accepted * dt;
            out += amount;
            command_total += command * dt;
            drop += amount;
            if r.gravity && gamma > 0. {
                let critical =
                    drop_volume(gamma, r.wetted_diameter_mm * 1e-3, m.density, r.drop_factor);
                let count = (drop / critical).floor() as u64;
                drops += count;
                detached += count as f64 * critical;
                drop -= count as f64 * critical;
            }
            if cold {
                cold_time += dt;
            }
            if (accepted - command).abs() > 1e-12 {
                limited_time += dt;
            }
            t += dt;
            iterations += 1;
            max_balance = max_balance.max((initial_stored + fed - out - stored).abs() * 1e9);
            max_energy_error = max_energy_error
                .max((field.energy(stored) - initial_energy - wall_j - adv_j).abs());
            if iterations > 200_000 {
                return Err(
                    "Sequence exceeded the numerical step budget; reduce duration or force".into(),
                );
            }
            if !stored.is_finite()
                || field
                    .temperatures()
                    .iter()
                    .any(|v| !v.is_finite() || *v < 0. || *v > 330.)
            {
                return Err("Thermal state left the supported numerical domain".into());
            }
            if t - start <= 0.2 + 1e-10 || t >= next_sample - 1e-10 || t >= end - 1e-10 {
                rows.push(frame(
                    t,
                    si,
                    step.wall_c,
                    step.feed_mm3_s,
                    accepted * 1e9,
                    amount / dt * 1e9,
                    stored,
                    &field,
                    drop,
                    drops,
                    out,
                    cap,
                    cold,
                ));
                next_sample = t + 0.2;
            }
        }
    }
    let mut warnings = vec![
        "Exploratory Q2-class geometry and generic PLA. Predictions are not physical validation.",
    ];
    if cold_time > 0. {
        warnings.push("The exit core crossed below 160 C. Outlet flow was held at zero outside the liquid model; this threshold is not a prediction of a cold plug or its release.");
    }
    if limited_time > 0. {
        warnings.push("Some commanded motion was not accepted by the assumed hydraulic-force or refill-volume limit. Neither limit is a measured Q2 drive characteristic.");
    }
    if max_inventory_fraction > 0.1 {
        warnings.push("Stored inventory changed by more than 10 percent of the reference bore volume. Fixed geometry and linear compliance are especially uncertain in this scenario.");
    }
    if r.steps.iter().any(|s| s.wall_c > 240.) {
        warnings.push("Above 240 C: material extrapolation, no degradation kinetics. These settings are simulation scenarios, not operating advice.");
    }
    let sources: Value = serde_json::from_str(EVIDENCE).expect("bundled sources");
    Ok(
        json!({"schema":"f3dprintsim/hotend-history/1","request":r,"rows":rows,"events":events,
        "grid":{"axial":nz,"radial":nr,"radius_mm":m.bore_radius,"length_mm":r.settings.heated_length_mm},
        "summary":{"duration_s":t,"commanded_net_mm3":command_total*1e9,"accepted_net_mm3":fed*1e9,
            "output_mm3":out*1e9,"stored_mm3":stored*1e9,"initial_stored_mm3":initial_stored*1e9,
            "drop_mm3":drop*1e9,"detached_mm3":detached*1e9,"drops":drops,
            "mass_balance_max_mm3":max_balance,"enthalpy_balance_max_j":max_energy_error,
            "initial_polymer_j":initial_energy,"final_polymer_j":field.energy(stored),"wall_heat_j":wall_j,"advected_net_j":adv_j,
            "liquid_model_limited_s":cold_time,"feed_limited_s":limited_time,"steps":iterations,
            "max_inventory_fraction":max_inventory_fraction},
        "warnings":warnings,"sources":sources,
        "maturity":{
            "thermal_history":{"level":"L0","scope":"Conservative reduced field; numerical checks only; Q2 transfer unmeasured"},
            "pressure_history":{"level":"L0","scope":"Effective compliant inventory and viscous nozzle; assumed hydraulic ceiling"},
            "dripping":{"level":"L0","scope":"Pinned-meniscus and corrected Tate scales; no dynamic strand breakup"},
            "obstruction":{"level":"L0","scope":"Imposed equivalent opening and release events; no predicted clog fracture"}
        },
        "identity":{"profile_sha256":hash(PROFILE),"evidence_sha256":hash(EVIDENCE),
            "kernel_sha256":hash(concat!(include_str!("history.rs"),include_str!("../workbench.rs"),include_str!("../physics/material.rs"),include_str!("../physics/rheology.rs"))),"calibrated":false},
        "assumptions":[
            "Wall temperature is prescribed at each event, not a heater setpoint with measured PID lag.",
            "Axisymmetric annular finite volumes, radial conduction and upwind axial transport; no axial conduction, crystallization or latent heat.",
            "Effective compliance stores reference material volume uniformly in a fixed bore. Thermal mass changes with that inventory; no resolved elastic geometry or reverse nozzle flow.",
            "Signed stored volume represents pressure when positive, refill deficit after retraction when negative. Slight negative pressure can balance hydrostatic head; there is no unlimited vented gravity reservoir.",
            "Enthalpy accounting includes polymer storage, wall heat and inlet/outlet transport; pressure work, viscous heating, thermal expansion and surface energy are omitted. This is not a full thermodynamic first-law closure.",
            "Nozzle pressure uses uniform exit-mean temperature and viscous flow. The 160 C core cutoff is an explicit domain guard, not a solid-melt transition law.",
            "Feed-force ceiling is assumed hydraulic force; gear friction, buckling, elastic entrance losses and backflow are absent. Retraction deficit is capped at 8 percent of reference bore inventory.",
            "Capillary resistance uses a pinned hemispherical meniscus, 4 gamma/diameter. Droplet detachment uses a corrected Tate force balance; dynamic necking, viscoelastic strands, cooling, contact-angle hysteresis and wetting evolution are absent.",
            "Opening events impose equivalent circular orifice geometry. Release times are user inputs, never a predicted clog fracture.",
            "Surface tension defaults to the RSC 2018 extrapolated PLA estimate at 200 C with its stated slope. It is not a measured universal PLA law; varying 20–45 mN/m explores model sensitivity."
        ]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn number(v: &Value, k: &str) -> f64 {
        v[k].as_f64().unwrap()
    }
    fn constant_request(t: f64, q: f64, duration: f64) -> Request {
        Request {
            initial_c: t,
            gravity: false,
            surface_mn_m_at_200: 0.,
            steps: vec![Step {
                duration_s: duration,
                wall_c: t,
                feed_mm3_s: q,
                opening: 1.,
            }],
            ..Request::default()
        }
    }
    #[test]
    fn history_conserves_inventory_enthalpy_and_drop_volume() {
        let v = evaluate(&Request::default()).unwrap();
        let s = &v["summary"];
        assert!(number(s, "mass_balance_max_mm3") < 1e-8);
        assert!(number(s, "enthalpy_balance_max_j") < 1e-8);
        assert!(
            (number(s, "output_mm3") - number(s, "drop_mm3") - number(s, "detached_mm3")).abs()
                < 1e-8
        );
        assert!(number(s, "output_mm3") > 100.);
        assert!(s["drops"].as_u64().unwrap() > 0);
        assert!(
            v["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| number(r, "command") == 0. && number(r, "out") > 0.01)
        );
    }
    #[test]
    fn uniform_equilibrium_no_input_and_no_pressure_cannot_create_flow() {
        let v = evaluate(&constant_request(220., 0., 3.)).unwrap();
        for row in v["rows"].as_array().unwrap() {
            assert!((number(row, "mean_c") - 220.).abs() < 1e-8);
            assert!(number(row, "out").abs() < 1e-9);
        }
        assert!(number(&v["summary"], "wall_heat_j").abs() < 1e-8);
    }
    #[test]
    fn sealed_opening_builds_pressure_at_force_limit_then_releases() {
        let mut r = constant_request(220., 8., 3.);
        r.steps[0].opening = 0.;
        r.steps.push(Step {
            duration_s: 2.,
            wall_c: 220.,
            feed_mm3_s: 0.,
            opening: 1.,
        });
        let v = evaluate(&r).unwrap();
        let rows = v["rows"].as_array().unwrap();
        assert!(
            rows.iter()
                .filter(|v| number(v, "t") <= 3.)
                .all(|v| number(v, "out") == 0.)
        );
        assert!(
            rows.iter()
                .all(|v| number(v, "pressure_mpa") * PI * 1.75_f64.powi(2) / 4.
                    <= r.force_limit_n + 1e-8)
        );
        assert!(number(&v["summary"], "feed_limited_s") > 1.);
        assert!(
            rows.iter()
                .any(|v| number(v, "t") > 3. && number(v, "out") > 8.)
        );
    }
    #[test]
    fn coupled_history_converges_and_heat_soak_matches_cylinder_solution() {
        let r = constant_request(240., 8., 12.);
        let a = run(&r, 18, 6, 0.01).unwrap();
        let b = run(&r, 36, 12, 0.005).unwrap();
        let last = |v: &Value, k: &str| number(v["rows"].as_array().unwrap().last().unwrap(), k);
        assert!((last(&a, "mean_c") - last(&b, "mean_c")).abs() < 4.);
        assert!(
            (number(&a["summary"], "output_mm3") - number(&b["summary"], "output_mm3")).abs() < 1.
        );
        let m = Model::new(&r.settings);
        let mut f = Field::new(&m, &r.settings, 25., 1, 24);
        f.material = Material::constant(1800., 0.17);
        f.h.fill(f.material.enthalpy(25.));
        for _ in 0..20_000 {
            f.advance(0., 0., 0., 0., 220., 25., 474., 0.0005);
        }
        let mut hot = crate::physics::hotend::HotEnd::new(
            26.,
            m.bore_radius,
            474.,
            f.material.clone(),
            m.density,
            25.,
            0.,
            93000.,
            40,
        );
        let mean =
            hot.temperature_after_dwell(10., 220., crate::physics::hotend::RadiusPosition::Mean);
        assert!(
            (f.exit().0 - mean).abs() < 0.3,
            "FV {} vs cylinder {mean}",
            f.exit().0
        );
    }
    #[test]
    fn capillary_gravity_and_drop_limits_have_correct_scales() {
        assert!((capillary_pressure(0.026, 0.0004) - 260.).abs() < 1e-10);
        let v = drop_volume(0.026, 0.0006, 1240., 0.7);
        assert!((v * 1240. * G - 0.7 * PI * 0.0006 * 0.026).abs() < 1e-15);
        let mut r = constant_request(220., 0., 5.);
        r.gravity = true;
        r.surface_mn_m_at_200 = 45.;
        let blocked = evaluate(&r).unwrap();
        assert!(number(&blocked["summary"], "output_mm3").abs() < 1e-8);
        r.surface_mn_m_at_200 = 0.;
        let drainage = evaluate(&r).unwrap();
        assert!(number(&drainage["summary"], "output_mm3") > 0.);
        assert!(
            number(&drainage["summary"], "output_mm3") < 0.01,
            "closed upstream cannot be an infinite reservoir"
        );
    }
    #[test]
    fn cold_domain_and_retraction_remain_explicit_and_conservative() {
        let mut r = constant_request(25., 0., 1.);
        r.steps[0].feed_mm3_s = -20.;
        let v = evaluate(&r).unwrap();
        assert!(number(&v["summary"], "liquid_model_limited_s") > 0.9);
        assert!(number(&v["summary"], "feed_limited_s") > 0.);
        assert!(number(&v["summary"], "output_mm3") == 0.);
        assert!(number(&v["summary"], "mass_balance_max_mm3") < 1e-8);
        assert!(number(&v["summary"], "enthalpy_balance_max_j") < 1e-8);
        let mut bad = Request::default();
        bad.steps[0].duration_s = f64::NAN;
        assert!(evaluate(&bad).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"initial_kelvin":300}"#).is_err());
    }
}
