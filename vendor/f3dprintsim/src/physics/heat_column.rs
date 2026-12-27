//! Vertically resolved, conservative sensible-enthalpy conduction on a fixed
//! equal-volume column for one thermal substep. Surface temperatures are unknowns
//! of the half-cell/Robin balances. Air and radiation surroundings are distinct.
//! This does not add crystallization, latent heat or a new material-property fit.

use super::material::Material;

const SIGMA: f64 = 5.670_374_419e-8;
const RESIDUAL_K: f64 = 2.0e-10;
// Conservative operation count for a three-segment material integral and its
// multiplication/accumulation. This is an IEEE arithmetic error bound, not an
// additional physical or temperature tolerance.
const ROUNDING_GAMMA: f64 = (32.0 * f64::EPSILON) / (1.0 - 32.0 * f64::EPSILON);

fn temperature_ulp(t: f64) -> f64 {
    let absolute = t.abs();
    f64::from_bits(absolute.to_bits() + 1) - absolute
}

fn surface_resolution(t: f64) -> f64 {
    8.0 * f64::EPSILON * t.abs().max(1.0)
}

#[derive(Clone, Copy, Debug)]
pub struct Boundary {
    pub bed_c: f64,
    pub ambient_c: f64,
    pub radiant_c: f64,
    pub bed_contact_w_m2_k: f64,
    pub convection_w_m2_k: f64,
    pub emissivity: f64,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub temperatures_c: Vec<f64>,
    /// Integrated signed heat INTO material, per unit horizontal area.
    pub bed_heat_j_m2: f64,
    pub convection_heat_j_m2: f64,
    pub radiation_heat_j_m2: f64,
    pub surface_c: f64,
    pub bottom_surface_c: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct SurfaceTemperatures {
    pub top_c: f64,
    pub bottom_c: f64,
}

#[derive(Clone, Copy)]
struct Surface {
    temperature: f64,
    // Signed heat flux into material, W/m²; both derivatives are nonpositive.
    first_heat: f64,
    second_heat: f64,
    conductance: f64,
}

fn valid_temperature(t: f64) -> bool {
    t.is_finite() && t > -273.15
}

fn validate(
    material: &Material,
    depth: f64,
    old: &[f64],
    boundary: &Boundary,
) -> Result<(f64, f64, f64), String> {
    if !depth.is_finite() || depth <= 0.0 || old.is_empty() {
        return Err("heat column requires positive finite depth and at least one layer".into());
    }
    if !old.iter().copied().all(valid_temperature)
        || ![boundary.bed_c, boundary.ambient_c, boundary.radiant_c]
            .into_iter()
            .all(valid_temperature)
    {
        return Err("heat column temperatures must be finite and above absolute zero".into());
    }
    if ![
        boundary.bed_contact_w_m2_k,
        boundary.convection_w_m2_k,
        boundary.emissivity,
    ]
    .into_iter()
    .all(|v| v.is_finite() && v >= 0.0)
        || boundary.emissivity > 1.0
    {
        return Err(
            "heat column boundary coefficients must be finite and nonnegative; emissivity <= 1"
                .into(),
        );
    }
    let mut low = old.iter().copied().fold(f64::INFINITY, f64::min);
    let mut high = old.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    for (active, t) in [
        (boundary.bed_contact_w_m2_k > 0.0, boundary.bed_c),
        (boundary.convection_w_m2_k > 0.0, boundary.ambient_c),
        (boundary.emissivity > 0.0, boundary.radiant_c),
    ] {
        if active {
            low = low.min(t);
            high = high.max(t);
        }
    }
    for t in [low, high, material.lo_c, material.hi_c] {
        if t >= low && t <= high {
            let (cp, k) = material.props(t);
            if !cp.is_finite() || cp <= 0.0 || !k.is_finite() || k <= 0.0 {
                return Err(
                    "heat column needs positive finite cp(T) and k(T) across its thermal bounds"
                        .into(),
                );
            }
        }
    }
    let cp_min = material.minimum_cp_between(low, high);
    Ok((low, high, cp_min))
}

/// Safeguarded Newton solve of a strictly increasing scalar balance. Stopping is
/// tied to a temperature-equivalent root residual and floating-point resolution,
/// never to a fixed heat cutoff. No root is clipped into the bracket afterward.
fn monotone_root(
    mut low: f64,
    mut high: f64,
    mut equation: impl FnMut(f64) -> (f64, f64),
) -> Result<f64, String> {
    if low == high {
        return Ok(low);
    }
    let mut x = low + (high - low) * 0.5;
    for _ in 0..100 {
        let (f, derivative) = equation(x);
        if !f.is_finite() || !derivative.is_finite() || derivative <= 0.0 {
            return Err("nonfinite or nonmonotone heat-column surface balance".into());
        }
        let resolution = surface_resolution(x);
        if f.abs() <= derivative * resolution {
            return Ok(x);
        }
        if f > 0.0 {
            high = x;
        } else {
            low = x;
        }
        let newton = x - f / derivative;
        let next = if newton > low && newton < high {
            newton
        } else {
            low + (high - low) * 0.5
        };
        if next == x {
            return Err("heat-column surface root stalled above residual tolerance".into());
        }
        x = next;
    }
    Err("heat-column surface balance did not converge".into())
}

fn radiation_out(t: f64, surroundings: f64, emissivity: f64) -> f64 {
    let tk = t + 273.15;
    let rk = surroundings + 273.15;
    // A factored fourth-power difference remains accurate near equilibrium.
    emissivity * SIGMA * (t - surroundings) * (tk + rk) * (tk * tk + rk * rk)
}

fn bottom(material: &Material, t: f64, half: f64, b: &Boundary) -> Result<Surface, String> {
    let contact = b.bed_contact_w_m2_k;
    if contact == 0.0 {
        return Ok(Surface {
            temperature: t,
            first_heat: 0.0,
            second_heat: 0.0,
            conductance: 0.0,
        });
    }
    let surface = monotone_root(t.min(b.bed_c), t.max(b.bed_c), |s| {
        (
            material.conductivity_integral(t, s) / half + contact * (s - b.bed_c),
            material.conductivity(s) / half + contact,
        )
    })?;
    Ok(Surface {
        temperature: surface,
        first_heat: contact * (b.bed_c - surface),
        second_heat: 0.0,
        conductance: contact * material.conductivity(t)
            / (material.conductivity(surface) + half * contact),
    })
}

fn top(material: &Material, t: f64, half: f64, b: &Boundary) -> Result<Surface, String> {
    if b.convection_w_m2_k == 0.0 && b.emissivity == 0.0 {
        return Ok(Surface {
            temperature: t,
            first_heat: 0.0,
            second_heat: 0.0,
            conductance: 0.0,
        });
    }
    let mut low = t;
    let mut high = t;
    if b.convection_w_m2_k > 0.0 {
        low = low.min(b.ambient_c);
        high = high.max(b.ambient_c);
    }
    if b.emissivity > 0.0 {
        low = low.min(b.radiant_c);
        high = high.max(b.radiant_c);
    }
    let outward =
        |s| b.convection_w_m2_k * (s - b.ambient_c) + radiation_out(s, b.radiant_c, b.emissivity);
    let outward_derivative =
        |s: f64| b.convection_w_m2_k + 4.0 * b.emissivity * SIGMA * (s + 273.15).powi(3);
    let surface = monotone_root(low, high, |s| {
        (
            material.conductivity_integral(t, s) / half + outward(s),
            material.conductivity(s) / half + outward_derivative(s),
        )
    })?;
    let dg = outward_derivative(surface);
    Ok(Surface {
        temperature: surface,
        first_heat: b.convection_w_m2_k * (b.ambient_c - surface),
        second_heat: -radiation_out(surface, b.radiant_c, b.emissivity),
        conductance: dg * material.conductivity(t) / (material.conductivity(surface) + half * dg),
    })
}

/// Instantaneous boundary temperatures for an existing layer state, before any
/// time integration. Their names distinguish the bed side from the free surface.
pub fn boundary_temperatures(
    material: &Material,
    depth_m: f64,
    temperatures_c: &[f64],
    boundary: &Boundary,
) -> Result<SurfaceTemperatures, String> {
    validate(material, depth_m, temperatures_c, boundary)?;
    let half = depth_m / (2.0 * temperatures_c.len() as f64);
    Ok(SurfaceTemperatures {
        top_c: top(material, *temperatures_c.last().unwrap(), half, boundary)?.temperature,
        bottom_c: bottom(material, temperatures_c[0], half, boundary)?.temperature,
    })
}

struct Balance<'a> {
    material: &'a Material,
    boundary: &'a Boundary,
    old: &'a [f64],
    dz: f64,
    mass: f64,
    dt: f64,
    cp_min: f64,
}

