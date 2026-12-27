//! Reproducible offline diagnostic for supported viscous material redistribution.
//! This does not replace G-code deposition or claim whole-object melt mechanics.

use crate::{
    physics::layered_patch::LayeredPatch,
    physics::material_patch::{Config, Patch},
    sim_engine::engine,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{f64::consts::TAU, fs, path::Path};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub thermal_model: String,
    pub vertical_cells: usize,
    pub nx: usize,
    pub ny: usize,
    pub dx_mm: f64,
    pub dy_mm: f64,
    pub duration_s: f64,
    pub sample_s: f64,
    pub max_step_s: f64,
    pub bed_c: f64,
    pub ambient_c: f64,
    pub radiant_c: Option<f64>,
    pub emissivity: Option<f64>,
    pub initial_c: f64,
    pub mean_height_mm: f64,
    pub amplitude_mm: f64,
    pub wavelength_mm: f64,
    pub gravity_m_s2: f64,
    /// None uses the same generic PLA profile as the print engine.
    pub surface_tension_n_m: Option<f64>,
    pub bed_contact_w_m2_k: f64,
    pub convection_w_m2_k: f64,
    pub flow_enabled: bool,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            thermal_model: "layered".into(),
            vertical_cells: 8,
            nx: 32,
            ny: 32,
            dx_mm: 0.625,
            dy_mm: 0.625,
            duration_s: 600.,
            sample_s: 10.,
            max_step_s: 0.25,
            bed_c: 220.,
            ambient_c: 35.,
            radiant_c: None,
            emissivity: None,
            initial_c: 35.,
            mean_height_mm: 1.,
            amplitude_mm: 0.05,
            wavelength_mm: 20.,
            gravity_m_s2: 9.80665,
            surface_tension_n_m: None,
            bed_contact_w_m2_k: 250.,
            convection_w_m2_k: 8.,
            flow_enabled: true,
        }
    }
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn profile_number(profile: &Value, section: &[&str]) -> Result<f64, String> {
    section
        .iter()
        .fold(profile, |value, key| &value[*key])
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("Missing finite profile value: {}", section.join(".")))
}

fn validate(r: &Request) -> Result<(), String> {
    let finite = [
        r.dx_mm,
        r.dy_mm,
        r.duration_s,
        r.sample_s,
        r.max_step_s,
        r.bed_c,
        r.ambient_c,
        r.initial_c,
        r.mean_height_mm,
        r.amplitude_mm,
        r.wavelength_mm,
        r.gravity_m_s2,
        r.bed_contact_w_m2_k,
        r.convection_w_m2_k,
    ];
    if finite.iter().any(|v| !v.is_finite())
        || r.surface_tension_n_m
            .is_some_and(|v| !v.is_finite() || v < 0.)
    {
        return Err("All settings must be finite; surface tension must be nonnegative.".into());
    }
    if !["layered", "height-averaged"].contains(&r.thermal_model.as_str())
        || !(1..=32).contains(&r.vertical_cells)
        || (r.thermal_model == "height-averaged" && r.vertical_cells != 1)
        || r.radiant_c
            .is_some_and(|t| !t.is_finite() || !(-20. ..=260.).contains(&t))
        || r.emissivity
            .is_some_and(|e| !e.is_finite() || !(0. ..=1.).contains(&e))
        || (r.thermal_model == "height-averaged" && r.radiant_c.is_some_and(|t| t != r.ambient_c))
    {
        return Err("Use layered with 1..32 vertical cells, or height-averaged with exactly one. Emissivity must be 0..1; radiant temperature -20..260 C. The legacy height-averaged model requires radiant temperature equal to air.".into());
    }
    if !(4..=128).contains(&r.nx)
        || !(4..=128).contains(&r.ny)
        || r.dx_mm <= 0.
        || r.dy_mm <= 0.
        || !(0.001..=3600.).contains(&r.duration_s)
        || r.sample_s <= 0.
        || r.max_step_s <= 0.
        || r.max_step_s > 1.
        || r.mean_height_mm <= 0.
        || r.amplitude_mm < 0.
        || r.amplitude_mm >= r.mean_height_mm
        || r.wavelength_mm <= 0.
        || r.gravity_m_s2 < 0.
        || r.gravity_m_s2 > 20.
        || r.bed_contact_w_m2_k < 0.
        || r.convection_w_m2_k < 0.
        || [r.bed_c, r.ambient_c, r.initial_c]
            .iter()
            .any(|t| !(-20. ..=260.).contains(t))
    {
        return Err("Use 4..128 cells per axis, positive dimensions/time, 0 < step <= 1 s, duration <= 3600 s, -20..260 C, and a positive wetted layer with nonnegative forcing.".into());
    }
    let periods = r.nx as f64 * r.dx_mm / r.wavelength_mm;
    if (periods - periods.round()).abs() > 1e-9 || periods < 1. || r.wavelength_mm / r.dx_mm < 8. {
        return Err("The periodic X domain must contain whole wavelengths with at least eight cells per wavelength.".into());
    }
    if r.mean_height_mm / r.wavelength_mm > 0.1 || TAU * r.amplitude_mm / r.wavelength_mm > 0.1 {
        return Err("This thin-layer diagnostic requires thickness/wavelength <= 0.1 and initial slope <= 0.1.".into());
    }
    let frames = (r.duration_s / r.sample_s).ceil() + 1.;
    if frames > 1001. || frames * (r.nx * r.ny * r.vertical_cells) as f64 > 4_000_000. {
        return Err("Recording exceeds the 1001 frame / four million cell-frame budget.".into());
    }
    Ok(())
}

