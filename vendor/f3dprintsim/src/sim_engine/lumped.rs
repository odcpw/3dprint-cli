//! Analytic strand cooling, weld healing, viscous bridge sag and dangling droop.

use crate::physics::rheology::Viscosity;
use std::f64::consts::PI;

const GRAVITY: f64 = 9.81;

pub fn zero_shear_viscosity(temp_c: f64, v: Viscosity) -> f64 {
    let excess = temp_c - v.d2_c;
    if excess <= 0.0 {
        return f64::INFINITY;
    }
    v.d1_pa_s * (-v.a1 * excess / (v.a2_k + excess)).exp()
}

pub fn reptation_time(temp_c: f64, v: Viscosity, plateau_pa: f64) -> f64 {
    12.0 / PI.powi(2) * zero_shear_viscosity(temp_c, v) / plateau_pa
}

#[derive(Clone, Copy, Debug)]
pub struct Air {
    pub kinematic_viscosity_m2_s: f64,
    pub conductivity_w_mk: f64,
    pub prandtl: f64,
    pub thermal_diffusivity_m2_s: f64,
}

pub fn strand_h(diameter_m: f64, air_speed: f64, excess_k: f64, ambient_c: f64, air: Air) -> f64 {
    let re = air_speed.max(0.0) * diameter_m / air.kinematic_viscosity_m2_s;
    let mut forced = 0.0;
    if re > 0.0 {
        forced = 0.3
            + 0.62 * re.sqrt() * air.prandtl.powf(1.0 / 3.0)
                / (1.0 + (0.4 / air.prandtl).powf(2.0 / 3.0)).powf(0.25)
                * (1.0 + (re / 282000.0).powf(0.625)).powf(0.8);
    }
    let film_k = ambient_c + 273.15 + excess_k.max(0.0) / 2.0;
    let ra = GRAVITY * excess_k.max(1e-6) / film_k * diameter_m.powi(3)
        / (air.kinematic_viscosity_m2_s * air.thermal_diffusivity_m2_s);
    let (coefficient, power) = if ra < 1e-2 {
        (0.675, 0.058)
    } else if ra < 1e2 {
        (1.02, 0.148)
    } else {
        (0.85, 0.188)
    };
    let natural = coefficient * ra.powf(power);
    (forced.powi(3) + natural.powi(3)).powf(1.0 / 3.0) * air.conductivity_w_mk / diameter_m
}

#[derive(Clone, Copy, Debug)]
pub struct Trajectory {
    pub theta_inf: f64,
    pub b: f64,
    pub mu: f64,
    pub c: f64,
    pub lambda: f64,
}

pub fn trajectory(
    theta0: f64,
    lambda_air: f64,
    lambda_sub: f64,
    theta_eq: f64,
    surface: f64,
    mut mu: f64,
) -> Trajectory {
    let lambda = lambda_air + lambda_sub;
    if lambda <= 0.0 {
        return Trajectory {
            theta_inf: theta0,
            b: 0.0,
            mu: 0.0,
            c: 0.0,
            lambda: 0.0,
        };
    }
    let theta_inf = lambda_sub * theta_eq / lambda;
    let b = if lambda_sub != 0.0 && surface != 0.0 {
        if (lambda - mu).abs() < 1e-6 * lambda.max(1e-9) {
            mu = lambda * (1.0 - 1e-4);
        }
        lambda_sub * surface / (lambda - mu)
    } else {
        0.0
    };
    Trajectory {
        theta_inf,
        b,
        mu,
        c: theta0 - theta_inf - b,
        lambda,
    }
}

impl Trajectory {
    pub fn theta_at(&self, age_s: f64) -> f64 {
        self.theta_inf
            + if self.b != 0.0 {
                self.b * (-self.mu * age_s).exp()
            } else {
                0.0
            }
            + self.c * (-self.lambda * age_s).exp()
    }
}

pub fn surface_at(theta_eq: f64, surface: f64, mu: f64, age_s: f64) -> f64 {
    theta_eq + surface * (-mu * age_s).exp()
}

pub fn interface_fluidity(
    traj: Trajectory,
    theta_eq: f64,
    surface: f64,
    mu: f64,
    ambient_c: f64,
    viscosity: Viscosity,
    horizon_s: f64,
) -> f64 {
    let mut total = 0.0;
    let (mut age, mut previous_age, mut previous_rate): (f64, f64, Option<f64>) = (0.0, 0.0, None);
    while previous_age < horizon_s {
        age = age.min(horizon_s);
        let interface =
            ambient_c + (traj.theta_at(age) + surface_at(theta_eq, surface, mu, age)) / 2.0;
        let rate = if interface <= viscosity.d2_c {
            0.0
        } else {
            1.0 / zero_shear_viscosity(interface, viscosity)
        };
        if let Some(before) = previous_rate {
            total += (rate + before) / 2.0 * (age - previous_age);
            if rate == 0.0 {
                break;
            }
        }
        previous_age = age;
        previous_rate = Some(rate);
        age = if age < 1e-3 { age + 2e-4 } else { age * 1.15 };
    }
    total
}

