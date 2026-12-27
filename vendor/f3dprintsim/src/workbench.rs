//! Offline hotend experiments over the production heat and rheology kernels.
//! Each experiment declares its boundary conditions; no printer I/O.
use crate::physics::{
    hotend::{HotEnd, RadiusPosition as R},
    material::Material,
    rheology::{Nozzle, NozzleGeometry, Rheology, Shear, Viscosity},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::f64::consts::PI;
pub mod history;
pub mod server;

const PROFILE: &str = include_str!("../profiles/sim/q2-pla-generic.toml");
const EVIDENCE: &str = include_str!("../profiles/hotend-evidence.json");

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub wall_c: f64,
    pub flow_mm3_s: f64,
    pub nozzle_mm: f64,
    pub inlet_c: f64,
    pub heated_length_mm: f64,
    pub wall_h_w_m2k: f64,
    pub viscosity_scale: f64,
    pub compliance_scale: f64,
    pub retract_mm: f64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            wall_c: 220.,
            flow_mm3_s: 8.,
            nozzle_mm: 0.4,
            inlet_c: 25.,
            heated_length_mm: 26.,
            wall_h_w_m2k: 474.,
            viscosity_scale: 1.,
            compliance_scale: 1.,
            retract_mm: 0.8,
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        for (name, v, lo, hi) in [
            ("wall_c", self.wall_c, 160., 300.),
            ("flow_mm3_s", self.flow_mm3_s, 0., 40.),
            ("inlet_c", self.inlet_c, 15., 65.),
            ("heated_length_mm", self.heated_length_mm, 14., 36.),
            ("wall_h_w_m2k", self.wall_h_w_m2k, 250., 1500.),
            ("viscosity_scale", self.viscosity_scale, 0.25, 4.),
            ("compliance_scale", self.compliance_scale, 0.1, 3.),
            ("retract_mm", self.retract_mm, 0., 2.),
        ] {
            if !v.is_finite() || !(lo..=hi).contains(&v) {
                return Err(format!("{name} must be finite and in {lo}..{hi}"));
            }
        }
        if self.nozzle_mm != 0.4 && self.nozzle_mm != 0.6 {
            return Err("nozzle_mm must be 0.4 or 0.6".into());
        }
        Ok(())
    }
}
fn hash(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn n(v: &Value, key: &str) -> f64 {
    v[key].as_f64().expect("bundled model number")
}
struct Model {
    nozzle: Nozzle,
    reference: Nozzle,
    material: Material,
    density: f64,
    filament_area: f64,
    bore_radius: f64,
    pa: f64,
    reference_q: f64,
    reference_t: f64,
}
impl Model {
    fn new(s: &Settings) -> Self {
        let v: toml::Value = toml::from_str(PROFILE).expect("bundled profile");
        let p = serde_json::to_value(v).expect("profile JSON");
        let m = &p["material"];
        let t = &m["thermal"];
        let v = &m["viscosity"];
        let sh = &m["shear"];
        let rheology = |scale: f64| {
            Rheology::new(
                Viscosity {
                    d1_pa_s: n(v, "d1_pa_s") * scale,
                    d2_c: n(v, "d2_c"),
                    a1: n(v, "a1"),
                    a2_k: n(v, "a2_k"),
                },
                Shear {
                    power_law_index: n(sh, "power_law_index"),
                    tau_star_pa: n(sh, "tau_star_pa"),
                },
                220.,
            )
        };
        let nozzle = |d: f64, scale: f64| {
            let g = &p["nozzle"][d.to_string()];
            Nozzle::new(
                rheology(scale),
                NozzleGeometry {
                    orifice_diameter_mm: d,
                    orifice_length_mm: n(g, "orifice_length_mm"),
                    entrance_equivalent_length_mm: n(g, "entrance_equivalent_length_mm"),
                    bore_diameter_mm: n(g, "bore_diameter_mm"),
                    melt_zone_length_mm: n(g, "melt_zone_length_mm"),
                    cone_half_angle_deg: n(g, "cone_half_angle_deg"),
                },
            )
        };
        Self {
            nozzle: nozzle(s.nozzle_mm, s.viscosity_scale),
            reference: nozzle(0.4, 1.),
            material: Material::new(
                n(m, "glass_transition_c"),
                n(t, "cp_glass_25_j_kgk"),
                n(t, "cp_glass_slope_j_kgk2"),
                n(t, "cp_melt_tg_j_kgk"),
                n(t, "cp_melt_slope_j_kgk2"),
                n(t, "k_glass_w_mk"),
                n(t, "k_melt_w_mk"),
                6.,
            ),
            density: n(m, "density_kg_m3"),
            filament_area: PI * n(m, "filament_diameter_mm").powi(2) / 4.,
            bore_radius: n(&p["hotend"], "bore_radius_mm"),
            pa: n(&p["extrusion"], "pressure_advance_default_s"),
            reference_q: n(&p["extrusion"], "pressure_advance_reference_flow_mm3_s"),
            reference_t: n(&p["extrusion"], "pressure_advance_reference_temp_c"),
        }
    }
    fn hotend(&self, s: &Settings, length: f64, h: f64) -> HotEnd {
        HotEnd::new(
            length,
            self.bore_radius,
            h,
            self.material.clone(),
            self.density,
            s.inlet_c,
            0.,
            93000.,
            24,
        )
    }
    fn compliance(&self, s: &Settings) -> f64 {
        s.compliance_scale * self.pa
            / self
                .reference
                .resistance(self.reference_q * 1e-9, self.reference_t)
    }
    fn restricted_nozzle(&self, s: &Settings, fraction: f64) -> Nozzle {
        let p: toml::Value = toml::from_str(PROFILE).expect("bundled profile");
        let p = serde_json::to_value(p).expect("profile JSON");
        let g = &p["nozzle"][s.nozzle_mm.to_string()];
        Nozzle::new(
            self.nozzle.rheology.clone(),
            NozzleGeometry {
                orifice_diameter_mm: s.nozzle_mm * fraction,
                orifice_length_mm: n(g, "orifice_length_mm"),
                entrance_equivalent_length_mm: n(g, "entrance_equivalent_length_mm"),
                bore_diameter_mm: n(g, "bore_diameter_mm"),
                melt_zone_length_mm: n(g, "melt_zone_length_mm"),
                cone_half_angle_deg: n(g, "cone_half_angle_deg"),
            },
        )
    }
}
#[derive(Serialize)]
struct Point {
    flow_mm3_s: f64,
    feed_mm_s: f64,
    mean_c: f64,
    centre_c: f64,
    surface_c: f64,
    pressure_mpa: Option<f64>,
    hydraulic_force_n: Option<f64>,
    viscosity_pa_s: Option<f64>,
    apparent_shear_s: f64,
    residence_s: Option<f64>,
    heat_to_polymer_w: f64,
}
fn point(m: &Model, s: &Settings, h: &mut HotEnd, q: f64) -> Point {
    let flow = q * 1e-9;
    let mean = h.exit_temperature(flow, s.wall_c, R::Mean);
    let centre = h.exit_temperature(flow, s.wall_c, R::Centre);
    let surface = h.exit_temperature(flow, s.wall_c, R::Wall);
    // Below this exploratory liquid-model domain we still show heat transport,
    // but do not claim that Cross-WLF describes solid/partially molten extrusion.
    let pressure = (centre >= 160.).then(|| m.nozzle.pressure(flow, mean));
    let shear = m.nozzle.wall_shear_rate(flow);
    Point {
        flow_mm3_s: q,
        feed_mm_s: q / m.filament_area,
        mean_c: mean,
        centre_c: centre,
        surface_c: surface,
        pressure_mpa: pressure.map(|p| p * 1e-6),
        hydraulic_force_n: pressure.map(|p| p * m.filament_area * 1e-6),
        viscosity_pa_s: pressure.map(|_| m.nozzle.rheology.eta(shear, mean)),
        apparent_shear_s: shear,
        residence_s: (q > 0.).then(|| PI * m.bore_radius.powi(2) * s.heated_length_mm / q),
        heat_to_polymer_w: m.density * flow * m.material.enthalpy_change(s.inlet_c, mean),
    }
}

/// Backward-Euler compressed-volume balance, solved monotonically. Negative
/// storage is a refill deficit after retraction, not negative melt pressure.
/// Returns (new storage, expelled volume), both in m³.
pub fn pressure_step(
    nozzle: &Nozzle,
    stored: f64,
    input_m3: f64,
    compliance: f64,
    temp_c: f64,
    dt: f64,
) -> (f64, f64) {
    let rhs = stored + input_m3;
    if rhs <= 0. {
        return (rhs, 0.);
    }
    let (mut lo, mut hi) = (0., rhs);
    for _ in 0..60 {
        let mid = (lo + hi) * 0.5;
        if mid + dt * nozzle.flow(mid / compliance, temp_c) > rhs {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let next = (lo + hi) * 0.5;
    (next, rhs - next)
}
fn pulse(m: &Model, s: &Settings, dt: f64) -> Value {
    let c = m.compliance(s);
    let (mut stored, mut input, mut output) = (0., 0., 0.);
    let mut rows = vec![json!({"t":0.,"input":0.,"out":0.,"pressure":0.,"stored":0.})];
    let count = (8. / dt).round() as usize;
    for i in 0..count {
        let mid = (i as f64 + 0.5) * dt;
        let q = if mid < 2. || mid >= 6. {
            s.flow_mm3_s
        } else if (4.0..4.2).contains(&mid) {
            -s.retract_mm * m.filament_area / 0.2
        } else {
            0.
        };
        let amount = q * 1e-9 * dt;
        let (next, out) = pressure_step(&m.nozzle, stored, amount, c, s.wall_c, dt);
        input += amount;
        output += out;
        stored = next;
        rows.push(json!({"t":(i+1) as f64*dt,"input":q,"out":out/dt*1e9,
            "pressure":stored.max(0.)/c*1e-6,"stored":stored*1e9}));
    }
    json!({"rows":rows,"dt_s":dt,"melt_c":s.wall_c,"compliance_m3_pa":c,
        "input_mm3":input*1e9,"output_mm3":output*1e9,"stored_mm3":stored*1e9,
        "balance_error_mm3":(input-output-stored)*1e9,
        "scope":"Uniform melt held at wall temperature; manual feed, no pressure advance. Retraction creates a refill deficit. No gravity, meniscus, drive slip, cold plug, or heater dynamics."})
}
fn reference_comparison() -> Value {
    // Historical effective heat-transfer fit, retained as a comparison, NOT
    // refitted against the values displayed here. Those values are CFD outputs.
    let alpha = 8.4e-8;
    let k = 0.17;
    let rho = 1250.;
    let mut h = HotEnd::new(
        6.78e-9 / (PI * alpha) * 1000.,
        1.5,
        4.18 * k / 0.0015,
        Material::constant(k / (rho * alpha), k),
        rho,
        25.,
        0.,
        93000.,
        24,
    );
    let rows: Vec<_> = [(14.2, 199.8), (21.4, 198.6), (28.3, 196.5), (38.3, 192.1)]
        .iter()
        .map(|&(q, t)| {
            json!({"flow_mm3_s":q/3.6,"published_cfd_mean_c":t,
            "legacy_skin_c":h.exit_temperature(q/3.6*1e-9,200.,R::Skin),
            "model_mean_c":h.exit_temperature(q/3.6*1e-9,200.,R::Mean)})
        })
        .collect();
    json!({"rows":rows,"scope":"Zhang Table 2: CFD mass-weighted mean, not IR measurements. Legacy Bi=4.18 fit targeted these numbers using outer-20% skin temperature. This is a model comparison, not independent experimental validation.",
        "measured_relative_ir_drop_c":10.1,"measured_ir_flow_pair_mm3_s":[14.2/3.6,38.3/3.6]})
}

pub fn evaluate(settings: &Settings) -> Result<Value, String> {
    settings.validate()?;
    let m = Model::new(settings);
    let mut h = m.hotend(settings, settings.heated_length_mm, settings.wall_h_w_m2k);
    let selected = point(&m, settings, &mut h, settings.flow_mm3_s);
    let sweep: Vec<_> = (0..=80)
        .map(|i| point(&m, settings, &mut h, i as f64 * 0.5))
        .collect();
    let mut heatmap = vec![];
    for z in 0..40 {
        let axial = (z as f64 + 0.5) / 40.;
        let row: Vec<_> = (0..24)
            .map(|r| {
                h.temperature_at(
                    settings.flow_mm3_s * 1e-9,
                    settings.wall_c,
                    axial,
                    ((r as f64 + 0.5) / 12. - 1.).abs(),
                )
            })
            .collect();
        heatmap.push(row);
    }
    let dwell: Vec<_> = (0..=160)
        .map(|i| {
            let t = i as f64 * 0.25;
            json!({"t":t,"mean":h.temperature_after_dwell(t,settings.wall_c,R::Mean),
            "centre":h.temperature_after_dwell(t,settings.wall_c,R::Centre),
            "surface":h.temperature_after_dwell(t,settings.wall_c,R::Wall)})
        })
        .collect();
    // Four declared corners of the inherited L/h ranges. These are alternatives,
    // not a statistical confidence interval or exhaustive physical uncertainty.
    let mut sensitivities = vec![];
    for length in [14., 36.] {
        for wall_h in [250., 1500.] {
            let mut variant = settings.clone();
            variant.heated_length_mm = length;
            variant.wall_h_w_m2k = wall_h;
            let mut vh = m.hotend(&variant, length, wall_h);
            sensitivities.push(json!({"length_mm":length,"wall_h":wall_h,
            "point":point(&m,&variant,&mut vh,settings.flow_mm3_s)}));
        }
    }
    let viscosities: Vec<_> = (0..=40)
        .map(|i| {
            let shear = 20. * 10_f64.powf(i as f64 / 40.);
            json!({"shear":shear,"generic_180":m.nozzle.rheology.eta(shear,180.),
            "pla710m_180":83000.*shear.powf(-0.6)})
        })
        .collect();
    let mut warnings = vec![
        "Q2 geometry and heat transfer are transferred assumptions; this is not a calibrated Q2 or spool model.",
    ];
    if settings.wall_c > 240. {
        warnings.push("High-temperature extrapolation. Residence-dependent degradation is absent; this is not a printing-temperature recommendation.");
    }
    if selected.centre_c < 160. {
        warnings.push("The predicted centre is below the 160 C liquid-model cutoff. Pressure and force are withheld at this operating point; the heat model does not resolve a solid core or predict delivery failure.");
    }
    let sources: Value = serde_json::from_str(EVIDENCE).expect("bundled evidence");
    let kernel = concat!(
        include_str!("workbench.rs"),
        include_str!("physics/hotend.rs"),
        include_str!("physics/rheology.rs"),
        include_str!("physics/material.rs")
    );
    Ok(
        json!({"schema":"f3dprintsim/hotend-workbench/1","settings":settings,"selected":selected,
        "sweep":sweep,"heatmap":heatmap,"dwell":dwell,"pulse":pulse(&m,settings,0.01),
        "thermal_alternatives":sensitivities,"viscosity_comparison":viscosities,
        "reference_comparison":reference_comparison(),"sources":sources,"warnings":warnings,
        "identity":{"profile_sha256":hash(PROFILE),
            "kernel_sha256":hash(kernel),
            "evidence_sha256":hash(EVIDENCE),"calibrated":false},
        "assumptions":["Steady prescribed flow; no drive-force ceiling or prediction that the commanded flow is achievable.",
        "Incompressible constant-density plug flow with enthalpy-averaged properties, zero initial crystallinity and prescribed wall temperature.",
        "Pressure uses a uniformly molten nozzle at the calculated mean temperature; cone elasticity, backflow and solid-filament friction are absent.",
        "Heat soak is a separate stationary-cylinder experiment with an instantaneous wall step, not the Q2 warm-up time.",
        "Pressure transient is a separate isothermal experiment. It is not coupled to the steady-flow thermal field.",
        "Viscosity is shown at the apparent capillary shear rate, not a measured or corrected local shear rate.",
        "Hydraulic force is pressure times filament area, not total motor force or a stall prediction.",
        "Thermal alternatives vary only heated length and wall conductance; they are not confidence bounds."]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pulse_conserves_volume_and_converges_under_refinement() {
        let s = Settings::default();
        let m = Model::new(&s);
        let coarse = pulse(&m, &s, 0.01);
        let fine = pulse(&m, &s, 0.005);
        for p in [&coarse, &fine] {
            assert!(p["balance_error_mm3"].as_f64().unwrap().abs() < 1e-9);
        }
        for t in [0.1, 0.5, 2.1, 6.1, 7.0] {
            let a = &coarse["rows"][(t / 0.01_f64).round() as usize];
            let b = &fine["rows"][(t / 0.005_f64).round() as usize];
            assert!((n(a, "out") - n(b, "out")).abs() < 0.15, "time {t}");
        }
        assert!(
            n(&coarse["rows"][210], "out") > 0.,
            "pressure-driven ooze after stopping"
        );
        assert!(
            n(&coarse["rows"][450], "stored") < 0.,
            "retraction creates refill deficit"
        );
    }
}