enum Model {
    Averaged(Patch),
    Layered(LayeredPatch),
}

impl Model {
    fn advance(&mut self, target: f64, r: &Request) -> Result<(), String> {
        match self {
            Self::Averaged(p) => p.advance_to(target, r.max_step_s, r.bed_c, r.ambient_c),
            Self::Layered(p) => p.advance_to(
                target,
                r.max_step_s,
                r.bed_c,
                r.ambient_c,
                r.radiant_c.unwrap_or(r.ambient_c),
            ),
        }
    }

    fn volume(&self) -> f64 {
        match self {
            Self::Averaged(p) => p.volume_m3(),
            Self::Layered(p) => p.volume_m3(),
        }
    }
    fn energy(&self) -> f64 {
        match self {
            Self::Averaged(p) => p.thermal_energy_j(),
            Self::Layered(p) => p.thermal_energy_j(),
        }
    }
}

fn frame(model: &Model, initial_volume: f64, initial_energy: f64, r: &Request) -> Value {
    let (time, h, t, volume, energy, boundary, steps) = match model {
        Model::Averaged(p) => (
            p.time_s(),
            p.heights_m(),
            p.temperatures_c(),
            p.volume_m3(),
            p.thermal_energy_j(),
            p.boundary_heat_j(),
            p.steps(),
        ),
        Model::Layered(p) => (
            p.time_s(),
            p.heights_m(),
            p.temperatures_c(),
            p.volume_m3(),
            p.thermal_energy_j(),
            p.boundary_heat_j(),
            p.steps(),
        ),
    };
    let low = h.iter().copied().fold(f64::INFINITY, f64::min);
    let high = h.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let harmonic = h
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let x = ((i % r.nx) as f64 + 0.5) * r.dx_mm;
            h * (TAU * x / r.wavelength_mm).cos()
        })
        .sum::<f64>()
        * 2.
        / h.len() as f64
        * 1000.;
    let mut result = json!({
        "time_s": time,
        "height_mm": h.iter().map(|h| h * 1000.).collect::<Vec<_>>(),
        "temperature_c": t,
        "volume_mm3": volume * 1e9,
        "thermal_energy_j": energy,
        "boundary_heat_j": boundary,
        "mass_relative_error": (volume - initial_volume) / initial_volume,
        "energy_residual_j": energy - initial_energy - boundary,
        "relief_mm": (high-low) * 1000.,
        "fundamental_amplitude_mm": harmonic,
        "temperature_min_c": t.iter().copied().fold(f64::INFINITY, f64::min),
        "temperature_max_c": t.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        "steps": steps,
    });
    if let Model::Layered(p) = model {
        result["surface_temperature_c"] = json!(p.surface_temperatures_c());
        result["bottom_surface_temperature_c"] = json!(p.bottom_surface_temperatures_c());
        result["layer_temperature_c"] = json!(p.layer_temperatures_c());
        result["mobility_m3_pa_s"] = json!(p.mobility_m3_pa_s());
        result["bed_heat_j"] = json!(p.bed_heat_j());
        result["convection_heat_j"] = json!(p.convection_heat_j());
        result["radiation_heat_j"] = json!(p.radiation_heat_j());
        result["lateral_limited_faces"] = json!(p.lateral_limited_faces());
        result["lateral_min_limiter"] = json!(p.lateral_min_limiter());
        result["lateral_curtailed_heat_j"] = json!(p.lateral_curtailed_heat_j());
    }
    result
}