#[allow(clippy::too_many_arguments)]
pub fn healing_degree(
    traj: Trajectory,
    theta_eq: f64,
    surface: f64,
    mu: f64,
    ambient_c: f64,
    viscosity: Viscosity,
    plateau_pa: f64,
    horizon_s: f64,
) -> f64 {
    (PI.powi(2) * plateau_pa / 12.0
        * interface_fluidity(traj, theta_eq, surface, mu, ambient_c, viscosity, horizon_s))
    .min(1.0)
    .powf(0.25)
}

pub fn sag_from_compliance(
    compliance: f64,
    diameter_mm: f64,
    chord_mm: f64,
    density_kg_m3: f64,
    compliance_scale: f64,
) -> f64 {
    let total = compliance * compliance_scale;
    let beam = density_kg_m3 * GRAVITY * total / (72.0 * (diameter_mm * 1e-3).powi(2));
    let string = (3.0 * density_kg_m3 * GRAVITY * total / 128.0).cbrt();
    (beam * 1e3).min(string * 1e3).min(chord_mm / 2.0)
}

pub fn span_compliance(
    chord_mm: f64,
    traverse_s: f64,
    mid_delay_s: f64,
    traj: Trajectory,
    ambient_c: f64,
    viscosity: Viscosity,
    horizon_s: f64,
) -> f64 {
    let chord = chord_mm * 1e-3;
    let traverse = traverse_s.max(0.0);
    let mut times: Vec<f64> = if traverse > 0.0 {
        (0..=40).map(|i| traverse * i as f64 / 40.0).collect()
    } else {
        vec![0.0]
    };
    let mut after = 1e-3;
    while after < horizon_s {
        times.push(traverse + after);
        after *= 1.2;
    }
    times.push(traverse + horizon_s);
    let mut total = 0.0;
    let mut previous: Option<(f64, f64)> = None;
    for time in times {
        let (length, age) = if time <= traverse && traverse > 0.0 {
            (chord * time / traverse, time / 2.0)
        } else {
            (chord, (time - mid_delay_s).max(0.0))
        };
        let temp = ambient_c + traj.theta_at(age);
        let rate = if temp <= viscosity.d2_c {
            0.0
        } else {
            length.powi(4) / zero_shear_viscosity(temp, viscosity)
        };
        if let Some((old_time, old_rate)) = previous {
            total += (rate + old_rate) / 2.0 * (time - old_time);
            if rate == 0.0 && time > traverse {
                break;
            }
        }
        previous = Some((time, rate));
    }
    total
}

#[allow(clippy::too_many_arguments)]
pub fn span_sag_mm(
    chord_mm: f64,
    diameter_mm: f64,
    traverse_s: f64,
    mid_delay_s: f64,
    traj: Trajectory,
    ambient_c: f64,
    viscosity: Viscosity,
    density_kg_m3: f64,
    compliance_scale: f64,
    horizon_s: f64,
) -> f64 {
    if chord_mm <= 0.0 || diameter_mm <= 0.0 {
        return 0.0;
    }
    sag_from_compliance(
        span_compliance(
            chord_mm,
            traverse_s,
            mid_delay_s,
            traj,
            ambient_c,
            viscosity,
            horizon_s,
        ),
        diameter_mm,
        chord_mm,
        density_kg_m3,
        compliance_scale,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn dangling_droop_mm(
    free_mm: f64,
    diameter_mm: f64,
    held_s: f64,
    traj_root: Trajectory,
    root_age_at_release: f64,
    ambient_c: f64,
    viscosity: Viscosity,
    density_kg_m3: f64,
    compliance_scale: f64,
    horizon_s: f64,
) -> f64 {
    if free_mm <= 0.0 || diameter_mm <= 0.0 {
        return 0.0;
    }
    let diameter2 = (diameter_mm * 1e-3).powi(2);
    let held = if held_s > 0.0 {
        span_sag_mm(
            free_mm,
            diameter_mm,
            held_s,
            held_s / 2.0,
            traj_root,
            ambient_c,
            viscosity,
            density_kg_m3,
            compliance_scale,
            0.0,
        )
    } else {
        0.0
    };
    let scale = compliance_scale * density_kg_m3 * GRAVITY * 2.0 / 3.0 / diameter2;
    let length = (free_mm * 1e-3).powi(4);
    let (mut total, mut previous, mut after): (f64, Option<(f64, f64)>, f64) = (0.0, None, 0.0);
    while previous.is_none_or(|(time, _)| time < horizon_s) {
        after = after.min(horizon_s);
        let temp = ambient_c + traj_root.theta_at(root_age_at_release + after);
        let rate = if temp <= viscosity.d2_c {
            0.0
        } else {
            scale * length / zero_shear_viscosity(temp, viscosity)
        };
        if let Some((time, old_rate)) = previous {
            total += (rate + old_rate) / 2.0 * (after - time);
            if rate == 0.0 {
                break;
            }
        }
        previous = Some((after, rate));
        after = if after < 1e-2 {
            after + 1e-3
        } else {
            after * 1.2
        };
    }
    (held + total * 1e3).min(free_mm)
}
