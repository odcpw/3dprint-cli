//! Bead-by-bead reduced-order print simulation over a timed process stream.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;

use super::{
    lumped::{self, Air, Trajectory},
    process::{Kind, ProcessMove, TimedMove},
    raster::{Raster, grid_crossings},
};
use crate::physics::{
    bead,
    extruder::{Extruder, ExtruderMachine, volume_between},
    hotend::HotEnd,
    material::Material,
    mechanics,
    motion::{Phase, Profile, Ringing},
    rheology::{Nozzle, NozzleGeometry, Rheology, Shear, Viscosity},
    thermal,
};
use crate::simulation::{AUX_CODE, SUPPORT_CODES, SimFailure, SimView};

fn number(data: &Value, path: &[&str], default: f64) -> f64 {
    let mut node = data;
    for part in path {
        node = &node[*part];
    }
    node.as_f64().unwrap_or(default)
}

fn string<'a>(data: &'a Value, path: &[&str], default: &'a str) -> &'a str {
    let mut node = data;
    for part in path {
        node = &node[*part];
    }
    node.as_str().unwrap_or(default)
}

fn bool_value(data: &Value, path: &[&str], default: bool) -> bool {
    let mut node = data;
    for part in path {
        node = &node[*part];
    }
    node.as_bool().unwrap_or(default)
}

fn role_class(role: &str) -> i8 {
    match role {
        "Outer wall"
        | "Inner wall"
        | "Overhang wall"
        | "Floating vertical shell"
        | "External perimeter"
        | "Perimeter"
        | "Overhang perimeter" => 0,
        "Sparse infill"
        | "Internal solid infill"
        | "Gap infill"
        | "Internal infill"
        | "Solid infill"
        | "Gap fill" => 1,
        "Top surface" | "Bottom surface" | "Top solid infill" => 2,
        "Bridge" | "Internal Bridge" | "Bridge infill" => 3,
        "Support" | "Support transition" | "Support material" => 4,
        "Support interface" | "Support material interface" => 5,
        "Skirt" | "Brim" | "Skirt/Brim" | "Prime tower" | "Custom" | "Wipe tower" => 6,
        _ => 1,
    }
}

pub(crate) fn viscosity(model: &Value) -> Viscosity {
    Viscosity {
        d1_pa_s: number(model, &["material", "viscosity", "d1_pa_s"], 7.2e12),
        d2_c: number(model, &["material", "viscosity", "d2_c"], 58.0),
        a1: number(model, &["material", "viscosity", "a1"], 30.0),
        a2_k: number(model, &["material", "viscosity", "a2_k"], 51.6),
    }
}

pub(crate) fn thermal_material(model: &Value) -> Material {
    let glass = number(model, &["material", "glass_transition_c"], 58.0);
    let cp = number(model, &["material", "specific_heat_j_kgk"], 1800.0);
    let k = number(model, &["material", "conductivity_w_mk"], 0.13);
    Material::new(
        glass,
        number(model, &["material", "thermal", "cp_glass_25_j_kgk"], cp),
        number(
            model,
            &["material", "thermal", "cp_glass_slope_j_kgk2"],
            0.0,
        ),
        number(model, &["material", "thermal", "cp_melt_tg_j_kgk"], cp),
        number(model, &["material", "thermal", "cp_melt_slope_j_kgk2"], 0.0),
        number(model, &["material", "thermal", "k_glass_w_mk"], k),
        number(model, &["material", "thermal", "k_melt_w_mk"], k),
        6.0,
    )
}

pub struct Engine {
    pub view: SimView,
    pub limits: Value,
    pub model: Value,
    pub ambient_c: f64,
    pub bed_c: Option<f64>,
    pub filament_area_mm2: f64,
    pub density_kg_m3: f64,
    pub density_source: &'static str,
    pub specific_heat: f64,
    pub k_part: f64,
    pub glass_c: f64,
    pub nozzle_default_c: f64,
    pub nozzle_mm: f64,
    pub land_mm: f64,
    pub max_flow: Option<f64>,
    pub compliance_scale: f64,
    pub element_mm: f64,
    pub raster_mm: f64,
    pub max_elements: usize,
    pub margin_mm: f64,
    pub dynamics: bool,
    pub thermal_mode: String,
    pub nozzle: Nozzle,
    pub reference_nozzle: Nozzle,
    pub hotend: Option<HotEnd>,
    pub extruders: HashMap<u32, Extruder>,
    pub ringing: Ringing,
    pub field: Option<thermal::Field>,
    pub handles: Vec<Vec<thermal::Handle>>,
    pub trajectories: Vec<Trajectory>,
    pub surfaces: Vec<[f64; 3]>,
    pub rasters: BTreeMap<i32, Raster>,
    pub level_z: Vec<i32>,
    pub surface_cells: HashMap<(i32, i32), [f64; 5]>,
    pub first_bottom_mm: Option<f64>,
    pub chain: i32,
    pub position: Option<[f64; 3]>,
    pub tool: Option<u32>,
    pub last_extrude_line: Option<usize>,
    pub last_on_support: bool,
    pub carry_mm3: f64,
    pub carried_mm3: f64,
    pub capped_mm3: f64,
    pub capped_beads: usize,
    pub ooze_mm3: f64,
    pub commanded_mm3: f64,
    pub delivered_mm3: f64,
    pub skipped: usize,
    pub roles_seen: HashMap<String, usize>,
    pub observed_conditions: BTreeMap<String, usize>,
    pub operating_envelope: BTreeMap<String, [f64; 2]>,
    pub contact_events: Vec<Value>,
    pub geometry_feedback: bool,
    pub live_geometry: mechanics::LiveStrands,
    pub surface_tension: f64,
    pub air: lumped::Air,
    pub viscosity: Viscosity,
    pub plateau_pa: f64,
    pub swell: f64,
    pub h_body: f64,
    pub surface_cell_mm: f64,
    pub surface_depth_mm: f64,
    pub roads: Vec<mechanics::StrandGeometry>,
}