pub fn evaluate(r: &Request) -> Result<Value, String> {
    validate(r)?;
    let profile_bytes = include_str!("../profiles/sim/q2-pla-generic.toml");
    let profile: Value = serde_json::to_value(
        toml::from_str::<toml::Value>(profile_bytes).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let density = profile_number(&profile, &["material", "density_kg_m3"])?;
    let gamma = r.surface_tension_n_m.unwrap_or(profile_number(
        &profile,
        &["material", "surface", "surface_tension_n_m"],
    )?);
    let emissivity = r.emissivity.unwrap_or(profile_number(
        &profile,
        &["material", "thermal", "emissivity"],
    )?);
    let viscosity = engine::viscosity(&profile);
    let material = engine::thermal_material(&profile);
    let heights = (0..r.nx * r.ny)
        .map(|i| {
            let x = ((i % r.nx) as f64 + 0.5) * r.dx_mm;
            // Exact cell average of the prescribed sinusoid, not a point sample.
            let half_angle = std::f64::consts::PI * r.dx_mm / r.wavelength_mm;
            let cell_average = half_angle.sin() / half_angle;
            0.001
                * (r.mean_height_mm
                    + r.amplitude_mm * cell_average * (TAU * x / r.wavelength_mm).cos())
        })
        .collect::<Vec<_>>();
    let config = Config {
        nx: r.nx,
        ny: r.ny,
        dx_m: r.dx_mm * 0.001,
        dy_m: r.dy_mm * 0.001,
        density_kg_m3: density,
        gravity_m_s2: r.gravity_m_s2,
        surface_tension_n_m: gamma,
        bed_contact_w_m2_k: r.bed_contact_w_m2_k,
        convection_w_m2_k: r.convection_w_m2_k,
        emissivity,
        flow_enabled: r.flow_enabled,
    };
    let mut patch = if r.thermal_model == "layered" {
        Model::Layered(LayeredPatch::new(
            config,
            r.vertical_cells,
            material,
            viscosity,
            heights,
            vec![r.initial_c; r.nx * r.ny],
        )?)
    } else {
        Model::Averaged(Patch::new(
            config,
            material,
            viscosity,
            heights,
            vec![r.initial_c; r.nx * r.ny],
        )?)
    };
    patch.advance(0., r)?;
    let initial_volume = patch.volume();
    let initial_energy = patch.energy();
    let mut frames = vec![frame(&patch, initial_volume, initial_energy, r)];
    let frame_count = (r.duration_s / r.sample_s).ceil() as usize;
    for sample in 1..=frame_count {
        patch.advance((sample as f64 * r.sample_s).min(r.duration_s), r)?;
        frames.push(frame(&patch, initial_volume, initial_energy, r));
    }
    let last = frames.last().unwrap();
    let initial_amplitude = frames[0]["fundamental_amplitude_mm"].as_f64().unwrap();
    let amplitude_ratio = if initial_amplitude.abs() > 1e-12 {
        Some(last["fundamental_amplitude_mm"].as_f64().unwrap() / initial_amplitude)
    } else {
        None
    };
    let mut summary = json!({
        "duration_s": last["time_s"], "solver_steps": last["steps"],
        "initial_volume_mm3": initial_volume * 1e9,
        "final_volume_mm3": last["volume_mm3"], "mass_relative_error": last["mass_relative_error"],
        "energy_residual_j": last["energy_residual_j"], "boundary_heat_j": last["boundary_heat_j"],
        "initial_relief_mm": frames[0]["relief_mm"], "final_relief_mm": last["relief_mm"],
        "fundamental_amplitude_ratio": amplitude_ratio,
        "final_temperature_min_c": last["temperature_min_c"], "final_temperature_max_c": last["temperature_max_c"],
    });
    if let Model::Layered(p) = &patch {
        summary["final_surface_min_c"] = json!(
            p.surface_temperatures_c()
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min)
        );
        summary["final_surface_max_c"] = json!(
            p.surface_temperatures_c()
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max)
        );
        summary["final_bottom_surface_min_c"] = json!(
            p.bottom_surface_temperatures_c()
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min)
        );
        summary["final_bottom_surface_max_c"] = json!(
            p.bottom_surface_temperatures_c()
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max)
        );
        summary["bed_heat_j"] = json!(p.bed_heat_j());
        summary["convection_heat_j"] = json!(p.convection_heat_j());
        summary["radiation_heat_j"] = json!(p.radiation_heat_j());
        summary["lateral_limited_faces"] = json!(p.lateral_limited_faces());
        summary["lateral_min_limiter"] = json!(p.lateral_min_limiter());
        summary["lateral_curtailed_heat_j"] = json!(p.lateral_curtailed_heat_j());
    }
    let mut request_value = serde_json::to_value(r).map_err(|e| e.to_string())?;
    request_value["surface_tension_n_m"] = json!(gamma);
    request_value["radiant_c"] = json!(r.radiant_c.unwrap_or(r.ambient_c));
    request_value["emissivity"] = json!(emissivity);
    let input_hash = hash(&serde_json::to_vec(&request_value).map_err(|e| e.to_string())?);
    Ok(json!({
        "schema": "f3dprintsim/material-patch/2", "title": "Supported material reheating",
        "request": request_value, "frames": frames, "summary": summary,
        "material": {"profile": "q2-pla-generic", "density_kg_m3": density, "emissivity": emissivity,
            "viscosity": profile["material"]["viscosity"], "thermal": profile["material"]["thermal"]},
        "scope": [
            "Reduced supported-layer diagnostic; not a cube, G-code deposition replay, or physically validated Q2 prediction.",
            "Periodic already-wetted domain, no-slip bed, small slopes, incompressible Newtonian flow with temperature-dependent zero-shear viscosity.",
            "Pressure combines gravity and small-slope surface tension. Shared face fluxes transport material volume and thermal enthalpy.",
            if r.thermal_model == "layered" { "Vertically resolved sensible heat in equal-volume layers. Depth-integrated viscosity determines individual layer fluxes; conservative vertical coordinate fluxes transport enthalpy without instantaneous vertical homogenization. Lateral conduction reconstructs temperatures at shared physical heights, using harmonic cell conductivities; lateral/depth refinement remains necessary." } else { "Legacy height-averaged comparison: one temperature per vertical column; vertical gradients are not resolved and radiation is applied at the column mean." },
            if r.thermal_model == "layered" { "First-order splitting: explicit conservative flow/lateral diffusion, followed by implicit nonlinear vertical enthalpy diffusion on updated geometry. Nonlinear surface balances include both half-cell conduction resistances, contact, convection and fourth-power radiation." } else { "Legacy explicit conservative height-averaged stepping retained for comparison." },
            "Ideal fixed plate temperature and supplied convection coefficient; separate air and uniform radiation-surroundings temperatures. No heater inertia, airflow solve or radiation view factors.",
            "The profile emissivity 0.92 is transferred from normal measurements on solid printed coupons to a grey hemispherical boundary assumption. It is not measured molten-PLA emissivity.",
            "Generic PLA WLF curve is not measured spool rheology. Cold layers have no viscous shear in this law but can be transported above a shearing hot layer; no glassy solid-creep or elastic stress law is supplied.",
            "No solid elasticity, crystallization/melting latent heat, dry contact lines, adhesion failure, self-contact, nozzle forcing or later deposition onto moved material.",
            "Thermal enthalpy balances imposed heat and advected heat; viscous dissipation and conversion of gravitational/surface energy to heat are neglected.",
            "Constant density and surface tension: no thermal expansion, buoyancy-driven circulation or thermocapillary stress. The bed is flat; physical contact lines are absent.",
            "220 C is a hypothetical thermal boundary outside the Q2 bed hardware range. This command never contacts a printer.",
            "Playback interpolates recorded numerical states; no browser physics or vertical exaggeration."
        ],
        "sources": [
            {"title":"Generic PLA material profile used by the print engine", "path":"profiles/sim/q2-pla-generic.toml", "sha256":hash(profile_bytes.as_bytes())},
            {"title":"Huppert (1982), viscous gravity currents; lubrication conservation law", "url":"https://www.itg.cam.ac.uk/people/heh/Paper47.pdf", "doi":"10.1017/S0022112082001797"},
            {"title":"PLA thermomechanical study: dynamic measurements do not identify a quasi-static creep law", "url":"https://pmc.ncbi.nlm.nih.gov/articles/PMC11174730/", "doi":"10.3390/polym16111526"},
            {"title":"Pyda et al. (2004): liquid PLA heat capacity and thermal history", "url":"https://www.sciencedirect.com/science/article/pii/S0021961404000990", "doi":"10.1016/j.jct.2004.05.003"},
            {"title":"LANL normal emissivity measurements of solid printed coupons; transferred assumption for this boundary", "url":"https://www.osti.gov/biblio/1341825", "doi":"10.2172/1341825"}
        ],
        "provenance": {
            "request_sha256": input_hash,
            "profile_sha256": hash(profile_bytes.as_bytes()),
            "kernel_sha256": hash(include_bytes!("physics/material_patch.rs")),
            "layered_kernel_sha256": hash(include_bytes!("physics/layered_patch.rs")),
            "heat_column_sha256": hash(include_bytes!("physics/heat_column.rs")),
            "material_sha256": hash(include_bytes!("physics/material.rs")),
            "rheology_sha256": hash(include_bytes!("physics/rheology.rs")),
            "adapter_sha256": hash(include_bytes!("material_run.rs")),
            "profile_adapter_sha256": hash(include_bytes!("sim_engine/engine.rs")),
        }
    }))
}

