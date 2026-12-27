//! Actual G-code thermal mass transferred into a bounded supported-film branch.
//! The branch preserves native material enthalpy and the source clock. It does
//! not feed the deformed crop back into subsequent G-code deposition.

use crate::{
    deposited_material::{TransferGrid, transfer_field},
    physics::{
        layered_patch::{LateralBoundary, LayeredPatch},
        material_patch::Config,
        rheology::Viscosity,
    },
    runner::{self, Options},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourceOptions {
    pub ambient_c: f64,
    pub element_mm: f64,
    pub raster_mm: f64,
    pub max_elements: usize,
    pub pa_smooth_time_s: f64,
    pub extruder_max_step_s: f64,
    pub timelapse: String,
    pub bed_c: Option<f64>,
}

impl Default for SourceOptions {
    fn default() -> Self {
        Self {
            ambient_c: 35.0,
            element_mm: 0.5,
            raster_mm: 0.1,
            max_elements: 3_000_000,
            pa_smooth_time_s: 0.03,
            extruder_max_step_s: 0.0003125,
            timelapse: "unresolved".into(),
            bed_c: None,
        }
    }
}

impl SourceOptions {
    fn options(&self) -> Options {
        Options {
            ambient_c: self.ambient_c,
            element_mm: self.element_mm,
            raster_mm: self.raster_mm,
            max_elements: self.max_elements,
            thermal: "field".into(),
            allow_partial_parse: false,
            playback: false,
            pa_smooth_time_s: Some(self.pa_smooth_time_s),
            extruder_max_step_s: self.extruder_max_step_s,
            timelapse: self.timelapse.clone(),
            bed_c: self.bed_c,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub through_line: usize,
    pub grid: TransferGrid,
    pub source_options: SourceOptions,
    pub duration_s: f64,
    pub sample_s: f64,
    pub max_step_s: f64,
    pub bed_c: f64,
    pub ambient_c: f64,
    pub radiant_c: Option<f64>,
    pub emissivity: Option<f64>,
    pub gravity_m_s2: f64,
    pub surface_tension_n_m: Option<f64>,
    pub bed_contact_w_m2_k: Option<f64>,
    pub convection_w_m2_k: f64,
    pub flow_enabled: bool,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            through_line: 0,
            grid: TransferGrid {
                origin_mm: [0.0, 0.0],
                nx: 16,
                ny: 16,
                dx_mm: 0.5,
                dy_mm: 0.5,
                vertical_cells: 8,
            },
            source_options: SourceOptions::default(),
            duration_s: 60.0,
            sample_s: 1.0,
            max_step_s: 0.05,
            bed_c: 220.0,
            ambient_c: 35.0,
            radiant_c: None,
            emissivity: None,
            gravity_m_s2: 9.80665,
            surface_tension_n_m: None,
            bed_contact_w_m2_k: None,
            convection_w_m2_k: 8.0,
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

fn validate(r: &Request) -> Result<(), String> {
    let g = &r.grid;
    let cells =
        g.nx.checked_mul(g.ny)
            .and_then(|n| n.checked_mul(g.vertical_cells))
            .ok_or("recording dimensions overflow")?;
    if r.through_line == 0
        || !(3..=128).contains(&g.nx)
        || !(3..=128).contains(&g.ny)
        || !(1..=32).contains(&g.vertical_cells)
        || g.origin_mm.iter().any(|x| !x.is_finite())
        || [g.dx_mm, g.dy_mm]
            .iter()
            .any(|v| !v.is_finite() || !(0.00001..=1000.0).contains(v))
    {
        return Err("Use a positive completed source line, a finite crop origin, 3..128 cells per axis, 1..32 depth cells and positive cell dimensions.".into());
    }
    if !r.duration_s.is_finite()
        || !(0.001..=3600.0).contains(&r.duration_s)
        || !r.sample_s.is_finite()
        || r.sample_s <= 0.0
        || !r.max_step_s.is_finite()
        || !(0.000001..=1.0).contains(&r.max_step_s)
        || r.duration_s / r.max_step_s > 1_000_000.0
    {
        return Err("Use duration 0.001..3600 s, a positive sample interval, timestep 0.000001..1 s and at most one million requested timesteps.".into());
    }
    let frames = (r.duration_s / r.sample_s).ceil() + 1.0;
    if frames > 1001.0 || frames * cells as f64 > 4_000_000.0 {
        return Err(
            "Recording exceeds the 1001 frame / four million depth-cell-frame budget.".into(),
        );
    }
    if [r.bed_c, r.ambient_c, r.radiant_c.unwrap_or(r.ambient_c)]
        .iter()
        .any(|t| !t.is_finite() || !(-20.0..=260.0).contains(t))
        || !r.gravity_m_s2.is_finite()
        || !(0.0..=20.0).contains(&r.gravity_m_s2)
        || r.surface_tension_n_m
            .is_some_and(|v| !v.is_finite() || !(0.0..=10.0).contains(&v))
        || r.bed_contact_w_m2_k
            .is_some_and(|v| !v.is_finite() || !(0.0..=1e8).contains(&v))
        || !r.convection_w_m2_k.is_finite()
        || !(0.0..=1e6).contains(&r.convection_w_m2_k)
        || r.emissivity
            .is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err("Use finite -20..260 C boundaries and nonnegative finite forcing/heat coefficients; emissivity must be 0..1.".into());
    }
    let s = &r.source_options;
    if !s.ambient_c.is_finite()
        || !(-20.0..=120.0).contains(&s.ambient_c)
        || !s.element_mm.is_finite()
        || s.element_mm <= 0.0
        || !s.raster_mm.is_finite()
        || s.raster_mm <= 0.0
        || !(1..=3_000_000).contains(&s.max_elements)
        || !s.pa_smooth_time_s.is_finite()
        || !(0.0..=0.2).contains(&s.pa_smooth_time_s)
        || !s.extruder_max_step_s.is_finite()
        || !(0.00001..=0.0025).contains(&s.extruder_max_step_s)
        || !["unresolved", "disabled"].contains(&s.timelapse.as_str())
        || s.bed_c
            .is_some_and(|t| !t.is_finite() || t < s.ambient_c || t > 300.0)
    {
        return Err("Invalid source simulation settings: use positive resolutions/budget, field ambient -20..120 C, PA window 0..0.2 s, extruder step 0.00001..0.0025 s and timelapse unresolved|disabled.".into());
    }
    Ok(())
}

fn finite_profile_number(profile: &Value, path: &[&str]) -> Result<f64, String> {
    path.iter()
        .fold(profile, |value, key| &value[*key])
        .as_f64()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("source profile lacks finite {}", path.join(".")))
}

fn frame(p: &LayeredPatch, initial_h: &[f64], initial_volume: f64, initial_energy: f64) -> Value {
    let h = p.heights_m();
    let t = p.temperatures_c();
    let low = h.iter().copied().fold(f64::INFINITY, f64::min);
    let high = h.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mean = h.iter().sum::<f64>() / h.len() as f64;
    let rms = (h.iter().map(|h| (h - mean).powi(2)).sum::<f64>() / h.len() as f64).sqrt();
    let displacement = h
        .iter()
        .zip(initial_h)
        .map(|(now, original)| (now - original).abs())
        .fold(0.0, f64::max);
    json!({
        "time_s":p.time_s(), "height_mm":h.iter().map(|h| h*1000.0).collect::<Vec<_>>(),
        "temperature_c":t, "surface_temperature_c":p.surface_temperatures_c(),
        "bottom_surface_temperature_c":p.bottom_surface_temperatures_c(),
        "layer_temperature_c":p.layer_temperatures_c(), "mobility_m3_pa_s":p.mobility_m3_pa_s(),
        "volume_mm3":p.volume_m3()*1e9, "thermal_energy_j":p.thermal_energy_j(),
        "boundary_heat_j":p.boundary_heat_j(), "bed_heat_j":p.bed_heat_j(),
        "convection_heat_j":p.convection_heat_j(), "radiation_heat_j":p.radiation_heat_j(),
        "mass_relative_error":(p.volume_m3()-initial_volume)/initial_volume,
        "energy_residual_j":p.thermal_energy_j()-initial_energy-p.boundary_heat_j(),
        "relief_mm":(high-low)*1000.0, "rms_height_mm":rms*1000.0,
        "max_height_displacement_mm":displacement*1000.0,
        "temperature_min_c":t.iter().copied().fold(f64::INFINITY,f64::min),
        "temperature_max_c":t.iter().copied().fold(f64::NEG_INFINITY,f64::max),
        "steps":p.steps(), "lateral_limited_faces":p.lateral_limited_faces(),
        "lateral_min_limiter":p.lateral_min_limiter(), "lateral_curtailed_heat_j":p.lateral_curtailed_heat_j(),
    })
}

pub fn evaluate(r: &Request, source: &Path) -> Result<Value, String> {
    validate(r)?;
    let snapshot = runner::snapshot(source, &r.source_options.options(), r.through_line)
        .map_err(|e| format!("{}: {}", e.code, e.message))?;
    evaluate_snapshot(r, snapshot)
}

fn evaluate_snapshot(r: &Request, snapshot: runner::FieldSnapshot) -> Result<Value, String> {
    let field = &snapshot.field;
    let start = snapshot.report["timing"]["known_time_s"]
        .as_f64()
        .ok_or("source snapshot lacks its known clock")?;
    let transferred = transfer_field(field, start, &r.grid)?;
    let profile = &snapshot.report["model"]["profile"];
    let gamma = r.surface_tension_n_m.unwrap_or(finite_profile_number(
        profile,
        &["material", "surface", "surface_tension_n_m"],
    )?);
    let emissivity = r.emissivity.unwrap_or(field.props.emissivity);
    let bed_contact = r
        .bed_contact_w_m2_k
        .unwrap_or(field.props.bed_contact_w_m2k);
    let viscosity = Viscosity {
        d1_pa_s: field.visc.d1_pa_s,
        d2_c: field.visc.d2_c,
        a1: field.visc.a1,
        a2_k: field.visc.a2_k,
    };
    let config = Config {
        nx: r.grid.nx,
        ny: r.grid.ny,
        dx_m: r.grid.dx_mm * 0.001,
        dy_m: r.grid.dy_mm * 0.001,
        density_kg_m3: field.props.density_kg_m3,
        gravity_m_s2: r.gravity_m_s2,
        surface_tension_n_m: gamma,
        bed_contact_w_m2_k: bed_contact,
        convection_w_m2_k: r.convection_w_m2_k,
        emissivity,
        flow_enabled: r.flow_enabled,
    };
    let initial_h = transferred.heights_m.clone();
    let mut patch = LayeredPatch::new_with_boundary(
        config,
        r.grid.vertical_cells,
        field.mat.clone(),
        viscosity,
        transferred.heights_m,
        transferred.layer_temperatures_c,
        LateralBoundary::Closed,
        start,
    )?;
    let end = start + r.duration_s;
    if !end.is_finite() || end <= start {
        return Err("source clock cannot represent the requested elapsed duration".into());
    }
    let advance = |p: &mut LayeredPatch, target| {
        p.advance_to(
            target,
            r.max_step_s,
            r.bed_c,
            r.ambient_c,
            r.radiant_c.unwrap_or(r.ambient_c),
        )
    };
    // Solve initial boundary surfaces without changing native bulk temperatures
    // or adding unrecorded heat at the branch point.
    advance(&mut patch, start)?;
    let initial_volume = patch.volume_m3();
    let initial_energy = patch.thermal_energy_j();
    let mut frames = vec![frame(&patch, &initial_h, initial_volume, initial_energy)];
    let frame_count = (r.duration_s / r.sample_s).ceil() as usize;
    for sample in 1..=frame_count {
        if patch.time_s() == end {
            break;
        }
        let target = start + (sample as f64 * r.sample_s).min(r.duration_s);
        if target <= patch.time_s() {
            return Err("source clock cannot represent distinct recording times".into());
        }
        advance(&mut patch, target)?;
        frames.push(frame(&patch, &initial_h, initial_volume, initial_energy));
    }
    let last = frames.last().unwrap();
    let summary = json!({
        "snapshot_time_s":start, "final_time_s":patch.time_s(), "duration_s":r.duration_s,
        "solver_steps":patch.steps(), "initial_volume_mm3":initial_volume*1e9,
        "final_volume_mm3":last["volume_mm3"], "mass_relative_error":last["mass_relative_error"],
        "initial_thermal_energy_j":initial_energy, "final_thermal_energy_j":last["thermal_energy_j"],
        "energy_residual_j":last["energy_residual_j"], "boundary_heat_j":last["boundary_heat_j"],
        "initial_relief_mm":frames[0]["relief_mm"], "final_relief_mm":last["relief_mm"],
        "initial_rms_height_mm":frames[0]["rms_height_mm"], "final_rms_height_mm":last["rms_height_mm"],
        "max_height_displacement_mm":last["max_height_displacement_mm"],
        "final_temperature_min_c":last["temperature_min_c"], "final_temperature_max_c":last["temperature_max_c"],
        "final_surface_min_c":patch.surface_temperatures_c().iter().copied().fold(f64::INFINITY,f64::min),
        "final_surface_max_c":patch.surface_temperatures_c().iter().copied().fold(f64::NEG_INFINITY,f64::max),
        "final_bottom_surface_min_c":patch.bottom_surface_temperatures_c().iter().copied().fold(f64::INFINITY,f64::min),
        "final_bottom_surface_max_c":patch.bottom_surface_temperatures_c().iter().copied().fold(f64::NEG_INFINITY,f64::max),
        "bed_heat_j":patch.bed_heat_j(), "convection_heat_j":patch.convection_heat_j(), "radiation_heat_j":patch.radiation_heat_j(),
        "lateral_limited_faces":patch.lateral_limited_faces(), "lateral_min_limiter":patch.lateral_min_limiter(),
        "lateral_curtailed_heat_j":patch.lateral_curtailed_heat_j(),
    });
    let mut request = serde_json::to_value(r).map_err(|e| e.to_string())?;
    for key in ["nx", "ny", "dx_mm", "dy_mm", "vertical_cells", "origin_mm"] {
        request[key] = json!(request["grid"][key]);
    }
    request["thermal_model"] = json!("layered");
    request["lateral_boundary"] = json!("closed");
    request["surface_tension_n_m"] = json!(gamma);
    request["emissivity"] = json!(emissivity);
    request["bed_contact_w_m2_k"] = json!(bed_contact);
    request["radiant_c"] = json!(r.radiant_c.unwrap_or(r.ambient_c));
    let request_hash = hash(&serde_json::to_vec(&request).map_err(|e| e.to_string())?);
    let source_material = json!({
        "density_kg_m3":field.props.density_kg_m3,
        "specific_heat_j_kgk":field.props.specific_heat_j_kgk,
        "conductivity_w_mk":field.props.conductivity_w_mk,
        "emissivity":field.props.emissivity,
        "bed_contact_w_m2_k":field.props.bed_contact_w_m2k,
        "natural_h_w_m2_k":field.props.natural_h_w_m2k,
        "viscosity":{"d1_pa_s":field.visc.d1_pa_s,"d2_c":field.visc.d2_c,"a1":field.visc.a1,"a2_k":field.visc.a2_k},
        "thermal":profile["material"]["thermal"],
        "transition_lo_c":field.mat.lo_c,"transition_hi_c":field.mat.hi_c,
        "enthalpy_reference":{"temperature_c":-100.0,"specific_enthalpy_j_kg":field.mat.enthalpy(-100.0)},
        "thermal_law":"Same piecewise-linear cp(T), k(T) and integrated sensible enthalpy as the source field; full profile and implementation hashes retained.",
    });
    Ok(json!({
        "schema":"f3dprintsim/material-patch/2", "title":"G-code material reheating",
        "request":request, "frames":frames, "summary":summary,
        "material":source_material, "source_model":snapshot.report["model"],
        "origin":snapshot.report, "transfer":transferred.receipt,
        "source_columns":transferred.source_columns,
        "scope":[
            "Actual G-code native thermal mass and enthalpy transferred at a completed source line into an equivalent supported film. Road voids and detailed source bead geometry are homogenized; raw source slabs and the height change are retained.",
            "This is a separate cropped diagnostic branch. Deformed geometry is not fed back into the full print, subsequent nozzle passes or later G-code deposition.",
            "Closed cut boundaries impose zero normal height gradient and zero lateral material/heat flux. Outside-crop material, lateral exchange and exposed-side cooling are omitted. This is not a dry contact line or exterior free edge.",
            "The fully wetted shallow domain retains positive material depth, depth/domain <= 0.1 and adjacent slope <= 0.25. No artificial base film fills missing or unsupported source tiles.",
            "The source snapshot uses full commanded motion lookahead for pressure advance, but no future heat or post-print cooling tail. Unresolved macro durations remain gaps in its known clock.",
            "Native density, sensible enthalpy, conductivity and zero-shear viscosity laws are preserved. Equivalent depth cells conserve source enthalpy rather than resetting or averaging temperature arithmetically.",
            "Temperature-dependent depth mobility drives gravity/capillary flow; shared faces conserve volume and enthalpy. Updated depth changes thermal mass, conduction and bed resistance. Flow/lateral diffusion followed by implicit vertical heat is first order in time.",
            "Tail plate, air, radiation surroundings and convection are imposed boundaries, separately recorded from the source boundary and fan. They do not retain a resolved source airflow or radiation view factors.",
            "No dry fronts, solid elasticity/creep, crystallization/melting latent heat, self-contact, nozzle forcing or viscous-dissipation heat. A cold unsheared layer can translate above a shearing hot layer under this reduced viscosity law.",
            "Constant density and surface tension omit thermal expansion, buoyancy and thermocapillary stress. Generic PLA and coupon-derived emissivity are uncalibrated for a specific spool or molten surface.",
            "A 220 C plate is a hypothetical boundary outside Q2 hardware capability. Numerical transfer/refinement does not establish physical print acceptance; this command never contacts a printer.",
            "Replay interpolates recorded numerical states at physical XYZ scale. The browser does not integrate heat or deformation."
        ],
        "sources":[{"title":"Actual input G-code and native material profile; hashes and timing gaps in origin","path":"run.json#origin"}],
        "provenance":{
            "request_sha256":request_hash,
            "profile_sha256":snapshot.report["model"]["profile_sha256"],
            "layered_kernel_sha256":hash(include_bytes!("physics/layered_patch.rs")),
            "heat_column_sha256":hash(include_bytes!("physics/heat_column.rs")),
            "material_sha256":hash(include_bytes!("physics/material.rs")),
            "rheology_sha256":hash(include_bytes!("physics/rheology.rs")),
            "transfer_sha256":hash(include_bytes!("deposited_material.rs")),
            "adapter_sha256":hash(include_bytes!("deposited_run.rs")),
        }
    }))
}

/// New directories only. Complete numerical evaluation precedes artifact writes.
pub fn run_file(source: &Path, request_path: &Path, output: &Path) -> Result<Value, String> {
    if output.exists() {
        return Err("Output already exists; choose a new directory.".into());
    }
    let size = fs::metadata(request_path).map_err(|e| e.to_string())?.len();
    if size > 64 * 1024 {
        return Err("Request exceeds 64 KiB.".into());
    }
    let bytes = fs::read(request_path).map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 {
        return Err("Request exceeds 64 KiB.".into());
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut report = evaluate(&request, source)?;
    let executable =
        fs::read(std::env::current_exe().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    report["provenance"]["executable_sha256"] = json!(hash(&executable));
    report["provenance"]["request_file_sha256"] = json!(hash(&bytes));
    let report_bytes = serde_json::to_vec(&report).map_err(|e| e.to_string())?;
    fs::create_dir(output).map_err(|e| e.to_string())?;
    fs::write(output.join("run.json"), report_bytes).map_err(|e| e.to_string())?;
    fs::write(output.join("request.json"), bytes).map_err(|e| e.to_string())?;
    Ok(
        json!({"output":output,"summary":report["summary"],"transfer":report["transfer"],"scope":report["scope"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_rejects_unknown_options_and_recording_overflow() {
        assert!(serde_json::from_str::<Request>("{\"fake_initial_temperature_c\":220}").is_err());
        let mut r = Request {
            through_line: 10,
            ..Request::default()
        };
        assert!(validate(&r).is_ok());
        r.grid.nx = usize::MAX;
        assert!(validate(&r).is_err());
        r = Request {
            through_line: 10,
            sample_s: 1e-6,
            ..Request::default()
        };
        assert!(validate(&r).is_err());
        r = Request {
            through_line: 10,
            ..Request::default()
        };
        r.source_options.pa_smooth_time_s = f64::NAN;
        assert!(validate(&r).is_err());
    }

    #[test]
    fn gcode_transfer_preserves_initial_heat_and_closed_flow_control() {
        let root = std::env::temp_dir().join(format!("f3d-deposited-run-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let source = root.join("skin.gcode");
        let mut lines = vec![
            "M83".to_string(),
            "G90".into(),
            "M140 S60".into(),
            "M104 S220".into(),
            "T0".into(),
            "; FEATURE: Bottom surface".into(),
            "; LAYER_HEIGHT: 0.2".into(),
            "G1 X5 Y5 Z0.2 F3000".into(),
        ];
        for row in 0..33 {
            let y = 5.0 + 0.25 * row as f64;
            let (start, end) = if row % 2 == 0 {
                (5.0, 13.0)
            } else {
                (13.0, 5.0)
            };
            lines.push(format!("G1 X{start} Y{y} F3000"));
            lines.push(format!("G1 X{end} Y{y} E0.26 F1200"));
        }
        let cutoff = lines.len();
        // Future commands are available to the motor filter; this hot dwell
        // must not enter the native snapshot or branch's initial enthalpy.
        lines.push("M140 S220".into());
        lines.push("G4 S60".into());
        fs::write(&source, lines.join("\n") + "\n").unwrap();
        let r = Request {
            through_line: cutoff,
            grid: TransferGrid {
                origin_mm: [7.0, 7.0],
                nx: 8,
                ny: 8,
                dx_mm: 0.5,
                dy_mm: 0.5,
                vertical_cells: 4,
            },
            duration_s: 0.05,
            sample_s: 0.05,
            max_step_s: 0.005,
            flow_enabled: false,
            ..Request::default()
        };
        let run = evaluate(&r, &source).unwrap();
        let frames = run["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["height_mm"], frames[1]["height_mm"]);
        assert_ne!(
            frames[0]["layer_temperature_c"],
            frames[1]["layer_temperature_c"]
        );
        assert_eq!(run["request"]["lateral_boundary"], "closed");
        assert_eq!(run["origin"]["motion"]["future_heat_applied"], false);
        assert_eq!(frames[0]["time_s"], run["transfer"]["snapshot_time_s"]);
        let native_energy = run["transfer"]["source_thermal_energy_j"].as_f64().unwrap();
        let initial_energy = frames[0]["thermal_energy_j"].as_f64().unwrap();
        assert!((native_energy - initial_energy).abs() < 1e-9);
        assert!(run["source_columns"].as_array().unwrap().len() > 64);
        assert!(frames[1]["energy_residual_j"].as_f64().unwrap().abs() < 1e-8);
        assert_eq!(frames[1]["max_height_displacement_mm"], 0.0);
        assert!(run["summary"].get("fundamental_amplitude_ratio").is_none());
        // Changing only a future thermal command must leave the captured
        // source bulk state unchanged, independently of the metadata label.
        lines[cutoff] = "M140 S60".into();
        fs::write(&source, lines.join("\n") + "\n").unwrap();
        // ceil(0.14 / 0.02) is eight in binary floating point, although the
        // seventh sample reaches the end. Never emit/reject a duplicate end.
        let fractional = evaluate(
            &Request {
                duration_s: 0.14,
                sample_s: 0.02,
                ..r
            },
            &source,
        )
        .unwrap();
        let fractional_frames = fractional["frames"].as_array().unwrap();
        assert_eq!(fractional_frames.len(), 8);
        assert_eq!(frames[0]["height_mm"], fractional_frames[0]["height_mm"]);
        assert_eq!(
            frames[0]["layer_temperature_c"],
            fractional_frames[0]["layer_temperature_c"]
        );
        assert_eq!(
            fractional_frames.last().unwrap()["time_s"]
                .as_f64()
                .unwrap(),
            fractional_frames[0]["time_s"].as_f64().unwrap() + 0.14
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn run_file_preserves_collisions_and_rejects_invalid_before_writes() {
        let root =
            std::env::temp_dir().join(format!("f3d-deposited-files-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let output = root.join("existing");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("sentinel"), b"keep").unwrap();
        let missing = root.join("missing");
        assert!(run_file(&missing, &missing, &output).is_err());
        assert_eq!(fs::read(output.join("sentinel")).unwrap(), b"keep");
        let request = root.join("request.json");
        fs::write(&request, b"{\"through_line\":0}").unwrap();
        let invalid = root.join("invalid");
        assert!(run_file(&missing, &request, &invalid).is_err());
        assert!(!invalid.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
