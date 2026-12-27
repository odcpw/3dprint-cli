//! Native analytic and synthetic self-check of the print simulation chain.

use super::{input, lumped, process, run};
use crate::physics::{bead, extruder, material::Material, motion, rheology, thermal};
use crate::simulation::study;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;
use std::fs;
use std::path::Path;

#[derive(Default)]
struct Checks {
    count: usize,
    failed: Vec<Value>,
}

impl Checks {
    fn check(&mut self, name: &str, condition: bool, detail: impl Into<String>) {
        self.count += 1;
        if !condition {
            self.failed
                .push(json!({"check":name,"detail":detail.into()}));
        }
    }
    fn result(self) -> Value {
        json!({"checks":self.count,"failed":self.failed})
    }
}

fn number(value: &Value, path: &[&str], fallback: f64) -> f64 {
    path.iter()
        .fold(value, |node, key| node.get(*key).unwrap_or(&Value::Null))
        .as_f64()
        .unwrap_or(fallback)
}

fn viscosity(model: &Value) -> rheology::Viscosity {
    rheology::Viscosity {
        d1_pa_s: number(model, &["material", "viscosity", "d1_pa_s"], 7.2e12),
        d2_c: number(model, &["material", "viscosity", "d2_c"], 58.0),
        a1: number(model, &["material", "viscosity", "a1"], 30.0),
        a2_k: number(model, &["material", "viscosity", "a2_k"], 51.6),
    }
}

fn air(model: &Value) -> lumped::Air {
    lumped::Air {
        kinematic_viscosity_m2_s: number(model, &["air", "kinematic_viscosity_m2_s"], 2.1e-5),
        conductivity_w_mk: number(model, &["air", "conductivity_w_mk"], 0.03),
        prandtl: number(model, &["air", "prandtl"], 0.7),
        thermal_diffusivity_m2_s: number(model, &["air", "thermal_diffusivity_m2_s"], 3e-5),
    }
}

fn nozzle_geometry(model: &Value) -> rheology::NozzleGeometry {
    let geometry = &model["nozzle"]["0.4"];
    rheology::NozzleGeometry {
        orifice_diameter_mm: number(geometry, &["orifice_diameter_mm"], 0.4),
        orifice_length_mm: number(geometry, &["orifice_length_mm"], 0.6),
        entrance_equivalent_length_mm: number(geometry, &["entrance_equivalent_length_mm"], 0.0),
        bore_diameter_mm: number(geometry, &["bore_diameter_mm"], 2.0),
        melt_zone_length_mm: number(geometry, &["melt_zone_length_mm"], 10.0),
        cone_half_angle_deg: number(geometry, &["cone_half_angle_deg"], 59.0),
    }
}

fn extruder_machine(model: &Value) -> extruder::ExtruderMachine {
    let settings = &model["extrusion"];
    extruder::ExtruderMachine {
        pressure_advance_reference_flow_mm3_s: number(
            settings,
            &["pressure_advance_reference_flow_mm3_s"],
            8.0,
        ),
        pressure_advance_reference_temp_c: number(
            settings,
            &["pressure_advance_reference_temp_c"],
            220.0,
        ),
        pressure_advance_default_s: 0.034,
        melt_path_compliance_m3_pa: settings["melt_path_compliance_m3_pa"].as_f64(),
        melt_capacity_mm3_s: number(settings, &["melt_capacity_mm3_s"], 25.0),
        melt_limit_drop_c: number(settings, &["melt_limit_drop_c"], 15.0),
        melt_zone_volume_mm3: number(settings, &["melt_zone_volume_mm3"], 60.0),
        delayed_compliance_ratio: number(settings, &["delayed_compliance_ratio"], 0.0),
        storage_relaxation_s: number(settings, &["storage_relaxation_s"], 0.1),
    }
}

fn nozzle(model: &Value, visc: rheology::Viscosity, shear: rheology::Shear) -> rheology::Nozzle {
    rheology::Nozzle::new(
        rheology::Rheology::new(visc, shear, 220.0),
        nozzle_geometry(model),
    )
}

fn error_function(value: f64) -> f64 {
    let x = value.abs();
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let polynomial = (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736)
        * t
        + 0.254829592)
        * t;
    value.signum() * (1.0 - polynomial * (-x * x).exp())
}