/// A new directory only; failures do not replace an existing prediction.
pub fn run_file(request_path: &Path, output: &Path) -> Result<Value, String> {
    if output.exists() {
        return Err("Output already exists; choose a new directory.".into());
    }
    let bytes = fs::read(request_path).map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 {
        return Err("Request exceeds 64 KiB.".into());
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut report = evaluate(&request)?;
    let exe =
        fs::read(std::env::current_exe().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    report["provenance"]["executable_sha256"] = json!(hash(&exe));
    report["provenance"]["request_file_sha256"] = json!(hash(&bytes));
    fs::create_dir(output).map_err(|e| e.to_string())?;
    fs::write(
        output.join("run.json"),
        serde_json::to_vec(&report).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::write(output.join("request.json"), bytes).map_err(|e| e.to_string())?;
    Ok(json!({"output":output, "summary":report["summary"], "scope":report["scope"]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_periodic_geometry_and_rejects_unknown_settings() {
        let mut r = Request::default();
        assert!(validate(&r).is_ok());
        r.wavelength_mm = 19.;
        assert!(validate(&r).is_err());
        assert!(serde_json::from_str::<Request>("{\"temperature\":220}").is_err());
        r = Request::default();
        r.nx = usize::MAX;
        assert!(validate(&r).is_err());
    }
    #[test]
    fn explicit_motion_control_preserves_geometry_while_material_heats() {
        let r = Request {
            nx: 8,
            ny: 4,
            dx_mm: 2.5,
            dy_mm: 5.,
            duration_s: 1.,
            sample_s: 1.,
            flow_enabled: false,
            ..Request::default()
        };
        let result = evaluate(&r).unwrap();
        assert_eq!(
            result["frames"][0]["height_mm"],
            result["frames"][1]["height_mm"]
        );
        assert!(
            result["summary"]["final_temperature_min_c"]
                .as_f64()
                .unwrap()
                > r.initial_c
        );
        assert!(
            result["summary"]["energy_residual_j"]
                .as_f64()
                .unwrap()
                .abs()
                < 1e-9
        );
        assert_eq!(result["request"]["surface_tension_n_m"], json!(0.035));
    }
}