impl Balance<'_> {
    /// A residual below the usual tolerance satisfies the componentwise check. For
    /// very stiff implicit steps, subtracting representable neighbouring T
    /// values can instead leave a residual of order dt*k/dz*ULP(T), even at a
    /// stationary analytic solution. In that case require a componentwise
    /// backward-error bound from |J|*ULP(T) and the actual evaluated terms.
    ///
    /// Independently check total stored versus boundary heat with NO internal
    /// conduction terms in its rounding budget. Thus stiffness cannot mask a
    /// drift in the uniform-temperature/total-energy mode.
    fn converged(&self, t: &[f64], residual: &[f64], norm: f64) -> Result<bool, String> {
        let ordinary_residual = norm <= RESIDUAL_K;
        let base = bottom(self.material, t[0], self.dz / 2.0, self.boundary)?;
        let surface = top(
            self.material,
            *t.last().unwrap(),
            self.dz / 2.0,
            self.boundary,
        )?;
        let base_error = self.boundary.bed_contact_w_m2_k * surface_resolution(base.temperature)
            + ROUNDING_GAMMA * base.first_heat.abs();
        let top_derivative = self.boundary.convection_w_m2_k
            + 4.0 * self.boundary.emissivity * SIGMA * (surface.temperature + 273.15).powi(3);
        let top_error = top_derivative * surface_resolution(surface.temperature)
            + ROUNDING_GAMMA * (surface.first_heat.abs() + surface.second_heat.abs());
        let tolerance = self.mass * self.cp_min * RESIDUAL_K;
        let mut stored_total = 0.0;
        let mut stored_magnitude = 0.0;
        let mut stored_representation = 0.0;
        for i in 0..t.len() {
            let stored = self.mass * self.material.enthalpy_change(self.old[i], t[i]);
            let capacity_ulp = self.mass * self.material.cp(t[i]) * temperature_ulp(t[i]);
            stored_total += stored;
            stored_magnitude += stored.abs();
            stored_representation += capacity_ulp;
            if ordinary_residual {
                continue;
            }
            let mut allowance = tolerance + capacity_ulp + ROUNDING_GAMMA * stored.abs();
            for j in [i.checked_sub(1), (i + 1 < t.len()).then_some(i + 1)]
                .into_iter()
                .flatten()
            {
                let represented = self.dt / self.dz
                    * (self.material.conductivity(t[i]) * temperature_ulp(t[i])
                        + self.material.conductivity(t[j]) * temperature_ulp(t[j]));
                let transfer = self.dt * self.material.conductivity_integral(t[i], t[j]) / self.dz;
                allowance += represented + ROUNDING_GAMMA * transfer.abs();
            }
            if i == 0 {
                allowance += self.dt * (base.conductance * temperature_ulp(t[i]) + base_error);
            }
            if i + 1 == t.len() {
                allowance += self.dt * (surface.conductance * temperature_ulp(t[i]) + top_error);
            }
            if !allowance.is_finite() || residual[i].abs() > allowance {
                return Ok(false);
            }
        }
        let boundary = self.dt * (base.first_heat + surface.first_heat + surface.second_heat);
        let accumulated_epsilon = (t.len() as f64 + 32.0) * f64::EPSILON;
        let sum_gamma = accumulated_epsilon / (1.0 - accumulated_epsilon);
        let global_allowance = tolerance * t.len() as f64
            + stored_representation
            + sum_gamma * (stored_magnitude + boundary.abs())
            + self.dt * (base_error + top_error);
        Ok(global_allowance.is_finite() && (stored_total - boundary).abs() <= global_allowance)
    }

    fn residual(&self, t: &[f64], out: &mut [f64]) -> Result<f64, String> {
        for (i, r) in out.iter_mut().enumerate() {
            *r = self.mass * self.material.enthalpy_change(self.old[i], t[i]);
        }
        // Every internal face enters its two neighbours with opposite signs.
        for i in 0..t.len() - 1 {
            let heat = self.dt * self.material.conductivity_integral(t[i], t[i + 1]) / self.dz;
            out[i] -= heat;
            out[i + 1] += heat;
        }
        let base = bottom(self.material, t[0], self.dz / 2.0, self.boundary)?;
        let surface = top(
            self.material,
            *t.last().unwrap(),
            self.dz / 2.0,
            self.boundary,
        )?;
        out[0] -= self.dt * base.first_heat;
        *out.last_mut().unwrap() -= self.dt * (surface.first_heat + surface.second_heat);
        let norm = out
            .iter()
            .map(|v| v.abs() / (self.mass * self.cp_min))
            .fold(0.0, f64::max);
        if !out.iter().all(|v| v.is_finite()) || !norm.is_finite() {
            return Err("nonfinite heat-column enthalpy residual".into());
        }
        Ok(norm)
    }

    fn correction(
        &self,
        t: &[f64],
        residual: &[f64],
        c: &mut [f64],
        d: &mut [f64],
    ) -> Result<(), String> {
        let base = bottom(self.material, t[0], self.dz / 2.0, self.boundary)?;
        let surface = top(
            self.material,
            *t.last().unwrap(),
            self.dz / 2.0,
            self.boundary,
        )?;
        for i in 0..t.len() {
            let faces = usize::from(i > 0) + usize::from(i + 1 < t.len());
            let mut diagonal = self.mass * self.material.cp(t[i])
                + self.dt * faces as f64 * self.material.conductivity(t[i]) / self.dz;
            if i == 0 {
                diagonal += self.dt * base.conductance;
            }
            if i + 1 == t.len() {
                diagonal += self.dt * surface.conductance;
            }
            let lower = if i > 0 {
                -self.dt * self.material.conductivity(t[i - 1]) / self.dz
            } else {
                0.0
            };
            let upper = if i + 1 < t.len() {
                -self.dt * self.material.conductivity(t[i + 1]) / self.dz
            } else {
                0.0
            };
            let pivot = diagonal - if i > 0 { lower * c[i - 1] } else { 0.0 };
            if !pivot.is_finite() || pivot <= 0.0 {
                return Err("invalid heat-column Newton pivot".into());
            }
            c[i] = upper / pivot;
            d[i] = (-residual[i] - if i > 0 { lower * d[i - 1] } else { 0.0 }) / pivot;
        }
        for i in (0..t.len() - 1).rev() {
            d[i] -= c[i] * d[i + 1];
        }
        if !d.iter().all(|v| v.is_finite()) {
            return Err("nonfinite heat-column Newton correction".into());
        }
        Ok(())
    }
}