#[derive(Clone, Copy)]
struct SurfaceState {
    key: (i32, i32),
    mixed: Option<f64>,
    below: Option<f64>,
    theta_eq: f64,
    mu: f64,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        model: Value,
        limits: Value,
        ambient_c: f64,
        bed_c: Option<f64>,
        settings: &BTreeMap<String, String>,
        region: Option<[[f64; 3]; 2]>,
        element_mm: f64,
        raster_mm: f64,
        max_elements: usize,
        dynamics: bool,
        thermal_mode: &str,
    ) -> Result<Self, SimFailure> {
        if !["field", "lumped"].contains(&thermal_mode) {
            return Err(SimFailure::new(
                "invalid_argument",
                format!("--thermal {thermal_mode:?} is not field or lumped."),
                2,
            ));
        }
        let density_setting = settings
            .get("filament_density")
            .and_then(|v| super::input::first_number(v));
        let density_source = if density_setting.is_some_and(|v| v > 0.5 && v < 3.0) {
            "gcode"
        } else {
            "model"
        };
        let rho = if density_source == "gcode" {
            density_setting.unwrap() * 1000.0
        } else {
            number(&model, &["material", "density_kg_m3"], 1240.0)
        };
        let diameter = settings
            .get("filament_diameter")
            .and_then(|v| super::input::first_number(v))
            .unwrap_or(number(&model, &["material", "filament_diameter_mm"], 1.75));
        let nozzle_mm = settings
            .get("nozzle_diameter")
            .and_then(|v| super::input::first_number(v))
            .unwrap_or(number(&model, &["nozzle_mm"], 0.4));
        let nozzle_table = model["nozzle"]
            .as_object()
            .ok_or_else(|| SimFailure::new("invalid_model", "The model has no nozzle table.", 2))?;
        let key = nozzle_table
            .keys()
            .min_by(|a, b| {
                let da = (a.parse::<f64>().unwrap_or(0.0) - nozzle_mm).abs();
                let db = (b.parse::<f64>().unwrap_or(0.0) - nozzle_mm).abs();
                da.total_cmp(&db)
            })
            .ok_or_else(|| SimFailure::new("invalid_model", "The model has no nozzle table.", 2))?;
        if (key.parse::<f64>().unwrap_or(0.0) - nozzle_mm).abs() > 0.05 {
            return Err(SimFailure::new(
                "unknown_nozzle",
                format!("The model has no nozzle near {nozzle_mm} mm."),
                2,
            ));
        }
        let geometry = &nozzle_table[key];
        let geometry_values = |g: &Value| NozzleGeometry {
            orifice_diameter_mm: number(g, &["orifice_diameter_mm"], nozzle_mm),
            orifice_length_mm: number(g, &["orifice_length_mm"], 0.6),
            entrance_equivalent_length_mm: number(g, &["entrance_equivalent_length_mm"], 0.0),
            bore_diameter_mm: number(g, &["bore_diameter_mm"], 2.0),
            melt_zone_length_mm: number(g, &["melt_zone_length_mm"], 10.0),
            cone_half_angle_deg: number(g, &["cone_half_angle_deg"], 59.0),
        };
        let visc = viscosity(&model);
        let shear = Shear {
            power_law_index: number(&model, &["material", "shear", "power_law_index"], 0.3),
            tau_star_pa: number(&model, &["material", "shear", "tau_star_pa"], 3e4),
        };
        let rh = Rheology::new(
            visc,
            shear,
            number(
                &model,
                &["extrusion", "pressure_advance_reference_temp_c"],
                220.0,
            ),
        );
        let nozzle = Nozzle::new(rh.clone(), geometry_values(geometry));
        let reference_key = number(
            &model,
            &["extrusion", "pressure_advance_reference_nozzle_mm"],
            nozzle_mm,
        )
        .to_string();
        let reference = nozzle_table.get(&reference_key).unwrap_or(geometry);
        let reference_nozzle = Nozzle::new(rh, geometry_values(reference));
        let mo = &model["motion"];
        let common_kind = string(mo, &["input_shaper"], "none");
        let ringing = Ringing::new(
            [
                number(mo, &["resonance_x_hz"], 40.0),
                number(mo, &["resonance_y_hz"], 40.0),
            ],
            number(mo, &["damping_ratio"], 0.1),
            [
                Some(string(mo, &["input_shaper_x"], common_kind)),
                Some(string(mo, &["input_shaper_y"], common_kind)),
            ],
            [
                number(mo, &["shaper_x_hz"], 40.0),
                number(mo, &["shaper_y_hz"], 40.0),
            ],
            number(mo, &["shaper_damping_ratio"], 0.1),
            None,
        )
        .map_err(|e| SimFailure::new("invalid_model", e, 2))?;
        let hotend = if model["hotend"].is_object() {
            Some(HotEnd::new(
                number(&model, &["hotend", "heated_length_mm"], 20.0),
                number(&model, &["hotend", "bore_radius_mm"], 0.875),
                number(&model, &["hotend", "wall_h_w_m2k"], 474.0),
                thermal_material(&model),
                rho,
                ambient_c.max(number(&model, &["hotend", "inlet_min_c"], 0.0)),
                number(&model, &["hotend", "crystallinity"], 0.0),
                93000.0,
                12,
            ))
        } else {
            None
        };
        let cp = number(&model, &["material", "specific_heat_j_kgk"], 1800.0);
        let k_part = number(&model, &["material", "conductivity_w_mk"], 0.13);
        let surface_depth = number(&model, &["machine", "surface_depth_mm"], 1.0);
        let view = SimView {
            model: model.clone(),
            limits: limits.clone(),
            look: model["appearance"].clone(),
            region,
            ambient: ambient_c,
            glass: number(&model, &["material", "glass_transition_c"], 58.0),
            element_mm,
            raster_mm,
            object_names: vec!["unlabelled".to_owned()],
            ..SimView::default()
        };
        Ok(Self {
            view,
            limits,
            model: model.clone(),
            ambient_c,
            bed_c,
            filament_area_mm2: PI * diameter.powi(2) / 4.0,
            density_kg_m3: rho,
            density_source,
            specific_heat: cp,
            k_part,
            glass_c: visc.d2_c,
            nozzle_default_c: settings
                .get("nozzle_temperature")
                .or_else(|| settings.get("temperature"))
                .and_then(|v| super::input::first_number(v))
                .unwrap_or(220.0),
            nozzle_mm,
            land_mm: number(geometry, &["land_diameter_mm"], 0.9),
            max_flow: settings
                .get("filament_max_volumetric_speed")
                .and_then(|v| super::input::first_number(v)),
            compliance_scale: number(&model, &["calibration", "compliance_scale"], 1.0),
            element_mm,
            raster_mm,
            max_elements,
            margin_mm: 5.0,
            dynamics,
            thermal_mode: thermal_mode.to_owned(),
            nozzle,
            reference_nozzle,
            hotend,
            extruders: HashMap::new(),
            ringing,
            field: None,
            handles: Vec::new(),
            trajectories: Vec::new(),
            surfaces: Vec::new(),
            rasters: BTreeMap::new(),
            level_z: Vec::new(),
            surface_cells: HashMap::new(),
            first_bottom_mm: None,
            chain: 0,
            position: None,
            tool: None,
            last_extrude_line: None,
            last_on_support: false,
            carry_mm3: 0.0,
            carried_mm3: 0.0,
            capped_mm3: 0.0,
            capped_beads: 0,
            ooze_mm3: 0.0,
            commanded_mm3: 0.0,
            delivered_mm3: 0.0,
            skipped: 0,
            roles_seen: HashMap::new(),
            observed_conditions: BTreeMap::new(),
            operating_envelope: BTreeMap::new(),
            contact_events: Vec::new(),
            geometry_feedback: bool_value(&model, &["deposition", "geometry_feedback"], true),
            live_geometry: mechanics::LiveStrands::default(),
            surface_tension: number(
                &model,
                &["material", "surface", "surface_tension_n_m"],
                0.035,
            ),
            air: Air {
                kinematic_viscosity_m2_s: number(
                    &model,
                    &["air", "kinematic_viscosity_m2_s"],
                    2.1e-5,
                ),
                conductivity_w_mk: number(&model, &["air", "conductivity_w_mk"], 0.03),
                prandtl: number(&model, &["air", "prandtl"], 0.7),
                thermal_diffusivity_m2_s: number(
                    &model,
                    &["air", "thermal_diffusivity_m2_s"],
                    3e-5,
                ),
            },
            viscosity: visc,
            plateau_pa: number(&model, &["material", "healing", "plateau_modulus_pa"], 1e6),
            swell: number(&model, &["deposition", "strand_swell"], 1.1),
            h_body: k_part / (surface_depth * 1e-3),
            surface_cell_mm: number(&model, &["machine", "surface_cell_mm"], 1.0),
            surface_depth_mm: surface_depth,
            roads: Vec::new(),
        })
    }

    pub fn inside(&self, x: f64, y: f64, z: f64, margin_mm: f64) -> bool {
        let Some([low, high]) = self.view.region else {
            return true;
        };
        let point = [x, y, z];
        (0..3).all(|axis| {
            low[axis] - margin_mm <= point[axis] && point[axis] <= high[axis] + margin_mm
        })
    }

    fn level_key(z: f64) -> i32 {
        (z * 1000.0).round() as i32
    }

    fn ensure_level(&mut self, z: f64) -> i32 {
        let key = Self::level_key(z);
        if !self.rasters.contains_key(&key) {
            self.rasters
                .insert(key, Raster::new(key as f64 / 1000.0, self.raster_mm));
            self.level_z.push(key);
            self.level_z.sort_unstable();
            if self.level_z.len() > 24 {
                let far = *self
                    .level_z
                    .iter()
                    .max_by_key(|value| (*value - key).abs())
                    .unwrap();
                self.level_z.retain(|value| *value != far);
                self.rasters.remove(&far);
            }
        }
        key
    }

    fn break_chain(&mut self) {
        self.live_geometry.close_chain(
            &self.roads,
            number(&self.limits, &["support_fraction_min"], 0.75),
        );
        self.chain += 1;
        if self.carry_mm3 > 0.0 {
            let volume = std::mem::take(&mut self.carry_mm3);
            if volume >= 1e-3
                && let Some([x, y, z]) = self.position
                && self.inside(x, y, z, 0.0)
            {
                self.view
                    .blobs
                    .push(json!({"at_mm":[round(x,3),round(y,3),round(z,3)],
                    "volume_mm3":round(volume,5),"print_time_s":null,
                    "gcode_line":self.last_extrude_line,"kind":"carried_remnant",
                    "on_support":self.last_on_support}));
            }
        }
    }

    fn surface_state(&self, x: f64, y: f64, time_s: f64, z: f64, fan_level: f64) -> SurfaceState {
        let machine = &self.model["machine"];
        let h_nat = number(machine, &["top_surface_h_natural_w_m2k"], 8.0);
        let h_fan = number(machine, &["top_surface_h_fan_w_m2k"], 60.0);
        let h_top = h_nat + (h_fan - h_nat) * fan_level;
        let key = (
            (x / self.surface_cell_mm).floor() as i32,
            (y / self.surface_cell_mm).floor() as i32,
        );
        let exposed = [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .into_iter()
            .filter(|(dx, dy)| {
                self.surface_cells
                    .get(&(key.0 + dx, key.1 + dy))
                    .is_none_or(|state| {
                        state[2] < z - number(machine, &["side_exposure_depth_mm"], 0.6)
                    })
            })
            .count();
        let h_loss = h_top * (1.0 + exposed as f64 * self.surface_depth_mm / self.surface_cell_mm);
        let heat_capacity = self.density_kg_m3 * self.specific_heat * self.surface_depth_mm * 1e-3;
        let mu = (h_loss + self.h_body) / heat_capacity;
        let sink = self.bed_c.map_or(0.0, |bed| {
            (bed - self.ambient_c)
                * (-z.max(0.0) / number(machine, &["bed_influence_mm"], 5.0)).exp()
        });
        let theta_eq = self.h_body * sink / (h_loss + self.h_body);
        let Some(state) = self.surface_cells.get(&key) else {
            return SurfaceState {
                key,
                mixed: None,
                below: None,
                theta_eq,
                mu,
            };
        };
        let decay = (-mu * (time_s - state[1]).max(0.0)).exp();
        let mixed = theta_eq + (state[0] - theta_eq) * decay;
        let below = if z > state[2] + 1e-4 {
            mixed
        } else {
            theta_eq + (state[4] - theta_eq) * decay
        };
        SurfaceState {
            key,
            mixed: Some(mixed),
            below: Some(below),
            theta_eq,
            mu,
        }
    }

    fn heat_surface(
        &mut self,
        state: SurfaceState,
        theta_bead: f64,
        time_s: f64,
        z_mm: f64,
        footprint_mm2: f64,
        volume_mm3: f64,
    ) {
        let covered = self
            .surface_cells
            .get(&state.key)
            .filter(|old| z_mm <= old[2] + 1e-4)
            .map_or(0.0, |old| old[3]);
        let covered = (covered + footprint_mm2).min(self.surface_cell_mm.powi(2));
        let base = covered.max(footprint_mm2) * self.surface_depth_mm;
        let mixed = state.mixed.unwrap_or(0.0);
        let theta = (mixed * base + theta_bead * volume_mm3) / (base + volume_mm3);
        self.surface_cells.insert(
            state.key,
            [theta, time_s, z_mm, covered, state.below.unwrap_or(mixed)],
        );
    }

    fn extruder(&mut self, tool: u32, move_data: &ProcessMove) -> &mut Extruder {
        if !self.extruders.contains_key(&tool) {
            let extension = &self.model["extrusion"];
            let machine = ExtruderMachine {
                pressure_advance_reference_flow_mm3_s: number(
                    extension,
                    &["pressure_advance_reference_flow_mm3_s"],
                    8.0,
                ),
                pressure_advance_reference_temp_c: number(
                    extension,
                    &["pressure_advance_reference_temp_c"],
                    220.0,
                ),
                pressure_advance_default_s: number(
                    extension,
                    &["pressure_advance_default_s"],
                    0.034,
                ),
                melt_path_compliance_m3_pa: extension["melt_path_compliance_m3_pa"].as_f64(),
                melt_capacity_mm3_s: number(extension, &["melt_capacity_mm3_s"], 25.0),
                melt_limit_drop_c: number(extension, &["melt_limit_drop_c"], 15.0),
                melt_zone_volume_mm3: number(extension, &["melt_zone_volume_mm3"], 60.0),
                delayed_compliance_ratio: number(extension, &["delayed_compliance_ratio"], 0.0),
                storage_relaxation_s: number(extension, &["storage_relaxation_s"], 0.1),
            };
            let mut unit = Extruder::new(
                self.nozzle.clone(),
                machine,
                self.density_kg_m3,
                self.specific_heat,
                self.filament_area_mm2,
                0.0,
                self.ambient_c,
                None,
                Some(&self.reference_nozzle),
            );
            if let Some(advance) = move_data.pressure_advance {
                unit.pa_s = advance;
                unit.pa_source = "G-code".to_owned();
            } else if (self.nozzle.radius_m - self.reference_nozzle.radius_m).abs() < 1e-12 {
                unit.pa_s = machine.pressure_advance_default_s;
                unit.pa_source = "model default (vendor profile)".to_owned();
            } else {
                let reference_flow = machine.pressure_advance_reference_flow_mm3_s * 1e-9;
                unit.pa_s = unit.compliance_m3_pa
                    * self
                        .nozzle
                        .resistance(reference_flow, machine.pressure_advance_reference_temp_c);
                unit.pa_source = format!(
                    "assumed retuned for the {} mm nozzle (none in the G-code)",
                    self.nozzle_mm
                );
            }
            if unit.compliance_source.starts_with("derived:") {
                let reference_nozzle = number(
                    extension,
                    &["pressure_advance_reference_nozzle_mm"],
                    self.nozzle_mm,
                );
                unit.compliance_source
                    .push_str(&format!(" on the {reference_nozzle} mm nozzle"));
            }
            unit.hotend = self.hotend.clone();
            self.extruders.insert(tool, unit);
        }
        let unit = self.extruders.get_mut(&tool).unwrap();
        if let Some(advance) = move_data.pressure_advance {
            unit.pa_s = advance;
            unit.pa_source = "G-code".to_owned();
        }
        unit
    }

    pub fn move_one(&mut self, timed: &TimedMove) -> Result<(), SimFailure> {
        let move_data = &timed.move_data;
        let start = timed.started_s;
        for unit in self.extruders.values_mut() {
            unit.command_time_s = start;
        }
        self.ringing.prune(start);
        if move_data.kind == Kind::Barrier {
            // A commanded full stop starts a new modelled bead chain. This is
            // a numerical seam/restart convention, not a measured Q2 outcome.
            self.break_chain();
            return Ok(());
        }
        if move_data.kind == Kind::Dwell {
            if self.dynamics
                && let Some(tool) = self.tool
                && let Some(unit) = self.extruders.get_mut(&tool)
            {
                let (samples, _) = unit.run(
                    &[Phase {
                        seconds: move_data.seconds,
                        entry_mm_s: 0.0,
                        exit_mm_s: 0.0,
                        distance_mm: 0.0,
                    }],
                    0.0,
                    move_data.nozzle_c.unwrap_or(0.0),
                    false,
                );
                self.blob(samples.last().unwrap().1, start, move_data.line);
            }
            self.break_chain();
            return Ok(());
        }
        if move_data.tool != self.tool && move_data.tool.is_some() {
            self.tool = move_data.tool;
            self.break_chain();
        }
        if move_data.kind == Kind::Extruder {
            if self.dynamics
                && let Some(tool) = move_data.tool
            {
                let feed = move_data.feed_mm_s.unwrap_or(30.0);
                let duration = if feed != 0.0 {
                    move_data.e_cmd_mm.abs() / feed
                } else {
                    0.0
                };
                let (samples, _) = self.extruder(tool, move_data).pulse(
                    move_data.e_cmd_mm,
                    duration,
                    move_data.nozzle_c.unwrap_or(0.0),
                );
                self.blob(samples.last().unwrap().1, start, move_data.line);
            }
            self.break_chain();
            return Ok(());
        }
        if let Some(profile) = &timed.profile {
            self.ringing
                .add_move(start, profile, [timed.direction[0], timed.direction[1]]);
        }
        let length = timed
            .profile
            .as_ref()
            .map_or(move_data.length_mm, |profile| profile.length_mm);
        if move_data.kind == Kind::Travel {
            // Geometric nozzle interference is calculated from the deposited roads in the analysis pass.
            if self.dynamics
                && let (Some(tool), Some(profile)) = (move_data.tool, &timed.profile)
                && length > 0.0
            {
                let (samples, _) = self.extruder(tool, move_data).run(
                    &profile.phases,
                    move_data.e_cmd_mm / length,
                    move_data.nozzle_c.unwrap_or(0.0),
                    false,
                );
                self.travel_ooze(move_data, samples.last().unwrap().1, start);
            }
            if move_data.length_mm > 1e-3 {
                self.break_chain();
            }
            self.position = move_data.end;
            return Ok(());
        }
        for (key, value) in [
            ("ambient_c", Some(self.ambient_c)),
            ("bed_c", move_data.bed_c.or(self.bed_c)),
            ("nozzle_c", move_data.nozzle_c),
            ("feed_mm_s", move_data.feed_mm_s),
            ("height_mm", move_data.height_mm),
            ("width_mm", move_data.width_mm),
            ("part_fan", Some(move_data.fan[0])),
            ("aux_fan", Some(move_data.fan[1])),
        ] {
            if let Some(value) = value {
                let range = self
                    .operating_envelope
                    .entry(key.to_owned())
                    .or_insert([value, value]);
                range[0] = range[0].min(value);
                range[1] = range[1].max(value);
            }
        }
        let mut samples = None;
        let mut melt_c = None;
        if self.dynamics
            && let (Some(tool), Some(profile)) = (move_data.tool, &timed.profile)
            && length > 0.0
        {
            let (curve, temp) = self.extruder(tool, move_data).run(
                &profile.phases,
                move_data.e_cmd_mm / length,
                move_data.nozzle_c.unwrap_or(0.0),
                move_data.e_cmd_mm > 0.0,
            );
            self.commanded_mm3 += move_data.extrusion_mm * self.filament_area_mm2;
            samples = Some(curve);
            melt_c = Some(temp);
        }
        self.deposit(
            move_data,
            start,
            timed.duration_s,
            timed.profile.as_ref(),
            samples.as_deref(),
            melt_c,
        )?;
        self.position = move_data.end;
        Ok(())
    }

    /// Install the complete offline motor plan before depositing any material.
    /// Streaming/replay consumers retain their existing law until they provide
    /// settled lookahead; the standalone runner supplies it here.
    pub fn plan_extrusion(&mut self, moves: &[TimedMove], smooth_s: f64, max_step_s: f64) {
        let tools = moves
            .iter()
            .filter_map(|m| m.move_data.tool)
            .collect::<std::collections::BTreeSet<_>>();
        for tool in tools {
            let first = moves
                .iter()
                .find(|m| m.move_data.tool == Some(tool))
                .unwrap();
            let unit = self.extruder(tool, &first.move_data);
            let plan = crate::physics::pressure_advance::Command::for_tool(
                moves, tool, unit.pa_s, smooth_s,
            );
            unit.command = Some(std::sync::Arc::new(plan));
            unit.command_max_step_s = max_step_s;
        }
    }

    pub fn apply_observed(
        &mut self,
        timed: &mut TimedMove,
        observed: &Value,
    ) -> Result<(), SimFailure> {
        let Some(fields) = observed.as_object() else {
            return Ok(());
        };
        if fields.is_empty() {
            return Ok(());
        }
        for key in fields.keys() {
            if key != "speed_factor" {
                *self.observed_conditions.entry(key.clone()).or_default() += 1;
            }
        }
        if let Some(ambient) = fields.get("ambient_c").and_then(Value::as_f64) {
            self.ambient_c = ambient;
            let inlet = ambient.max(number(&self.model, &["hotend", "inlet_min_c"], 0.0));
            if let Some(hotend) = self.hotend.as_mut() {
                hotend.set_inlet_c(inlet);
            }
            for unit in self.extruders.values_mut() {
                unit.ambient_c = ambient;
                if let Some(hotend) = unit.hotend.as_mut() {
                    hotend.set_inlet_c(inlet);
                }
            }
        }
        if let Some(bed) = fields.get("bed_c").and_then(Value::as_f64) {
            self.bed_c = Some(bed);
        }
        if let Some(nozzle) = fields.get("nozzle_c").and_then(Value::as_f64) {
            timed.move_data.nozzle_c = Some(nozzle);
        }
        if let Some(pa) = fields.get("pressure_advance").and_then(Value::as_f64) {
            timed.move_data.pressure_advance = Some(pa);
        }
        for (index, key) in [(0, "part_fan"), (1, "aux_fan")] {
            if let Some(fan) = fields.get(key).and_then(Value::as_f64) {
                timed.move_data.fan[index] = fan.clamp(0.0, 1.0);
            }
        }
        if let Some(factor) = fields.get("extrude_factor").and_then(Value::as_f64) {
            let ratio = factor / timed.move_data.extrusion_factor.max(1e-9);
            timed.move_data.extrusion_mm *= ratio;
            timed.move_data.e_cmd_mm *= ratio;
        }
        if let Some(field) = self.field.as_mut() {
            field
                .set_boundary(
                    timed.started_s,
                    Some(self.ambient_c),
                    self.bed_c,
                    Some(timed.move_data.fan[0]),
                )
                .map_err(|e| SimFailure::new("thermal_engine", e, 4))?;
        }
        Ok(())
    }

    fn blob(&mut self, volume_mm3: f64, time_s: f64, line: usize) {
        self.ooze_mm3 += volume_mm3;
        if volume_mm3 < 1e-4 {
            return;
        }
        if let Some([x, y, z]) = self.position
            && self.inside(x, y, z, 0.0)
        {
            self.view
                .blobs
                .push(json!({"at_mm":[round(x,3),round(y,3),round(z,3)],
                "volume_mm3":round(volume_mm3,5),"print_time_s":round(time_s,2),
                "gcode_line":line,"on_support":self.last_on_support}));
        }
    }

    fn surge_blob(&mut self, volume_mm3: f64, position: [f64; 3], time_s: f64, line: usize) {
        if volume_mm3 >= 1e-3 && self.inside(position[0], position[1], position[2], 0.0) {
            self.view.blobs.push(
                json!({"at_mm":[round(position[0],3),round(position[1],3),round(position[2],3)],
                "volume_mm3":round(volume_mm3,5),"print_time_s":round(time_s,2),
                "gcode_line":line,"kind":"surge_beyond_land","on_support":self.last_on_support}),
            );
        }
    }

    fn travel_ooze(&mut self, move_data: &ProcessMove, volume_mm3: f64, time_s: f64) {
        self.ooze_mm3 += volume_mm3;
        if volume_mm3 < 1e-5 {
            return;
        }
        let (Some(a), Some(b)) = (move_data.start, move_data.end) else {
            return;
        };
        let length = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        // A layer comment describes deposition, not the height of a lifted travel.
        // Query the deposited bead volume at the actual XYZ point. A filled footprint
        // several millimetres below the nozzle cannot absorb ooze along this move.
        let count = (length / 0.5) as usize;
        let count = count.max(2);
        let (mut air, mut first, mut last) = (0, None, None);
        for index in 0..=count {
            let fraction = index as f64 / count as f64;
            let x = a[0] + (b[0] - a[0]) * fraction;
            let y = a[1] + (b[1] - a[1]) * fraction;
            let z = a[2] + (b[2] - a[2]) * fraction;
            let solid = self.rasters.values().any(|r| {
                let index = r.get(x, y);
                if index < 0 || z > r.z_mm + 1e-3 {
                    return false;
                }
                self.view
                    .height
                    .get(index as usize)
                    .is_some_and(|height| z >= r.z_mm - height - 1e-3)
            });
            if !solid {
                air += 1;
                if first.is_none() {
                    first = Some(fraction);
                }
                last = Some(fraction);
            }
        }
        if air == 0 {
            return;
        }
        let (first, last) = (first.unwrap(), last.unwrap());
        let start_t = (first - 1.0 / count as f64).max(0.0);
        let end_t = (last + 1.0 / count as f64).min(1.0);
        let mut start = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * start_t);
        let mut end = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * end_t);
        let span = distance3(start, end);
        let diameter =
            (4.0 * volume_mm3 * (air as f64 / (count + 1) as f64) / (PI * span.max(1e-3))).sqrt();
        if diameter < number(&self.model, &["appearance", "string_min_diameter_mm"], 0.02)
            || span < 0.5
        {
            return;
        }
        if let Some(region) = self.view.region {
            let Some((clipped_start, clipped_end)) = clip_segment_xyz(start, end, region) else {
                return;
            };
            start = clipped_start;
            end = clipped_end;
        }
        let span = distance3(start, end);
        if span < 0.5 {
            return;
        }
        self.view
            .strings
            .push(json!({"from_mm":start.map(|v| round(v,3)),
            "to_mm":end.map(|v| round(v,3)),"span_mm":round(span,2),
            "diameter_mm":round(diameter,4),"ooze_mm3":round(volume_mm3,5),
            "print_time_s":round(time_s,2),"gcode_line":move_data.line}));
    }

    fn deposit(
        &mut self,
        seg: &ProcessMove,
        start_s: f64,
        duration_s: f64,
        profile: Option<&Profile>,
        samples: Option<&[(f64, f64)]>,
        melt_c: Option<f64>,
    ) -> Result<(), SimFailure> {
        let (Some(a), Some(b)) = (seg.start, seg.end) else {
            return Ok(());
        };
        let length = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        if length <= 1e-6 || (samples.is_none() && seg.extrusion_mm <= 0.0) {
            return Ok(());
        }
        self.last_extrude_line = Some(seg.line);
        let class = role_class(&seg.role);
        self.last_on_support = SUPPORT_CODES.contains(&class);
        if length < 0.05 {
            let volume = samples.map_or(seg.extrusion_mm * self.filament_area_mm2, |curve| {
                volume_between(curve, 0.0, curve.last().unwrap().0)
            });
            self.carry_mm3 += volume;
            self.carried_mm3 += volume;
            if samples.is_some() {
                self.delivered_mm3 += volume;
            }
            return Ok(());
        }
        *self.roles_seen.entry(seg.role.clone()).or_default() += 1;
        if class == AUX_CODE && seg.role == "Custom" {
            return Ok(());
        }
        let nominal = seg.extrusion_mm * self.filament_area_mm2 / length;
        let z = a[2].max(b[2]);
        let last_level = self.level_z.last().map(|key| *key as f64 / 1000.0);
        let height = seg.height_mm.unwrap_or_else(|| {
            last_level
                .filter(|last| z - last > 0.02)
                .map_or(0.2, |last| z - last)
        });
        if self.first_bottom_mm.is_none() {
            self.first_bottom_mm = Some(z - height);
        }
        // Locate support transitions before subdividing for numerical work.
        // Averaging a narrow anchor into a long element changes bridge topology.
        let contacts =
            self.support_boundaries(seg, a, b, height, nominal, start_s, duration_s, profile);
        let element_mm = self.element_mm;
        let intervals = contacts.windows(2).flat_map(|interval| {
            let lo = interval[0];
            let extent = interval[1] - lo;
            let pieces = (extent * length / element_mm).ceil().max(1.0) as usize;
            // Stream subdivisions: cropped-out or non-depositing pieces must
            // not consume the retained element budget or allocate a large cut list.
            (0..pieces).map(move |k| {
                [
                    lo + extent * k as f64 / pieces as f64,
                    lo + extent * (k + 1) as f64 / pieces as f64,
                ]
            })
        });
        let outer = matches!(
            seg.role.as_str(),
            "Outer wall" | "External perimeter" | "Overhang wall" | "Overhang perimeter"
        );
        let melt = melt_c.unwrap_or(seg.nozzle_c.unwrap_or(self.nozzle_default_c));
        for interval in intervals {
            let left = interval[0];
            let right = interval[1];
            let piece_mm = length * (right - left);
            let start = [a[0] + (b[0] - a[0]) * left, a[1] + (b[1] - a[1]) * left];
            let end = [a[0] + (b[0] - a[0]) * right, a[1] + (b[1] - a[1]) * right];
            let z_piece = a[2] + (b[2] - a[2]) * right;
            let (mx, my) = ((start[0] + end[0]) / 2.0, (start[1] + end[1]) / 2.0);
            let (ta, tb) = profile.map_or((duration_s * left, duration_s * right), |p| {
                (p.time_at(length * left), p.time_at(length * right))
            });
            let mut area =
                samples.map_or(nominal, |curve| volume_between(curve, ta, tb) / piece_mm);
            if samples.is_some() {
                self.delivered_mm3 += area * piece_mm;
            }
            if self.carry_mm3 > 0.0 {
                area += std::mem::take(&mut self.carry_mm3) / piece_mm;
            }
            let limit = (self.land_mm - height) * height + PI * height * height / 4.0;
            if area > limit && self.inside(mx, my, z_piece, self.margin_mm) {
                let excess = (area - limit) * piece_mm;
                area = limit;
                self.capped_mm3 += excess;
                self.capped_beads += 1;
                self.surge_blob(
                    excess,
                    [mx, my, z_piece],
                    start_s + (ta + tb) / 2.0,
                    seg.line,
                );
            }
            if !self.inside(mx, my, z_piece, self.margin_mm) {
                self.skipped += 1;
                self.break_chain();
                continue;
            }
            if area < 0.004 {
                self.break_chain();
                continue;
            }
            self.element(
                seg,
                class,
                start,
                end,
                z_piece,
                piece_mm,
                area,
                height,
                start_s + (ta + tb) / 2.0,
                melt,
                if nominal > 0.0 { area / nominal } else { 0.0 },
                outer,
                nominal * seg.feed_mm_s.unwrap_or(0.0),
            )?;
        }
        Ok(())
    }

    /// Topmost reachable support at a point. Shared by boundary finding and
    /// contact integration, so live sag cannot use a different gap convention.
    fn support_hit(
        &mut self,
        point: [f64; 2],
        z: f64,
        height: f64,
        area: f64,
        time: f64,
    ) -> Option<(i32, f64, bool)> {
        let bottom = z - height;
        let lo = bottom - number(&self.limits, &["support_gap_window_mm"], 0.5);
        let hi = bottom + 0.02 + 0.25 * height;
        for k in (0..self.level_z.len()).rev() {
            let key = self.level_z[k];
            let top = key as f64 / 1000.0;
            if top < lo || top > hi || top >= z - 1e-3 {
                continue;
            }
            let found = self
                .rasters
                .get(&key)
                .map_or(-1, |r| r.get(point[0], point[1]));
            if found < 0 {
                continue;
            }
            let drop = self.live_drop(found as usize, time);
            let gap = (bottom - top + drop).max(0.0);
            if drop > 0.0 && bead::gap_contact(area, height, gap, self.swell, 0.04) <= 0.0 {
                continue;
            }
            return Some((found, gap, drop > 0.0));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn support_boundaries(
        &mut self,
        seg: &ProcessMove,
        a: [f64; 3],
        b: [f64; 3],
        height: f64,
        area: f64,
        start_s: f64,
        duration_s: f64,
        profile: Option<&Profile>,
    ) -> Vec<f64> {
        let bed_top = self.first_bottom_mm.unwrap_or(0.0);
        let offset = number(&self.model, &["deposition", "bed_z_offset_mm"], 0.0);
        let xy_length = (b[0] - a[0]).hypot(b[1] - a[1]);
        if a[2].max(b[2]) - height <= bed_top + 0.05 || xy_length <= 1e-9 {
            return vec![0.0, 1.0];
        }
        let normal = [-(b[1] - a[1]) / xy_length, (b[0] - a[0]) / xy_length];
        let width = seg.width_mm.unwrap_or((area / height).max(0.3));
        let mut candidates = vec![0.0, 1.0];
        for across in [-0.375, -0.125, 0.125, 0.375] {
            let start = [
                a[0] + normal[0] * across * width,
                a[1] + normal[1] * across * width,
            ];
            let end = [
                b[0] + normal[0] * across * width,
                b[1] + normal[1] * across * width,
            ];
            grid_crossings(start, end, self.raster_mm, &mut candidates);
        }
        // A sloped move can also enter/leave the vertical contact window.
        if (b[2] - a[2]).abs() > 1e-9 {
            let mut levels = vec![bed_top + height + 0.05];
            for key in &self.level_z {
                let top = *key as f64 / 1000.0;
                levels.extend([
                    top + height + number(&self.limits, &["support_gap_window_mm"], 0.5),
                    top + 0.75 * height - 0.02,
                    top + 0.001,
                ]);
            }
            for level in levels {
                let t = (level - offset - a[2]) / (b[2] - a[2]);
                if t > 0.0 && t < 1.0 {
                    candidates.push(t);
                }
            }
        }
        candidates.sort_unstable_by(f64::total_cmp);
        candidates.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
        let floor = number(&self.limits, &["support_fraction_min"], 0.75);
        let length = distance3(a, b);
        let mut cuts = vec![0.0];
        let mut previous = None;
        for interval in candidates.windows(2) {
            let t = (interval[0] + interval[1]) / 2.0;
            let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            let z = a[2] + (b[2] - a[2]) * t + offset;
            let time = start_s + profile.map_or(duration_s * t, |p| p.time_at(length * t));
            let anchored = if z - height <= bed_top + 0.05 {
                true
            } else {
                let hits = [-0.375, -0.125, 0.125, 0.375]
                    .into_iter()
                    .filter(|across| {
                        self.support_hit(
                            [
                                p[0] + normal[0] * across * width,
                                p[1] + normal[1] * across * width,
                            ],
                            z,
                            height,
                            area,
                            time,
                        )
                        .is_some()
                    })
                    .count();
                hits as f64 / 4.0 >= floor
            };
            if previous.is_some_and(|value| value != anchored) {
                cuts.push(interval[0]);
            }
            previous = Some(anchored);
        }
        cuts.push(1.0);
        cuts
    }

    /// Sample the causal strand model without changing its contact-query cache.
    /// Open chains remain open: future anchors must not affect past geometry.
    pub fn playback_drops(&mut self, time_s: f64) -> Vec<f32> {
        let original = self.live_geometry.clone();
        let drops = (0..self.view.len())
            .map(|k| self.live_drop(k, time_s) as f32)
            .collect();
        self.live_geometry = original;
        drops
    }

    fn live_drop(&mut self, index: usize, time_s: f64) -> f64 {
        if !self.geometry_feedback {
            return 0.0;
        }
        let view = &self.view;
        let roads = &self.roads;
        let trajectories = &self.trajectories;
        let visc = self.viscosity;
        let rho = self.density_kg_m3;
        let compliance_scale = self.compliance_scale;
        self.live_geometry.drop_mm(
            roads,
            index,
            time_s,
            self.first_bottom_mm.unwrap_or(0.0),
            |i, j, before, after, age| {
                let start = [view.x0[i], view.y0[i], view.z[i]];
                let end = [view.x1[j], view.y1[j], view.z[j]];
                let chord = distance3(start, end);
                let diameter = view.width[i..=j].iter().sum::<f64>() / (j - i + 1) as f64;
                if let (Some(_), Some(after)) = (before, after) {
                    let mid = (i + j) / 2;
                    let traverse = view.t[after] - view.t[i];
                    let horizon = (age - traverse).max(0.0);
                    let compliance = lumped::span_compliance(
                        chord,
                        traverse,
                        view.t[mid] - view.t[i],
                        trajectories[mid],
                        view.ambient_at_deposition[mid],
                        visc,
                        horizon,
                    );
                    lumped::sag_from_compliance(compliance, diameter, chord, rho, compliance_scale)
                } else {
                    let root = if before.is_some() { i } else { j };
                    let held = view.t[j] - view.t[i];
                    lumped::dangling_droop_mm(
                        chord,
                        diameter,
                        held,
                        trajectories[root],
                        held,
                        view.ambient_at_deposition[root],
                        visc,
                        rho,
                        compliance_scale,
                        (age - held).max(0.0),
                    )
                }
            },
        )
    }

    fn new_field(&self) -> thermal::Field {
        let machine = &self.model["machine"];
        let thermal_model = &self.model["material"]["thermal"];
        let props = thermal::Properties {
            density_kg_m3: self.density_kg_m3,
            specific_heat_j_kgk: self.specific_heat,
            conductivity_w_mk: self.k_part,
            emissivity: number(thermal_model, &["emissivity"], 0.92),
            bed_contact_w_m2k: number(machine, &["bed_contact_w_m2k"], 250.0),
            natural_h_w_m2k: number(machine, &["top_surface_h_natural_w_m2k"], 8.0),
            edge_length_mm: number(machine, &["edge_length_mm"], 0.5),
            plate_length_mm: number(machine, &["plate_length_mm"], 10.0),
            wind_from_deg: machine["wind_from_deg"].as_f64().filter(|v| *v >= 0.0),
            fan_penetration_mm: number(machine, &["fan_penetration_mm"], 0.0),
            fan_shadow_cells: number(machine, &["fan_shadow_cells"], 24.0) as usize,
        };
        let config = thermal::Config {
            ambient_c: self.ambient_c,
            bed_c: self.bed_c,
            first_bottom_mm: self.first_bottom_mm.unwrap_or(0.0),
            cell_mm: number(machine, &["thermal_cell_mm"], self.nozzle_mm / 3.0),
            sublayers: number(machine, &["thermal_sublayers"], 2.0) as usize,
            keep_cells: 16,
            body_below_mm: self
                .view
                .region
                .map(|box_mm| box_mm[0][2] - self.margin_mm + 1.0),
            fan_speed_m_s: number(machine, &["part_fan_air_speed_m_s"], 4.0),
            air: thermal::Air {
                kinematic_viscosity_m2_s: self.air.kinematic_viscosity_m2_s,
                conductivity_w_mk: self.air.conductivity_w_mk,
                prandtl: self.air.prandtl,
            },
        };
        thermal::Field::new(
            props,
            thermal::Viscosity {
                d1_pa_s: self.viscosity.d1_pa_s,
                d2_c: self.viscosity.d2_c,
                a1: self.viscosity.a1,
                a2_k: self.viscosity.a2_k,
            },
            config,
            Some(thermal_material(&self.model)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn element(
        &mut self,
        seg: &ProcessMove,
        class: i8,
        start: [f64; 2],
        end: [f64; 2],
        mut z: f64,
        piece_mm: f64,
        area_mm2: f64,
        mut height: f64,
        time_s: f64,
        melt_c: f64,
        flow_ratio: f64,
        outer: bool,
        cmd_flow: f64,
    ) -> Result<(), SimFailure> {
        if self.view.len() >= self.max_elements {
            return Err(SimFailure::new(
                "element_budget",
                format!(
                    "More than {} bead elements in the analysed region.",
                    self.max_elements
                ),
                2,
            ));
        }
        let index = self.view.len();
        let (mx, my) = ((start[0] + end[0]) / 2.0, (start[1] + end[1]) / 2.0);
        let xy_mm = (end[0] - start[0]).hypot(end[1] - start[1]).max(1e-12);
        let direction = [(end[0] - start[0]) / xy_mm, (end[1] - start[1]) / xy_mm];
        let normal = [-direction[1], direction[0]];
        let z_offset = number(&self.model, &["deposition", "bed_z_offset_mm"], 0.0);
        let first = z - height <= self.first_bottom_mm.unwrap_or(0.0) + 0.05;
        z += z_offset;
        if first {
            height += z_offset;
            if height <= 0.0 {
                return Err(SimFailure::new(
                    "nozzle_below_bed",
                    "First-layer gap is nonpositive with the supplied Z offset.",
                    2,
                ));
            }
        }
        let bottom = z - height;
        let mut rests = 0_i8;
        let supported;
        let mut gap = 0.0;
        let mut under = -1_i32;
        if bottom <= self.first_bottom_mm.unwrap_or(0.0) + 0.05 {
            rests = 3;
            supported = 1.0;
        } else {
            let nominal_w = seg.width_mm.unwrap_or((area_mm2 / height).max(0.3));
            let (mut hits, mut gaps, mut support_hits, mut model_hits) = (0, 0.0, 0, 0);
            for along in [0.25, 0.75] {
                let point = [
                    start[0] + (end[0] - start[0]) * along,
                    start[1] + (end[1] - start[1]) * along,
                ];
                for across in [-0.375, -0.125, 0.125, 0.375] {
                    let sample = [
                        point[0] + normal[0] * across * nominal_w,
                        point[1] + normal[1] * across * nominal_w,
                    ];
                    if let Some((found, actual_gap, moved)) =
                        self.support_hit(sample, z, height, area_mm2, time_s)
                    {
                        self.live_geometry.changed_contacts += usize::from(moved);
                        hits += 1;
                        gaps += actual_gap;
                        if SUPPORT_CODES.contains(&self.view.cls[found as usize]) {
                            support_hits += 1;
                            under = found;
                        } else {
                            model_hits += 1;
                        }
                    }
                }
            }
            supported = hits as f64 / 8.0;
            if hits > 0 {
                gap = gaps / hits as f64;
                rests = if support_hits > model_hits { 2 } else { 1 };
            }
        }

        let current_key = self.ensure_level(z);
        let mut lateral = 0.0;
        let width_guess = seg.width_mm.unwrap_or((area_mm2 / height).max(0.3));
        for side in [-1.0, 1.0] {
            let offset = width_guess / 2.0 + 0.1;
            let found = self.rasters.get(&current_key).map_or(-1, |r| {
                r.get(
                    mx + normal[0] * offset * side,
                    my + normal[1] * offset * side,
                )
            });
            if found >= 0
                && !(self.view.chains[found as usize] == self.chain && index - (found as usize) < 4)
            {
                lateral += 0.5;
            }
        }
        let unsupported = supported < number(&self.limits, &["support_fraction_min"], 0.75);
        let section = bead::cross_section(area_mm2, height, !unsupported && class != 3);
        let mut width = section.width_mm;
        let thickness = section.height_mm;
        let bulge = section.bulge_mm;
        let equivalent = (4.0 * area_mm2 / PI).sqrt();
        let perimeter = if section.regime == bead::Regime::Squished {
            2.0 * (width - thickness) + PI * thickness
        } else {
            PI * thickness
        };
        let contact_mm = supported * width + lateral * thickness;
        let exposed_mm = (perimeter - contact_mm).max(0.2 * perimeter);
        let part_fan = seg.fan[0];
        let aux_fan = seg.fan[1];
        let machine = &self.model["machine"];
        let air_speed = (part_fan * number(machine, &["part_fan_air_speed_m_s"], 4.0))
            .hypot(aux_fan * number(machine, &["aux_fan_air_speed_m_s"], 3.0));
        let fan_level =
            (air_speed / number(machine, &["part_fan_air_speed_m_s"], 4.0).max(1e-9)).min(1.0);
        let surface_state = self.surface_state(mx, my, time_s, z, fan_level);
        let (theta_sub, theta_eq, mu) = if let Some(bed) = self.bed_c.filter(|_| rests == 3) {
            let theta = bed - self.ambient_c;
            (theta, theta, 0.0)
        } else {
            (
                surface_state.below.unwrap_or(surface_state.theta_eq),
                surface_state.theta_eq,
                surface_state.mu,
            )
        };
        let theta0 = melt_c - number(machine, &["nozzle_exit_drop_c"], 5.0) - self.ambient_c;
        let heat_capacity = self.density_kg_m3 * self.specific_heat * area_mm2 * 1e-6;
        let h_air = lumped::strand_h(
            equivalent * 1e-3,
            air_speed,
            theta0,
            self.ambient_c,
            self.air,
        );
        let lam_air = h_air * exposed_mm * 1e-3 / heat_capacity;
        let lam_sub = if contact_mm > 0.0 {
            number(machine, &["contact_conductance_w_m2k"], 500.0) * contact_mm * 1e-3
                / heat_capacity
        } else {
            0.0
        };
        let surface = theta_sub - theta_eq;
        let traj = lumped::trajectory(theta0, lam_air, lam_sub, theta_eq, surface, mu);
        self.heat_surface(
            surface_state,
            theta0,
            time_s,
            z,
            width * piece_mm,
            area_mm2 * piece_mm,
        );
        if let Some(current) = self.rasters.get_mut(&current_key) {
            current.paint(start, end, width / 2.0, index as i32);
        }
        let contact = match rests {
            3 => 1.0,
            1 => {
                supported
                    * if gap > 0.0 {
                        bead::gap_contact(area_mm2, height, gap, self.swell, 0.04)
                    } else {
                        1.0
                    }
            }
            2 => supported * bead::gap_contact(area_mm2, height, gap, self.swell, 0.04),
            _ => 0.0,
        };
        let mut substrate_field = None;
        let mut handles = Vec::new();
        if self.thermal_mode == "field" {
            if self.field.is_none() {
                self.field = Some(self.new_field());
            }
            let result = self
                .field
                .as_mut()
                .unwrap()
                .deposit(thermal::Deposition {
                    time_s,
                    start_xy: start,
                    end_xy: end,
                    z_top_mm: z,
                    height_mm: height,
                    volume_mm3: area_mm2 * piece_mm,
                    width_mm: width,
                    melt_c: self.ambient_c + theta0,
                    contact,
                    gap_mm: gap,
                    fan_level,
                })
                .map_err(|e| SimFailure::new("thermal_engine", e, 4))?;
            substrate_field = result.0;
            handles = result.1;
        }
        let (mut weld, mut fill_top, mut fill_bottom) = (-1.0, 0.0, 0.0);
        let width0 = width;
        if section.regime != bead::Regime::Free {
            let fluidity = if matches!(rests, 1..=3) {
                lumped::interface_fluidity(
                    traj,
                    theta_eq,
                    surface,
                    mu,
                    self.ambient_c,
                    self.viscosity,
                    60.0,
                )
            } else {
                0.0
            };
            if rests == 1 || rests == 2 {
                weld = (PI.powi(2) * self.plateau_pa / 12.0 * fluidity)
                    .min(1.0)
                    .powf(0.25);
            }
            let squeeze_top = if lateral > 0.0 {
                number(&self.model, &["appearance", "squeeze_fill_top"], 0.5)
            } else {
                number(&self.model, &["appearance", "squeeze_fill_free"], 0.1)
            };
            let squeeze_bottom = if rests == 3 {
                number(&self.model, &["appearance", "squeeze_fill_bed"], 0.5)
            } else {
                number(&self.model, &["appearance", "squeeze_fill_bottom"], 0.2)
            };
            fill_top = bead::corner_fill(squeeze_top, fluidity, self.surface_tension, bulge);
            fill_bottom = bead::corner_fill(squeeze_bottom, fluidity, self.surface_tension, bulge);
            let shape = bead::polygon_area(&bead::profile(
                width,
                thickness,
                fill_top,
                fill_bottom,
                Some(bulge),
                6,
            ));
            if shape > area_mm2 && thickness > 0.0 {
                width = (width - (shape - area_mm2) / thickness).max(0.5 * width);
            }
        }
        let offset = if outer {
            self.ringing.offset(time_s)
        } else {
            [0.0; 2]
        };
        let flow = area_mm2 * seg.feed_mm_s.unwrap_or(0.0);
        let view = &mut self.view;
        view.x0.push(start[0]);
        view.y0.push(start[1]);
        view.x1.push(end[0]);
        view.y1.push(end[1]);
        view.z.push(z);
        view.width.push(width);
        view.height.push(thickness);
        view.area.push(area_mm2);
        view.support.push(supported);
        view.lateral.push(lateral);
        view.gap.push(gap);
        view.substrate_c
            .push(substrate_field.unwrap_or(self.ambient_c + theta_sub));
        view.weld.push(weld);
        view.sag.push(0.0);
        view.droop.push(0.0);
        view.flow.push(flow);
        view.value.push(0.0);
        view.melt_c.push(melt_c);
        view.flow_ratio.push(flow_ratio);
        view.fill_top.push(fill_top);
        view.fill_bottom.push(fill_bottom);
        view.bulge.push(bulge);
        view.off_x.push(offset[0]);
        view.off_y.push(offset[1]);
        view.cmd_flow.push(cmd_flow);
        view.width0.push(width0);
        view.weld_lumped.push(weld);
        view.contact.push(contact);
        view.vit_sub.push(f64::NAN);
        view.ambient_at_deposition.push(self.ambient_c);
        view.line.push(seg.line as i32);
        view.tool.push(seg.tool.unwrap_or(0));
        view.chains.push(self.chain);
        view.under.push(under);
        view.cls.push(class);
        view.rests.push(rests);
        view.severity.push(0);
        view.regime.push(match section.regime {
            bead::Regime::Squished => 0,
            bead::Regime::Starved => 1,
            bead::Regime::Free => 2,
        });
        view.outer.push(outer as i8);
        view.depth.push(0);
        view.t.push(time_s);
        let object_name = if seg.object_name.is_empty() {
            "unlabelled"
        } else {
            &seg.object_name
        };
        let object_id = view
            .object_names
            .iter()
            .position(|name| name == object_name)
            .unwrap_or_else(|| {
                view.object_names.push(object_name.to_owned());
                view.object_names.len() - 1
            });
        view.object_id.push(object_id as i32);
        self.roads.push(mechanics::StrandGeometry {
            start: [start[0], start[1], z],
            end: [end[0], end[1], z],
            z_mm: z,
            height_mm: thickness,
            width_mm: width,
            support_fraction: supported,
            deposit_time_s: time_s,
        });
        self.trajectories.push(traj);
        self.surfaces.push([theta_eq, surface, mu]);
        self.handles.push(handles);
        Ok(())
    }

    pub fn finish(&mut self, clock_end: f64) -> Result<(), SimFailure> {
        if self.carry_mm3 > 0.0 {
            self.break_chain();
        }
        self.live_geometry.close_chain(
            &self.roads,
            number(&self.limits, &["support_fraction_min"], 0.75),
        );
        let Some(field) = self.field.as_mut() else {
            return Ok(());
        };
        field
            .finish(clock_end, 240.0)
            .map_err(|e| SimFailure::new("thermal_engine", e, 4))?;
        for k in 0..self.view.len() {
            if self.view.regime[k] == 2 {
                continue;
            }
            let (degree, top, bottom) = field.healing(&self.handles[k], self.plateau_pa);
            if let Some(value) = field.vitrification_substrate(&self.handles[k]) {
                self.view.vit_sub[k] = value;
            }
            let rests = self.view.rests[k];
            self.view.weld[k] = if (rests == 1 || rests == 2) && degree >= 0.0 {
                degree
            } else {
                -1.0
            };
            let top_squeeze = if self.view.lateral[k] > 0.0 {
                number(&self.view.look, &["squeeze_fill_top"], 0.5)
            } else {
                number(&self.view.look, &["squeeze_fill_free"], 0.1)
            };
            let bottom_squeeze = if rests == 3 {
                number(&self.view.look, &["squeeze_fill_bed"], 0.5)
            } else {
                number(&self.view.look, &["squeeze_fill_bottom"], 0.2)
            };
            self.view.fill_top[k] =
                bead::corner_fill(top_squeeze, top, self.surface_tension, self.view.bulge[k]);
            self.view.fill_bottom[k] = bead::corner_fill(
                bottom_squeeze,
                if rests == 0 { 0.0 } else { bottom },
                self.surface_tension,
                self.view.bulge[k],
            );
            let width0 = self.view.width0[k];
            let height = self.view.height[k];
            let shape = bead::polygon_area(&bead::profile(
                width0,
                height,
                self.view.fill_top[k],
                self.view.fill_bottom[k],
                Some(self.view.bulge[k]),
                6,
            ));
            if shape > self.view.area[k] && height > 0.0 {
                self.view.width[k] =
                    (width0 - (shape - self.view.area[k]) / height).max(0.5 * width0);
            }
        }
        Ok(())
    }
}

fn round(value: f64, decimals: i32) -> f64 {
    let factor = 10.0_f64.powi(decimals);
    (value * factor).round() / factor
}

fn distance3(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn clip_segment_xyz(
    a: [f64; 3],
    b: [f64; 3],
    region: [[f64; 3]; 2],
) -> Option<([f64; 3], [f64; 3])> {
    let ([x0, y0, z0], [x1, y1, z1]) = (region[0], region[1]);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (p, q) in [
        (-(b[0] - a[0]), a[0] - x0),
        (b[0] - a[0], x1 - a[0]),
        (-(b[1] - a[1]), a[1] - y0),
        (b[1] - a[1], y1 - a[1]),
        (-(b[2] - a[2]), a[2] - z0),
        (b[2] - a[2], z1 - a[2]),
    ] {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let r = q / p;
        if p < 0.0 {
            t0 = t0.max(r);
        } else {
            t1 = t1.min(r);
        }
        if t0 > t1 {
            return None;
        }
    }
    Some((
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t0),
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t1),
    ))
}

#[cfg(test)]
mod travel_string_tests {
    use super::super::process::Parser;
    use super::*;

    fn engine() -> Engine {
        let model: toml::Value =
            toml::from_str(include_str!("../../profiles/sim/q2-pla-generic.toml")).unwrap();
        let mut engine = Engine::new(
            serde_json::to_value(model).unwrap(),
            json!({}),
            25.0,
            Some(60.0),
            &BTreeMap::new(),
            None,
            0.5,
            0.1,
            100,
            true,
            "lumped",
        )
        .unwrap();
        let mut base = Raster::new(2.6, 0.1);
        base.paint([0.0, 0.0], [10.0, 0.0], 1.0, 0);
        engine.rasters.insert(2600, base);
        engine.level_z.push(2600);
        engine.view.height.push(0.12);
        engine
    }

    fn travel(a: [f64; 3], b: [f64; 3]) -> ProcessMove {
        let mut parser = Parser::new(1.0, 0.01, 100).unwrap();
        for (line, code) in [
            "G90".to_owned(),
            "M83".to_owned(),
            format!("G1 X{} Y{} Z{} F600", a[0], a[1], a[2]),
        ]
        .iter()
        .enumerate()
        {
            parser.consume(line + 1, code).unwrap();
        }
        let mut mv = parser
            .consume(4, &format!("G1 X{} Y{} Z{} F600", b[0], b[1], b[2]))
            .unwrap()
            .pop()
            .unwrap();
        // Stale deposition Z, just as in a retracted lift above the base.
        mv.layer_z = Some(2.6);
        mv
    }

    #[test]
    fn lifted_travel_over_filled_base_is_air_at_actual_height() {
        for z in [2.8, 8.4] {
            let mut sim = engine();
            sim.travel_ooze(&travel([1.0, 0.0, z], [9.0, 0.0, z]), 0.01, 0.0);
            assert_eq!(sim.view.strings.len(), 1, "lift at {z}");
            assert_eq!(sim.view.strings[0]["from_mm"][2], z);
            assert_eq!(sim.view.strings[0]["to_mm"][2], z);
            assert_eq!(sim.ooze_mm3, 0.01);
        }
    }

    #[test]
    fn touching_material_or_zero_ooze_does_not_make_air_string() {
        let mut sim = engine();
        sim.travel_ooze(&travel([1.0, 0.0, 2.6], [9.0, 0.0, 2.6]), 0.01, 0.0);
        assert!(sim.view.strings.is_empty());
        sim.travel_ooze(&travel([1.0, 0.0, 8.4], [9.0, 0.0, 8.4]), 0.0, 0.0);
        assert!(sim.view.strings.is_empty());
        let mut upper = Raster::new(8.4, 0.1);
        upper.paint([0.0, 0.0], [10.0, 0.0], 1.0, 0);
        sim.rasters.insert(8400, upper);
        sim.travel_ooze(&travel([1.0, 0.0, 8.4], [9.0, 0.0, 8.4]), 0.01, 0.0);
        assert!(
            sim.view.strings.is_empty(),
            "actual raised material absorbs ooze"
        );
    }

    #[test]
    fn vertical_and_sloped_strings_keep_three_dimensional_endpoints() {
        for end in [[1.0, 0.0, 8.4], [9.0, 0.0, 8.4]] {
            let mut sim = engine();
            sim.travel_ooze(&travel([1.0, 0.0, 2.6], end), 0.1, 0.0);
            assert_eq!(sim.view.strings.len(), 1);
            let s = &sim.view.strings[0];
            assert!(s["to_mm"][2].as_f64().unwrap() > s["from_mm"][2].as_f64().unwrap());
            assert!(s["span_mm"].as_f64().unwrap() >= 5.7);
        }
    }

    #[test]
    fn region_clips_vertical_and_crossing_strings_in_three_dimensions() {
        let mut sim = engine();
        sim.view.region = Some([[0.0, -1.0, 3.0], [10.0, 1.0, 6.0]]);
        sim.travel_ooze(&travel([1.0, 0.0, 2.6], [1.0, 0.0, 8.4]), 0.1, 0.0);
        assert_eq!(sim.view.strings.len(), 1);
        assert_eq!(sim.view.strings[0]["from_mm"][2], 3.0);
        assert_eq!(sim.view.strings[0]["to_mm"][2], 6.0);
        assert_eq!(sim.view.strings[0]["span_mm"], 3.0);
        sim.travel_ooze(&travel([-5.0, 0.0, 4.0], [15.0, 0.0, 4.0]), 0.1, 0.0);
        assert_eq!(
            sim.view.strings.len(),
            2,
            "both endpoints outside but path crosses region"
        );
        sim.travel_ooze(&travel([1.0, 0.0, 8.4], [9.0, 0.0, 8.4]), 0.1, 0.0);
        assert_eq!(sim.view.strings.len(), 2, "outside Z region");
    }

    #[test]
    fn cropped_away_subdivisions_do_not_exhaust_retained_element_budget() {
        let model: toml::Value =
            toml::from_str(include_str!("../../profiles/sim/q2-pla-generic.toml")).unwrap();
        let mut sim = Engine::new(
            serde_json::to_value(model).unwrap(),
            json!({}),
            25.0,
            Some(60.0),
            &BTreeMap::new(),
            Some([[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]]),
            0.25,
            0.1,
            4,
            false,
            "lumped",
        )
        .unwrap();
        let mut mv = travel([20.0, 20.0, 0.2], [30.0, 20.0, 0.2]);
        mv.role = "Inner wall".to_owned();
        mv.height_mm = Some(0.2);
        mv.width_mm = Some(0.4);
        mv.extrusion_mm = 0.8 / sim.filament_area_mm2;
        sim.deposit(&mv, 0.0, 1.0, None, None, Some(220.0)).unwrap();
        assert_eq!(sim.view.len(), 0);
        mv.start = Some([0.0, 0.0, 0.2]);
        mv.end = Some([1.0, 0.0, 0.2]);
        mv.extrusion_mm = 0.08 / sim.filament_area_mm2;
        sim.deposit(&mv, 1.0, 0.1, None, None, Some(220.0)).unwrap();
        assert_eq!(sim.view.len(), 4);
        assert_eq!(
            sim.deposit(&mv, 2.0, 0.1, None, None, Some(220.0))
                .unwrap_err()
                .code,
            "element_budget"
        );
    }

    #[test]
    fn narrow_crossing_preserves_two_spans_under_path_refinement() {
        for support_floor in [0.25, 0.75] {
            let mut reference: Option<Vec<[f64; 2]>> = None;
            for spacing in [1.0, 0.5, 0.25, 0.125] {
                for middle_anchor in [false, true] {
                    let model: toml::Value =
                        toml::from_str(include_str!("../../profiles/sim/q2-pla-generic.toml"))
                            .unwrap();
                    let mut sim = Engine::new(
                        serde_json::to_value(model).unwrap(),
                        json!({"support_fraction_min":support_floor}),
                        25.0,
                        Some(60.0),
                        &BTreeMap::new(),
                        None,
                        spacing,
                        0.1,
                        10000,
                        false,
                        "lumped",
                    )
                    .unwrap();
                    // Three real deposited transverse roads; the middle is narrower
                    // than a coarse path element. No mocked support classifier.
                    for x in [0.0, 5.05, 10.0] {
                        if x == 5.05 && !middle_anchor {
                            continue;
                        }
                        let mut mv = travel([x, -1.0, 0.2], [x, 1.0, 0.2]);
                        mv.role = "Inner wall".to_owned();
                        mv.width_mm = Some(0.4);
                        mv.height_mm = Some(0.2);
                        mv.extrusion_mm = 0.08 * 2.0 / sim.filament_area_mm2;
                        sim.deposit(&mv, 0.0, 0.2, None, None, Some(220.0)).unwrap();
                        sim.break_chain();
                    }
                    let first = sim.view.len();
                    let mut mv = travel([0.0, 0.0, 0.4], [10.0, 0.0, 0.4]);
                    mv.role = "Bridge".to_owned();
                    mv.width_mm = Some(0.4);
                    mv.height_mm = Some(0.2);
                    mv.extrusion_mm = 0.08 * 10.0 / sim.filament_area_mm2;
                    sim.deposit(&mv, 2.0, 1.0, None, None, Some(220.0)).unwrap();
                    let mut spans: Vec<[f64; 2]> = Vec::new();
                    let mut active = false;
                    for k in first..sim.view.len() {
                        if sim.view.support[k] < support_floor {
                            if active {
                                spans.last_mut().unwrap()[1] = sim.view.x1[k];
                            } else {
                                spans.push([sim.view.x0[k], sim.view.x1[k]]);
                            }
                            active = true;
                        } else {
                            active = false;
                        }
                    }
                    assert_eq!(
                        spans.len(),
                        if middle_anchor { 2 } else { 1 },
                        "spacing={spacing}, middle_anchor={middle_anchor}: {spans:?}"
                    );
                    if middle_anchor {
                        if let Some(expected) = &reference {
                            for (a, b) in spans.iter().flatten().zip(expected.iter().flatten()) {
                                assert!(
                                    (a - b).abs() < 1e-9,
                                    "contact boundary moved: {spans:?} vs {expected:?}"
                                );
                            }
                        } else {
                            reference = Some(spans);
                        }
                    }
                    let volume: f64 = (first..sim.view.len())
                        .map(|k| sim.view.area[k] * sim.view.piece(k))
                        .sum();
                    assert!(
                        (volume - 0.8).abs() < 1e-12,
                        "partition must conserve deposited volume"
                    );
                    assert!(sim.view.t[first..].windows(2).all(|w| w[0] < w[1]));
                    // Unequal intervals must integrate the delivered-volume curve
                    // in motion time, rather than divide it by the old element count.
                    sim.break_chain();
                    let first = sim.view.len();
                    let motion = Profile::new(10.0, 10.0, 20.0, 10.0, 100.0);
                    let curve = [
                        (0.0, 0.0),
                        (motion.duration_s * 0.25, 0.1),
                        (motion.duration_s, 0.75),
                    ];
                    sim.deposit(
                        &mv,
                        4.0,
                        motion.duration_s,
                        Some(&motion),
                        Some(&curve),
                        Some(220.0),
                    )
                    .unwrap();
                    let volume: f64 = (first..sim.view.len())
                        .map(|k| sim.view.area[k] * sim.view.piece(k))
                        .sum();
                    assert!((volume - 0.75).abs() < 1e-12);
                    assert!((sim.delivered_mm3 - 0.75).abs() < 1e-12);
                    for k in first..sim.view.len() {
                        let ta = motion.time_at(sim.view.x0[k]);
                        let tb = motion.time_at(sim.view.x1[k]);
                        assert!((sim.view.t[k] - (4.0 + (ta + tb) / 2.0)).abs() < 1e-12);
                    }
                }
            }
        }
    }
}