fn junction_entry(reverse: bool) -> Option<f64> {
    let mut parser = process::Parser::new(0.25, 0.01, 100).ok()?;
    let lines = [
        "G90",
        "G1 X0 Y0 Z0 F6000",
        "G1 X10 F6000",
        if reverse {
            "G1 X0 F4800"
        } else {
            "G1 X20 F4800"
        },
    ];
    let mut moves = Vec::new();
    for (line, text) in lines.iter().enumerate() {
        moves.extend(parser.consume(line + 1, text).ok()?);
    }
    let machine = process::MotionMachine {
        square_corner_velocity_mm_s: 5.0,
        default_accel_mm_s2: 5000.0,
        max_accel_mm_s2: None,
        max_velocity_mm_s: None,
        minimum_cruise_ratio: 0.0,
        macro_seconds: HashMap::new(),
    };
    let timed = process::timed(moves, &machine);
    timed
        .get(1)?
        .profile
        .as_ref()?
        .phases
        .first()
        .map(|p| p.entry_mm_s)
}

fn analytic(checks: &mut Checks, model: &Value) {
    let visc = viscosity(model);
    let plateau = number(model, &["material", "healing", "plateau_modulus_pa"], 1e6);
    // Cooling curve against an independently integrated ODE.
    let traj = lumped::trajectory(180.0, 2.0, 5.0, 12.0, 60.0, 0.3);
    let (mut theta, mut time, dt, mut worst): (f64, f64, f64, f64) = (180.0, 0.0, 1e-4, 0.0);
    let ode = |t: f64, th: f64| -2.0 * th - 5.0 * (th - (12.0 + 60.0 * (-0.3 * t).exp()));
    while time < 2.0 {
        let k1 = ode(time, theta);
        let k2 = ode(time + dt / 2.0, theta + dt * k1 / 2.0);
        let k3 = ode(time + dt / 2.0, theta + dt * k2 / 2.0);
        let k4 = ode(time + dt, theta + dt * k3);
        theta += dt * (k1 + 2.0 * k2 + 2.0 * k3 + k4) / 6.0;
        time += dt;
        worst = worst.max((theta - traj.theta_at(time)).abs());
    }
    checks.check(
        "cooling closed form matches RK4 within 0.01 K",
        worst < 1e-2,
        format!("max error {worst:.2e} K"),
    );
    let eta220 = lumped::zero_shear_viscosity(220.0, visc);
    let eta200 = lumped::zero_shear_viscosity(200.0, visc);
    checks.check(
        "viscosity at 220 degC in the extrusion-grade PLA range 300-3000 Pa s",
        (300.0..3000.0).contains(&eta220),
        format!("{eta220:.0}"),
    );
    checks.check(
        "viscosity falls with temperature and is infinite at Tg",
        eta200 > eta220 && lumped::zero_shear_viscosity(visc.d2_c, visc).is_infinite(),
        "",
    );
    let rep = lumped::reptation_time(120.0, visc, plateau);
    let flat = lumped::trajectory(95.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let healed = lumped::healing_degree(flat, 95.0, 0.0, 0.0, 25.0, visc, plateau, rep / 10.0);
    let expected = 0.1_f64.powf(0.25);
    checks.check(
        "isothermal healing matches (t/t_rep)^(1/4) within 3 %",
        (healed / expected - 1.0).abs() < 0.03,
        format!("{healed:.4} vs {expected:.4}"),
    );
    let temp = 150.0;
    let chord: f64 = 10.0;
    let diameter: f64 = 0.4;
    let density: f64 = 1240.0;
    let eta = lumped::zero_shear_viscosity(temp, visc);
    let horizon =
        2e-5 * eta * 72.0 * (diameter * 1e-3).powi(2) / (density * 9.81 * (chord * 1e-3).powi(4));
    let beam_expected = density * 9.81 * (chord * 1e-3).powi(4) * horizon
        / (72.0 * eta * (diameter * 1e-3).powi(2))
        * 1e3;
    let flat = lumped::trajectory(temp - 25.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let sag = lumped::span_sag_mm(
        chord, diameter, 0.0, 0.0, flat, 25.0, visc, density, 1.0, horizon,
    );
    checks.check(
        "isothermal span sag matches the viscous-beam closed form within 3 %",
        (sag / beam_expected - 1.0).abs() < 0.03,
        format!("{sag:.5} vs {beam_expected:.5} mm"),
    );
    let horizon = horizon * 2e4;
    let string_expected =
        (3.0 * density * 9.81 * (chord * 1e-3).powi(4) * horizon / eta / 128.0).cbrt() * 1e3;
    let sag = lumped::span_sag_mm(
        chord, diameter, 0.0, 0.0, flat, 25.0, visc, density, 1.0, horizon,
    );
    checks.check(
        "a long isothermal span follows the taut viscous string within 3 %",
        (sag / string_expected - 1.0).abs() < 0.03,
        format!("{sag:.4} vs {string_expected:.4} mm"),
    );
    let straight = junction_entry(false);
    let reverse = junction_entry(true);
    checks.check(
        "a straight junction keeps the lower cruise speed; a reversal all but stops",
        straight.is_some_and(|v| (v * v - 6400.0).abs() < 1e-6)
            && reverse.is_some_and(|v| v * v < 0.1),
        format!("{straight:?}, {reverse:?}"),
    );
    let long = motion::Profile::new(100.0, 0.0, 100.0, 0.0, 5000.0).duration_s;
    checks.check(
        "trapezoid time of a long move is L/v + v/a",
        (long - 1.02).abs() < 1e-9,
        format!("{long}"),
    );
    let h = lumped::strand_h(0.4e-3, 4.0, 150.0, 35.0, air(model));
    checks.check(
        "strand convection at 4 m/s on a 0.4 mm strand lies in 200-800 W/m2K",
        (200.0..800.0).contains(&h),
        format!("{h:.0}"),
    );
    let radius: f64 = 0.2e-3;
    let land: f64 = 0.6e-3;
    let flow: f64 = 1e-8;
    let newtonian = rheology::Rheology::new(
        visc,
        rheology::Shear {
            power_law_index: 0.3,
            tau_star_pa: 1e12,
        },
        220.0,
    );
    let exact = 8.0 * newtonian.eta0(220.0) * land * flow / (PI * radius.powi(4));
    let got = newtonian.capillary_pressure(flow, radius, land, 220.0);
    checks.check(
        "Newtonian capillary pressure matches Hagen-Poiseuille",
        (got / exact - 1.0).abs() < 0.01,
        format!("{:.4}", got / exact),
    );
    let shear = rheology::Shear {
        power_law_index: number(model, &["material", "shear", "power_law_index"], 0.3),
        tau_star_pa: number(model, &["material", "shear", "tau_star_pa"], 3e4),
    };
    let thinning = rheology::Rheology::new(visc, shear, 220.0);
    let consistency = shear.tau_star_pa.powf(1.0 - shear.power_law_index)
        * thinning.eta0(220.0).powf(shear.power_law_index);
    let wall: f64 = 3e6;
    let power_flow = PI * radius.powi(3) * shear.power_law_index
        / (3.0 * shear.power_law_index + 1.0)
        * (wall / consistency).powf(1.0 / shear.power_law_index);
    let power_ratio =
        thinning.capillary_pressure(power_flow, radius, land, 220.0) / (2.0 * land * wall / radius);
    checks.check(
        "power-law capillary matches Rabinowitsch",
        (power_ratio - 1.0).abs() < 0.02,
        format!("{power_ratio:.4}"),
    );
    let machine = extruder_machine(model);
    let filament_area = PI * 1.75_f64.powi(2) / 4.0;
    let bead_area = 0.45 * 0.2;
    let path = motion::Profile::new(60.0, 0.0, 100.0, 0.0, 5000.0);
    let mut shares = Vec::new();
    for advance in [0.034, 0.0] {
        let mut unit = extruder::Extruder::new(
            nozzle(model, visc, shear),
            machine,
            1240.0,
            1800.0,
            filament_area,
            advance,
            35.0,
            None,
            None,
        );
        let (samples, _) = unit.run(&path.phases, bead_area / filament_area, 220.0, true);
        let first = extruder::volume_between(&samples, 0.0, path.time_at(5.0)) / (bead_area * 5.0);
        let middle = extruder::volume_between(&samples, path.time_at(27.5), path.time_at(32.5))
            / (bead_area * 5.0);
        let last = extruder::volume_between(&samples, path.time_at(55.0), path.duration_s)
            / (bead_area * 5.0);
        shares.push((first, middle, last, unit));
    }
    let (first, middle, last, _) = &shares[0];
    checks.check(
        "pressure advance tuned to the secant resistance holds a steady line within 2 %",
        (*middle - 1.0).abs() < 0.02,
        format!("{first:.3} {middle:.3} {last:.3}"),
    );
    let (first, _, last, _) = &shares[1];
    checks.check(
        "without pressure advance a line starts thin and ends fat",
        *first < 0.8 && *last > 1.05,
        format!("{first:.3} {last:.3}"),
    );
    let mut unit = shares.remove(0).3;
    unit.pulse(-0.8, 0.8 / 30.0, 220.0);
    let (samples, _) = unit.run(
        &[motion::Phase {
            seconds: 0.5,
            entry_mm_s: 150.0,
            exit_mm_s: 150.0,
            distance_mm: 75.0,
        }],
        0.0,
        220.0,
        false,
    );
    let remaining = samples.last().map_or(f64::INFINITY, |sample| sample.1);
    checks.check(
        "after a retraction a travel oozes nothing",
        remaining < 1e-6,
        format!("{remaining:.2e} mm3"),
    );
    let (width, height) = (0.45_f64, 0.16_f64);
    let stadium = (width - height) * height + PI * height * height / 4.0;
    let area = bead::polygon_area(&bead::profile(width, height, 0.0, 0.0, None, 64));
    checks.check(
        "the stadium profile has exactly the slicer area",
        (area / stadium - 1.0).abs() < 0.002,
        format!("{:.4}", area / stadium),
    );
    let groove = bead::groove_depth(width, height, width - height * (1.0 - PI / 4.0), 0.0, 200);
    checks.check(
        "groove between slicer-spaced stadiums is 0.19 h",
        (groove / height - 0.19).abs() < 0.01,
        format!("{:.4}", groove / height),
    );
    let neck = bead::neck_angle(1e-3);
    checks.check(
        "the neck angle follows Frenkel theta^2 = S at small S",
        (neck / 1e-3_f64.sqrt() - 1.0).abs() < 0.02,
        format!("{neck:.5}"),
    );
    let mut peaks = Vec::new();
    for kind in ["zv", "none"] {
        let mut ring = motion::Ringing::new(
            [50.0, 50.0],
            0.08,
            [Some(kind), Some(kind)],
            [50.0, 50.0],
            0.1,
            None,
        )
        .expect("shaper name");
        let a = motion::Profile::new(20.0, 0.0, 150.0, 5.0, 8000.0);
        let b = motion::Profile::new(20.0, 5.0, 150.0, 0.0, 8000.0);
        ring.add_move(0.0, &a, [1.0, 0.0]);
        ring.add_move(a.duration_s, &b, [0.0, 1.0]);
        peaks.push(
            (0..40)
                .map(|i| ring.offset(a.duration_s + 0.03 + 0.002 * i as f64)[0].abs())
                .fold(0.0_f64, f64::max),
        );
    }
    checks.check(
        "an unshaped corner rings more than a shaped one",
        peaks[1] > 3.0 * peaks[0],
        format!("{:.4} vs {:.4}", peaks[1], peaks[0]),
    );
    thermal_checks(checks, visc);
}

fn thermal_checks(checks: &mut Checks, visc: rheology::Viscosity) {
    let props = thermal::Properties {
        emissivity: 0.0,
        natural_h_w_m2k: 0.0,
        ..Default::default()
    };
    let config = thermal::Config {
        ambient_c: 25.0,
        bed_c: None,
        first_bottom_mm: -1.0,
        cell_mm: 1.0,
        ..Default::default()
    };
    let tv = thermal::Viscosity {
        d1_pa_s: visc.d1_pa_s,
        d2_c: visc.d2_c,
        a1: visc.a1,
        a2_k: visc.a2_k,
    };
    let mut field = thermal::Field::new(props, tv, config, Some(Material::constant(1800.0, 0.18)));
    field.dt_min_s = 0.002;
    field.dt_grow = 0.05;
    let mut col = thermal::Column::new(0.0);
    for i in 0..120 {
        col.zl.push(i as f64 * 0.05);
        col.zh.push((i + 1) as f64 * 0.05);
        col.fraction.push(1.0);
        col.temp_c.push(if i < 60 { 100.0 } else { 200.0 });
        col.contact.push(1.0);
        col.gap_resistance.push(0.0);
        col.accumulators.push(-1);
    }
    field.cols.insert((0, 0), col);
    if let Err(error) = field.advance_key((0, 0), 5.0) {
        checks.check("field: heat front", false, error);
        return;
    }
    let diffusivity = 0.18 / (1240.0 * 1800.0);
    let worst = field.cols[&(0, 0)]
        .temp_c
        .iter()
        .enumerate()
        .map(|(i, &temp)| {
            let x = ((i as f64 + 0.5) * 0.05 - 3.0) * 1e-3;
            let exact = 150.0 + 50.0 * error_function(x / (2.0 * (diffusivity * 5.0_f64).sqrt()));
            (temp - exact).abs()
        })
        .fold(0.0_f64, f64::max);
    checks.check(
        "field: erf contact of two half-spaces",
        worst < 0.5,
        format!("max error {worst:.3} K"),
    );
    let props = thermal::Properties {
        natural_h_w_m2k: 8.0,
        emissivity: 0.92,
        ..props
    };
    let config = thermal::Config {
        ambient_c: 30.0,
        bed_c: Some(60.0),
        first_bottom_mm: 0.0,
        cell_mm: 0.5,
        ..Default::default()
    };
    let mat = Material::new(58.0, 1250.0, 5.0, 2020.0, 1.05, 0.13, 0.19, 6.0);
    let mut field = thermal::Field::new(props, tv, config, Some(mat));
    let mut time = 0.0;
    for layer in 1..6 {
        for k in 0..10 {
            if field
                .deposit(thermal::Deposition {
                    time_s: time,
                    start_xy: [k as f64 * 0.5, 0.25],
                    end_xy: [(k + 1) as f64 * 0.5, 0.25],
                    z_top_mm: layer as f64 * 0.2,
                    height_mm: 0.2,
                    volume_mm3: 0.05,
                    width_mm: 0.5,
                    melt_c: 215.0,
                    contact: 1.0,
                    gap_mm: 0.0,
                    fan_level: 1.0,
                })
                .is_err()
            {
                checks.check("field: energy balance", false, "thermal deposit failed");
                return;
            }
            time += 0.01;
        }
        time += 2.0;
    }
    if let Err(error) = field.finish(time, 30.0) {
        checks.check("field: energy balance", false, error);
        return;
    }
    let balance = (field.energy_j() + field.loss_j) / field.added_j;
    checks.check(
        "field: energy balance",
        (balance - 1.0).abs() < 1e-6,
        format!("{balance:.9}"),
    );
}

#[derive(Clone, Copy)]
struct Synthetic {
    fan: u16,
    layer_s: Option<f64>,
    extras: bool,
    dialect: &'static str,
    pillars: bool,
}

impl Default for Synthetic {
    fn default() -> Self {
        Self {
            fan: 255,
            layer_s: None,
            extras: true,
            dialect: "qidi",
            pillars: true,
        }
    }
}

fn square(
    lines: &mut Vec<String>,
    feature: &str,
    center: [f64; 2],
    size: f64,
    z: f64,
    role: &str,
    extrusion: [f64; 2],
) {
    let [cx, cy] = center;
    let [area, filament] = extrusion;
    lines.push(format!("{feature}{role}"));
    lines.push(format!(
        "G1 X{:.3} Y{:.3} Z{z:.3} F9000",
        cx - size / 2.0,
        cy - size / 2.0
    ));
    let corners = [
        (cx + size / 2.0, cy - size / 2.0),
        (cx + size / 2.0, cy + size / 2.0),
        (cx - size / 2.0, cy + size / 2.0),
        (cx - size / 2.0, cy - size / 2.0),
    ];
    let mut previous = (cx - size / 2.0, cy - size / 2.0);
    for (x, y) in corners {
        let distance = (x - previous.0).hypot(y - previous.1);
        lines.push(format!(
            "G1 X{x:.3} Y{y:.3} E{:.5} F3000",
            area * distance / filament
        ));
        previous = (x, y);
    }
}

fn fill(
    lines: &mut Vec<String>,
    feature: &str,
    x_bounds: [f64; 2],
    y_bounds: [f64; 2],
    z: f64,
    role: &str,
    extrusion: [f64; 2],
) {
    let [x0, x1] = x_bounds;
    let [y0, y1] = y_bounds;
    let [area, filament] = extrusion;
    let width = 0.45;
    lines.push(format!("{feature}{role}"));
    let mut y = y0 + width / 2.0;
    let mut forward = true;
    lines.push(format!("G1 X{x0:.3} Y{y:.3} Z{z:.3} F9000"));
    while y <= y1 - width / 2.0 + 1e-9 {
        let (xa, xb) = if forward { (x0, x1) } else { (x1, x0) };
        lines.push(format!("G1 X{xa:.3} Y{y:.3} F9000"));
        lines.push(format!(
            "G1 X{xb:.3} Y{y:.3} E{:.5} F3000",
            area * (x1 - x0).abs() / filament
        ));
        y += width;
        forward = !forward;
    }
}

fn synthetic_gcode(options: Synthetic) -> String {
    let feature = if options.dialect == "qidi" {
        "; FEATURE: "
    } else {
        ";TYPE:"
    };
    let (height, width) = (0.2_f64, 0.45_f64);
    let filament = PI * 1.75_f64.powi(2) / 4.0;
    let area = (width - height) * height + PI * height * height / 4.0;
    let strand = PI * 0.4_f64.powi(2) / 4.0;
    let mut lines = vec![
        "; generated by threedp.printsim.synthetic_gcode".to_owned(),
        "M83".to_owned(),
        "G90".to_owned(),
        "M140 S55".to_owned(),
        "M104 S220".to_owned(),
        "M204 S5000".to_owned(),
        format!("M106 S{}", options.fan),
        "G28".to_owned(),
        "T0".to_owned(),
    ];
    let mut x = 20.0;
    let mut pillars = Vec::new();
    for span in [5.0, 10.0, 20.0, 30.0] {
        pillars.push((x, x + 6.0 + span));
        x += 6.0 + span + 10.0;
    }
    for layer in 1..=10 {
        let z = layer as f64 * height;
        if options.dialect == "qidi" {
            lines.push(format!("; Z_HEIGHT: {z:.3}"));
            lines.push(format!("; LAYER_HEIGHT: {height}"));
        } else {
            lines.push(format!(";Z:{z:.3}"));
            lines.push(format!(";HEIGHT:{height}"));
        }
        if options.pillars {
            for &(a, b) in &pillars {
                let role = if options.dialect == "qidi" {
                    "Inner wall"
                } else {
                    "Perimeter"
                };
                fill(
                    &mut lines,
                    feature,
                    [a, a + 3.0],
                    [20.0, 23.0],
                    z,
                    role,
                    [area, filament],
                );
                fill(
                    &mut lines,
                    feature,
                    [b - 3.0, b],
                    [20.0, 23.0],
                    z,
                    role,
                    [area, filament],
                );
            }
        }
        if let Some(seconds) = options.layer_s {
            let role = if options.dialect == "qidi" {
                "Outer wall"
            } else {
                "External perimeter"
            };
            square(
                &mut lines,
                feature,
                [10.0, 60.0],
                2.0,
                z,
                role,
                [area, filament],
            );
            lines.push(format!("G4 P{}", (seconds * 1000.0) as i64));
        }
    }
    let z = 11.0 * height;
    if options.dialect == "qidi" {
        lines.push(format!("; Z_HEIGHT: {z:.3}"));
        lines.push(format!("; LAYER_HEIGHT: {height}"));
    } else {
        lines.push(format!(";Z:{z:.3}"));
        lines.push(format!(";HEIGHT:{height}"));
    }
    lines.push(format!(
        "{feature}{}",
        if options.dialect == "qidi" {
            "Bridge"
        } else {
            "Bridge infill"
        }
    ));
    if options.pillars {
        for &(a, b) in &pillars {
            for k in 0..5 {
                let y = 20.3 + k as f64 * 0.6;
                lines.push(format!("G1 X{:.3} Y{y:.3} Z{z:.3} F9000", a + 1.5));
                lines.push(format!(
                    "G1 X{:.3} Y{y:.3} E{:.5} F1500",
                    b - 1.5,
                    strand * (b - a - 3.0) / filament
                ));
            }
        }
    }
    if options.extras {
        lines.push(format!(
            "{feature}{}",
            if options.dialect == "qidi" {
                "Outer wall"
            } else {
                "External perimeter"
            }
        ));
        lines.push(format!("G1 X10 Y90 Z{z:.3} F9000"));
        lines.push(format!("G1 X14 Y90 E{:.5} F3000", area * 4.0 / filament));
        let a = pillars[0].0;
        lines.push(format!("G1 X{:.3} Y21.5 Z{z:.3} F9000", a + 0.5));
        lines.push(format!(
            "G1 X{:.3} Y27.5 E{:.5} F1500",
            a + 0.5,
            strand * 6.0 / filament
        ));
    }
    lines.extend([
        "M107".to_owned(),
        "M104 S0".to_owned(),
        "M140 S0".to_owned(),
    ]);
    lines.join("\n") + "\n"
}

fn synthetic_checks(checks: &mut Checks, root: &Path, model: &Value) {
    let directory =
        std::env::temp_dir().join(format!("3dp-sim-self-test-{}", uuid::Uuid::new_v4()));
    if let Err(error) = fs::create_dir(&directory) {
        checks.check("synthetic print runs", false, error.to_string());
        return;
    }
    let mut coarse = model.clone();
    coarse["machine"]["thermal_cell_mm"] = json!(0.4);
    let mut runs = BTreeMap::<String, Value>::new();
    let mut run_errors = BTreeMap::<String, String>::new();
    for (name, settings) in [
        ("fan", Synthetic::default()),
        (
            "nofan",
            Synthetic {
                fan: 0,
                ..Default::default()
            },
        ),
        (
            "hot",
            Synthetic {
                layer_s: Some(0.5),
                extras: false,
                pillars: false,
                ..Default::default()
            },
        ),
        (
            "cool",
            Synthetic {
                layer_s: Some(25.0),
                extras: false,
                pillars: false,
                ..Default::default()
            },
        ),
        (
            "prusa",
            Synthetic {
                dialect: "prusa",
                ..Default::default()
            },
        ),
    ] {
        let source = directory.join(format!("{name}.gcode"));
        let result = fs::write(&source, synthetic_gcode(settings))
            .map_err(|error| error.to_string())
            .and_then(|_| {
                run::run(
                    &source,
                    &run::SimOptions {
                        root: root.to_path_buf(),
                        model_value: Some(coarse.clone()),
                        ambient_c: Some(35.0),
                        ..run::SimOptions::default()
                    },
                )
                .map(|result| result.report)
                .map_err(|error| format!("{}: {}", error.code, error.message))
            });
        match result {
            Ok(report) => {
                runs.insert(name.to_owned(), report);
            }
            Err(error) => {
                run_errors.insert(name.to_owned(), error);
            }
        }
    }
    let _ = fs::remove_dir_all(&directory);
    let missing = |name: &str| {
        run_errors
            .get(name)
            .cloned()
            .unwrap_or_else(|| format!("{name} run missing"))
    };
    let fan = runs.get("fan");
    let summary = fan.map(|report| &report["summary"]).unwrap_or(&Value::Null);
    let bridge_count = summary["bridge_spans"].as_u64().unwrap_or(0);
    checks.check(
        "the synthetic ladder yields bridge spans",
        bridge_count >= 4,
        if fan.is_some() {
            summary.to_string()
        } else {
            missing("fan")
        },
    );
    let max_sag = summary["max_bridge_sag_mm"].as_f64().unwrap_or(0.0);
    checks.check(
        "the longest span sags most and more than 0.25 mm",
        max_sag > 0.25,
        format!("{max_sag}"),
    );
    let by_kind = &summary["by_kind"];
    checks.check(
        "a floating bead is found",
        by_kind["floating"].as_u64().unwrap_or(0) >= 1,
        by_kind.to_string(),
    );
    checks.check(
        "a dangling strand is found",
        by_kind["dangling_strand"].as_u64().unwrap_or(0) >= 1,
        by_kind.to_string(),
    );
    let duration = summary["simulated_print_s"].as_f64().unwrap_or(0.0);
    checks.check(
        "slicer-free timing is positive and finite",
        duration > 0.0 && duration.is_finite(),
        format!("{duration}"),
    );
    let mut measurements = Vec::new();
    if let Some(report) = fan {
        let bridges = report["bridges"].as_array();
        let density = report["model"]["density_kg_m3"].as_f64().unwrap_or(1240.0);
        let spans = bridges
            .into_iter()
            .flatten()
            .filter_map(|bridge| bridge["chord_mm"].as_f64())
            .filter(|&chord| chord >= 8.0)
            .map(|chord| chord.round() as i64)
            .collect::<std::collections::BTreeSet<_>>();
        for span in spans {
            let sag = bridges
                .into_iter()
                .flatten()
                .filter_map(|bridge| {
                    let chord = bridge["chord_mm"].as_f64()?;
                    let compliance = bridge["compliance_m4_pa"].as_f64()?;
                    let strand = bridge["strand_mm"].as_f64()?;
                    ((chord - span as f64).abs() <= 0.2 * span as f64).then(|| {
                        lumped::sag_from_compliance(compliance, strand, chord, density, 0.3)
                    })
                })
                .fold(0.0_f64, f64::max);
            if sag > 0.0 {
                measurements.push(json!({"span_mm":span,"sag_mm":sag}));
            }
        }
    }
    let fitted = fan
        .and_then(|report| study::fit_compliance(report, &measurements, 0.2).ok())
        .and_then(|result| result["compliance_scale"].as_f64());
    checks.check(
        "the calibration fit recovers a known compliance scale within 2 %",
        fitted.is_some_and(|value| (value / 0.3 - 1.0).abs() < 0.02),
        format!("{fitted:?}"),
    );
    let nofan = runs
        .get("nofan")
        .and_then(|report| report["summary"]["max_bridge_sag_mm"].as_f64());
    checks.check(
        "bridges sag more without the part fan",
        nofan.is_some_and(|value| value > max_sag),
        format!(
            "{nofan:?} vs {max_sag}; {}",
            if runs.contains_key("nofan") {
                "".to_owned()
            } else {
                missing("nofan")
            }
        ),
    );
    let hot = runs
        .get("hot")
        .and_then(|report| report["summary"]["max_substrate_c"].as_f64());
    let cool = runs
        .get("cool")
        .and_then(|report| report["summary"]["max_substrate_c"].as_f64());
    checks.check(
        "a 0.5 s layer time accumulates more heat than a 25 s one",
        hot.zip(cool).is_some_and(|(h, c)| h > c + 10.0),
        format!("{hot:?} vs {cool:?}"),
    );
    let hot_count = runs
        .get("hot")
        .and_then(|report| report["summary"]["by_kind"]["hot_substrate"].as_u64())
        .unwrap_or(0);
    checks.check(
        "the short-layer tower is reported as a hot substrate",
        hot_count >= 1,
        format!("{hot_count}"),
    );
    let prusa = runs
        .get("prusa")
        .and_then(|report| report["summary"]["max_bridge_sag_mm"].as_f64());
    checks.check(
        "the PrusaSlicer dialect gives the same bridge sag",
        prusa == Some(max_sag),
        format!("{prusa:?} vs {max_sag}"),
    );
}

/// Returns `{"checks": n, "failed": [...]}` on every outcome.
pub fn run(root: &Path) -> Value {
    let mut checks = Checks::default();
    let model = input::load_model(root, None, None, &json!({}), &json!({}), &json!({}));
    let model = match model {
        Ok(model) => model,
        Err(error) => {
            checks.check(
                "simulation model loads",
                false,
                format!("{}: {}", error.code, error.message),
            );
            return checks.result();
        }
    };
    analytic(&mut checks, &model);
    synthetic_checks(&mut checks, root, &model);
    checks.result()
}