/// Backward-Euler sensible-enthalpy balance, per unit horizontal area. Internal
/// conductivity uses the exact Kirchhoff potential. The Newton Jacobian is
/// tridiagonal with analytic boundary derivatives. There is no dz² time-step
/// restriction; temporal accuracy still requires refinement. Failure is returned
/// without replacing the old state or clipping a nonconverged solution.
pub fn advance(
    material: &Material,
    density_kg_m3: f64,
    depth_m: f64,
    old_c: &[f64],
    dt_s: f64,
    boundary: &Boundary,
) -> Result<Step, String> {
    let (low, high, cp_min) = validate(material, depth_m, old_c, boundary)?;
    if !density_kg_m3.is_finite() || density_kg_m3 <= 0.0 || !dt_s.is_finite() || dt_s < 0.0 {
        return Err("heat-column density must be positive and dt finite and nonnegative".into());
    }
    let n = old_c.len();
    let dz = depth_m / n as f64;
    let balance = Balance {
        material,
        boundary,
        old: old_c,
        dz,
        mass: density_kg_m3 * dz,
        dt: dt_s,
        cp_min,
    };
    let mut t = old_c.to_vec();
    let mut residuals = vec![0.0; n];
    let mut trial_residuals = vec![0.0; n];
    let mut c = vec![0.0; n];
    let mut d = vec![0.0; n];
    let mut trial = vec![0.0; n];
    let mut norm = balance.residual(&t, &mut residuals)?;
    for _ in 0..64 {
        if balance.converged(&t, &residuals, norm)? {
            let base = bottom(material, t[0], dz / 2.0, boundary)?;
            let surface = top(material, *t.last().unwrap(), dz / 2.0, boundary)?;
            return Ok(Step {
                temperatures_c: t,
                bed_heat_j_m2: dt_s * base.first_heat,
                convection_heat_j_m2: dt_s * surface.first_heat,
                radiation_heat_j_m2: dt_s * surface.second_heat,
                surface_c: surface.temperature,
                bottom_surface_c: base.temperature,
            });
        }
        balance.correction(&t, &residuals, &mut c, &mut d)?;
        let mut alpha = 1.0;
        let mut accepted = false;
        for _ in 0..48 {
            let mut bounded = true;
            for i in 0..n {
                trial[i] = t[i] + alpha * d[i];
                bounded &= trial[i].is_finite() && trial[i] >= low && trial[i] <= high;
            }
            if bounded {
                let candidate = balance.residual(&trial, &mut trial_residuals)?;
                if balance.converged(&trial, &trial_residuals, candidate)?
                    || candidate < norm * (1.0 - 1e-4 * alpha)
                {
                    t.copy_from_slice(&trial);
                    residuals.copy_from_slice(&trial_residuals);
                    norm = candidate;
                    accepted = true;
                    break;
                }
            }
            alpha *= 0.5;
        }
        if !accepted {
            return Err(format!(
                "heat-column Newton line search failed (residual {norm:e} K)"
            ));
        }
    }
    Err(format!(
        "heat-column enthalpy solve did not converge (residual {norm:e} K)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn insulated() -> Boundary {
        Boundary {
            bed_c: 35.0,
            ambient_c: 35.0,
            radiant_c: 35.0,
            bed_contact_w_m2_k: 0.0,
            convection_w_m2_k: 0.0,
            emissivity: 0.0,
        }
    }

    fn close(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() <= tol,
            "actual {actual:.15e}, expected {expected:.15e}, tolerance {tol:e}"
        );
    }

    fn stored_change(mat: &Material, rho: f64, depth: f64, old: &[f64], new: &[f64]) -> f64 {
        rho * depth / old.len() as f64
            * old
                .iter()
                .zip(new)
                .map(|(&a, &b)| mat.enthalpy_change(a, b))
                .sum::<f64>()
    }

    #[test]
    fn conductivity_potential_integrates_knots_and_small_changes() {
        let mat = Material::new(58.0, 1250.0, 5.0, 2020.0, 1.05, 0.13, 0.19, 6.0);
        // 50..55: 0.13; 55..61: linear 0.13..19; 61..70: 0.19.
        close(
            mat.conductivity_integral(50.0, 70.0),
            5.0 * 0.13 + 6.0 * 0.16 + 9.0 * 0.19,
            1e-14,
        );
        close(mat.conductivity_integral(70.0, 50.0), -3.32, 1e-14);
        let t: f64 = 200.0;
        let tiny = f64::from_bits(t.to_bits() + 1);
        close(mat.conductivity_integral(t, tiny), 0.19 * (tiny - t), 1e-28);
    }

    #[test]
    fn analytic_contact_convection_steady_slab_is_stationary_for_any_layer_count() {
        let (rho, depth, k, cp) = (1240.0, 0.001, 0.19, 2100.0);
        let mat = Material::constant(cp, k);
        let b = Boundary {
            bed_c: 200.0,
            ambient_c: 35.0,
            bed_contact_w_m2_k: 250.0,
            convection_w_m2_k: 8.0,
            ..insulated()
        };
        let q = (b.bed_c - b.ambient_c)
            / (1.0 / b.bed_contact_w_m2_k + depth / k + 1.0 / b.convection_w_m2_k);
        for n in [1, 2, 8, 31] {
            let old: Vec<_> = (0..n)
                .map(|i| {
                    b.bed_c
                        - q / b.bed_contact_w_m2_k
                        - q * (i as f64 + 0.5) * depth / (n as f64 * k)
                })
                .collect();
            let step = advance(&mat, rho, depth, &old, 123.0, &b).unwrap();
            for (&a, &t) in step.temperatures_c.iter().zip(&old) {
                close(a, t, 2e-10);
            }
            close(
                step.bottom_surface_c,
                b.bed_c - q / b.bed_contact_w_m2_k,
                2e-10,
            );
            close(step.surface_c, b.ambient_c + q / b.convection_w_m2_k, 2e-10);
            close(step.bed_heat_j_m2, q * 123.0, 1e-5);
            close(step.convection_heat_j_m2, -q * 123.0, 1e-5);
            assert_eq!(step.radiation_heat_j_m2, 0.0);
        }
    }

    #[test]
    fn exact_radiative_steady_slab_uses_surface_temperature_and_separate_surroundings() {
        let mat = Material::constant(2160.0, 0.19);
        let b = Boundary {
            bed_c: 200.0,
            bed_contact_w_m2_k: 250.0,
            convection_w_m2_k: 8.0,
            emissivity: 0.92,
            ..insulated()
        };
        // Independently solve the constant-k full-slab scalar energy equation.
        let mut low: f64 = 35.0;
        let mut high: f64 = 200.0;
        for _ in 0..90 {
            let s = (low + high) / 2.0;
            let input = (200.0 - s) / (1.0 / 250.0 + 0.001 / 0.19);
            let output =
                8.0 * (s - 35.0) + 0.92 * SIGMA * ((s + 273.15).powi(4) - 308.15_f64.powi(4));
            if input > output {
                low = s;
            } else {
                high = s;
            }
        }
        let surface = (low + high) / 2.0;
        close(surface, 174.591_814_600_155_15, 1e-10);
        let q = (200.0 - surface) / (1.0 / 250.0 + 0.001 / 0.19);
        for n in [1, 4, 16] {
            let old: Vec<_> = (0..n)
                .map(|i| 200.0 - q / 250.0 - q * (i as f64 + 0.5) * 0.001 / (n as f64 * 0.19))
                .collect();
            let step = advance(&mat, 1240.0, 0.001, &old, 100.0, &b).unwrap();
            close(step.surface_c, surface, 1e-9);
            close(step.bottom_surface_c, 189.028_283_577_339_72, 1e-9);
            let sum = step.bed_heat_j_m2 + step.convection_heat_j_m2 + step.radiation_heat_j_m2;
            close(sum, 0.0, 1e-5);
        }
        let warm_radiant = Boundary {
            ambient_c: 35.0,
            radiant_c: 200.0,
            emissivity: 0.92,
            ..insulated()
        };
        let old = vec![35.0; 8];
        let step = advance(&mat, 1240.0, 0.001, &old, 1.0, &warm_radiant).unwrap();
        assert!(step.radiation_heat_j_m2 > 0.0);
        assert!(step.temperatures_c.iter().all(|&t| t >= 35.0 && t <= 200.0));
        assert_eq!(step.convection_heat_j_m2, 0.0);
        let zero_eps = advance(
            &mat,
            1240.0,
            0.001,
            &old,
            1.0,
            &Boundary {
                emissivity: 0.0,
                ..warm_radiant
            },
        )
        .unwrap();
        assert_eq!(zero_eps.temperatures_c, old);
        assert_eq!(zero_eps.radiation_heat_j_m2, 0.0);
    }

    fn diffusion_error(n: usize, time_steps: usize) -> f64 {
        let (rho, cp, k, depth) = (1240.0, 2100.0, 0.19, 0.001);
        let mat = Material::constant(cp, k);
        let alpha = k / (rho * cp);
        let time = 0.1 * depth * depth / alpha;
        let dt = time / time_steps as f64;
        let cell_mode = |i: usize| {
            let a = PI * i as f64 / n as f64;
            let z = PI * (i + 1) as f64 / n as f64;
            (z.sin() - a.sin()) / (z - a)
        };
        let initial: Vec<_> = (0..n).map(|i| 100.0 + 10.0 * cell_mode(i)).collect();
        let mut t = initial.clone();
        for _ in 0..time_steps {
            t = advance(&mat, rho, depth, &t, dt, &insulated())
                .unwrap()
                .temperatures_c;
        }
        let decay = (-PI * PI * 0.1).exp();
        close(t.iter().sum::<f64>() / n as f64, 100.0, 2e-10);
        t.iter()
            .enumerate()
            .map(|(i, &t)| (t - (100.0 + 10.0 * cell_mode(i) * decay)).abs())
            .fold(0.0, f64::max)
    }

    #[test]
    fn slab_diffusion_fourier_mode_refines_in_depth_and_time() {
        let coarse = diffusion_error(8, 2000);
        let middle = diffusion_error(16, 2000);
        let fine = diffusion_error(32, 2000);
        assert!(
            middle < coarse * 0.4,
            "depth refinement {coarse:e} -> {middle:e}"
        );
        assert!(
            fine < middle * 0.6,
            "depth refinement {middle:e} -> {fine:e}"
        );
        assert!(fine < 0.006, "fine-grid amplitude error {fine:e} K");
        let coarse_t = diffusion_error(64, 20);
        let middle_t = diffusion_error(64, 40);
        let fine_t = diffusion_error(64, 80);
        assert!(middle_t < coarse_t * 0.6);
        assert!(fine_t < middle_t * 0.65);
    }

    #[test]
    fn robin_slab_eigenmode_matches_contact_transient() {
        let (rho, cp, k, depth, hb) = (1240.0, 2100.0, 0.19, 0.001, 250.0);
        let mat = Material::constant(cp, k);
        let bi = hb * depth / k;
        let (mut low, mut high) = (0.0, PI / 2.0);
        for _ in 0..90 {
            let m = (low + high) / 2.0;
            if m * m.tan() < bi {
                low = m;
            } else {
                high = m;
            }
        }
        let mu = (low + high) / 2.0;
        let n = 32;
        let mode = |i: usize| {
            let a = mu * (1.0 - (i + 1) as f64 / n as f64);
            let b = mu * (1.0 - i as f64 / n as f64);
            (b.sin() - a.sin()) / (b - a)
        };
        let mut t: Vec<_> = (0..n).map(|i| 35.0 + 20.0 * mode(i)).collect();
        let boundary = Boundary {
            bed_contact_w_m2_k: hb,
            ..insulated()
        };
        let duration = 0.3 * depth * depth * rho * cp / k;
        for _ in 0..1000 {
            t = advance(&mat, rho, depth, &t, duration / 1000.0, &boundary)
                .unwrap()
                .temperatures_c;
        }
        for (i, &actual) in t.iter().enumerate() {
            close(
                actual,
                35.0 + 20.0 * mode(i) * (-0.3 * mu * mu).exp(),
                0.003,
            );
        }
    }

    #[test]
    fn nonlinear_insulated_layers_conserve_enthalpy_and_equilibrate_without_cfl_limit() {
        let mat = Material::new(58.0, 1250.0, 5.0, 2020.0, 1.05, 0.13, 0.19, 6.0);
        let old = vec![25.0, 40.0, 58.0, 80.0, 130.0, 200.0];
        let mean_h = old.iter().map(|&t| mat.enthalpy(t)).sum::<f64>() / old.len() as f64;
        let equilibrium = mat.temperature_of_enthalpy(mean_h);
        let step = advance(&mat, 1240.0, 0.001, &old, 10000.0, &insulated()).unwrap();
        assert!(
            step.temperatures_c
                .iter()
                .all(|&t| (25.0..=200.0).contains(&t))
        );
        close(
            stored_change(&mat, 1240.0, 0.001, &old, &step.temperatures_c),
            0.0,
            2e-6,
        );
        assert!(
            step.temperatures_c
                .iter()
                .all(|&t| (t - equilibrium).abs() < 0.04)
        );
        assert_eq!(step.bed_heat_j_m2, 0.0);
        assert_eq!(step.convection_heat_j_m2, 0.0);
        assert_eq!(step.radiation_heat_j_m2, 0.0);
        let uniform = vec![73.123456789; 12];
        assert_eq!(
            advance(&mat, 1240.0, 0.001, &uniform, 1e6, &insulated())
                .unwrap()
                .temperatures_c,
            uniform
        );
    }

    #[test]
    fn nonlinear_boundary_heat_channels_equal_stored_enthalpy_change() {
        let mat = Material::new(58.0, 1250.0, 5.0, 2020.0, 1.05, 0.13, 0.19, 6.0);
        let old = vec![25.0, 45.0, 57.0, 62.0, 100.0, 180.0, 220.0];
        let boundary = Boundary {
            bed_c: 210.0,
            ambient_c: 35.0,
            radiant_c: 120.0,
            bed_contact_w_m2_k: 250.0,
            convection_w_m2_k: 8.0,
            emissivity: 0.92,
        };
        let step = advance(&mat, 1240.0, 0.001, &old, 17.0, &boundary).unwrap();
        let supplied = step.bed_heat_j_m2 + step.convection_heat_j_m2 + step.radiation_heat_j_m2;
        close(
            stored_change(&mat, 1240.0, 0.001, &old, &step.temperatures_c),
            supplied,
            2e-6,
        );
        assert!(
            step.temperatures_c
                .iter()
                .all(|&t| (25.0..=220.0).contains(&t))
        );
        assert!(step.surface_c < *step.temperatures_c.last().unwrap());
        assert!(step.bottom_surface_c > step.temperatures_c[0]);
    }

    #[test]
    fn isothermal_radiation_transient_matches_independent_integrated_fourth_power_law() {
        // Very high conductivity isolates the lumped limit without changing the
        // radiation law. The reference is an integrated continuous ODE, not BE.
        let (rho, cp, depth, eps, tr, t0) = (1240.0, 2100.0, 0.0002, 0.92, 308.15, 473.15);
        let material = Material::constant(cp, 1e6);
        let boundary = Boundary {
            emissivity: eps,
            ..insulated()
        };
        let duration = 2.0;
        let a = eps * SIGMA / (rho * cp * depth);
        let primitive = |t: f64| {
            ((t - tr) / (t + tr)).ln() / (4.0 * tr.powi(3)) - (t / tr).atan() / (2.0 * tr.powi(3))
        };
        let target = primitive(t0) - a * duration;
        let (mut low, mut high) = (tr + 1e-9, t0);
        for _ in 0..100 {
            let t = (low + high) / 2.0;
            if primitive(t) > target {
                high = t;
            } else {
                low = t;
            }
        }
        let reference = (low + high) / 2.0 - 273.15;
        let mut t = vec![200.0];
        for _ in 0..1000 {
            t = advance(&material, rho, depth, &t, duration / 1000.0, &boundary)
                .unwrap()
                .temperatures_c;
        }
        close(t[0], reference, 0.0015);
    }

    #[test]
    fn invalid_inputs_are_rejected_without_modifying_the_state() {
        let mat = Material::constant(2100.0, 0.19);
        let old = vec![100.0, 50.0];
        assert!(advance(&mat, 1240.0, 0.001, &old, -1.0, &insulated()).is_err());
        assert!(advance(&mat, 1240.0, 0.0, &old, 1.0, &insulated()).is_err());
        assert!(
            advance(
                &mat,
                1240.0,
                0.001,
                &old,
                1.0,
                &Boundary {
                    emissivity: 1.1,
                    ..insulated()
                }
            )
            .is_err()
        );
        assert!(
            advance(
                &Material::constant(2100.0, -0.1),
                1240.0,
                0.001,
                &old,
                1.0,
                &insulated()
            )
            .is_err()
        );
        assert_eq!(old, vec![100.0, 50.0]);
    }

    #[test]
    fn roundoff_allowance_cannot_hide_a_spurious_total_energy_change() {
        let material = Material::constant(2100.0, 0.19);
        let boundary = insulated();
        let old = vec![50.0; 8];
        let wrong = vec![50.001; 8];
        let balance = Balance {
            material: &material,
            boundary: &boundary,
            old: &old,
            dz: 0.001 / 8.0,
            mass: 1240.0 * 0.001 / 8.0,
            dt: 1e12,
            cp_min: 2100.0,
        };
        let mut residual = vec![0.0; old.len()];
        let norm = balance.residual(&wrong, &mut residual).unwrap();
        // At this enormous dt the per-row |J|*ULP floor is larger than
        // this incorrect uniform-temperature change. Its total energy is
        // nevertheless incompatible with an insulated column and must fail.
        assert!(!balance.converged(&wrong, &residual, norm).unwrap());
        // Even an apparently tiny assembled row norm cannot bypass the
        // independently recomputed total stored/boundary energy balance.
        assert!(!balance.converged(&wrong, &vec![0.0; 8], 0.0).unwrap());
    }
}
