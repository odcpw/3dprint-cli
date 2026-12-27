//! Local nonlinear heat balances. Transport coefficients remain frozen per step.
use crate::physics::material::Material;

pub(super) struct ColumnStep<'a> {
    pub material: &'a Material,
    pub masses: &'a [f64],
    pub old_c: &'a [f64],
    pub faces: &'a [f64],
    pub losses: &'a [f64],
    pub base_g: f64,
    pub base_c: f64,
    pub ambient_c: f64,
    pub dt: f64,
}

impl ColumnStep<'_> {
    fn residual(&self, t: &[f64], i: usize) -> f64 {
        let mut power = self.losses[i] * (t[i] - self.ambient_c);
        if i == 0 {
            power += self.base_g * (t[i] - self.base_c);
        } else {
            power += self.faces[i] * (t[i] - t[i - 1]);
        }
        if i + 1 < t.len() {
            power += self.faces[i + 1] * (t[i] - t[i + 1]);
        }
        self.masses[i] * self.material.enthalpy_change(self.old_c[i], t[i]) + self.dt * power
    }
    fn residual_norm(&self, t: &[f64], cp_min: f64, residuals: &mut [f64]) -> f64 {
        let mut norm: f64 = 0.;
        for (i, residual) in residuals.iter_mut().enumerate() {
            *residual = self.residual(t, i);
            let scaled = residual.abs() / (self.masses[i] * cp_min);
            norm = norm.max(if scaled.is_finite() {
                scaled
            } else {
                f64::INFINITY
            });
        }
        norm
    }
    // This is a temperature-equivalent residual tolerance, not a physics cutoff.
    // Every cell, including small changes and knot crossings, solves the same balance.
    pub fn solve(
        &self,
        next: &mut [f64],
        c: &mut [f64],
        d: &mut [f64],
        trial: &mut [f64],
    ) -> Result<(), &'static str> {
        let n = next.len();
        let mut low = self.old_c.iter().copied().fold(f64::INFINITY, f64::min);
        let mut high = self.old_c.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if self.losses.iter().any(|&g| g > 0.) {
            low = low.min(self.ambient_c);
            high = high.max(self.ambient_c);
        }
        if self.base_g > 0. {
            low = low.min(self.base_c);
            high = high.max(self.base_c);
        }
        next.copy_from_slice(self.old_c);
        let cp_min = self.material.minimum_cp_between(low, high);
        if !cp_min.is_finite()
            || cp_min <= 0.
            || self.masses.iter().any(|&v| !v.is_finite() || v <= 0.)
        {
            return Err("thermal material has nonpositive or non-finite heat capacity");
        }
        if self
            .faces
            .iter()
            .chain(self.losses)
            .chain(std::iter::once(&self.base_g))
            .any(|&g| !g.is_finite() || g < 0.)
        {
            return Err("thermal column has invalid conductance");
        }
        // Reuse c for residuals, then Thomas coefficients, then trial
        // residuals. Their lifetimes do not overlap; no extra allocation.
        let mut residual = self.residual_norm(next, cp_min, c);
        for _ in 0..32 {
            if residual <= 1e-10 {
                return Ok(());
            }
            let (mut pc, mut pd) = (0., 0.);
            for i in 0..n {
                let lower = if i == 0 { self.base_g } else { self.faces[i] };
                let upper = self.faces[i + 1];
                let capacity = self.masses[i] * self.material.cp(next[i]);
                let diagonal = capacity + self.dt * (lower + upper + self.losses[i]);
                let a = if i == 0 { 0. } else { -self.dt * lower };
                let pivot = diagonal - a * pc;
                if !pivot.is_finite() || pivot <= 0. || !capacity.is_finite() || capacity <= 0. {
                    return Err("thermal nonlinear solve has invalid capacity or conductance");
                }
                pc = -self.dt * upper / pivot;
                pd = (-c[i] - a * pd) / pivot;
                c[i] = pc;
                d[i] = pd;
            }
            for i in (0..n - 1).rev() {
                d[i] -= c[i] * d[i + 1];
            }
            let mut alpha = 1.0_f64;
            let mut accepted = false;
            for _ in 0..32 {
                for i in 0..n {
                    // Projection safeguards Newton trial iterates only. The final
                    // temperatures must still satisfy the energy residual.
                    trial[i] = (next[i] + alpha * d[i]).clamp(low, high);
                }
                let norm = self.residual_norm(trial, cp_min, c);
                if trial
                    .iter()
                    .all(|t| t.is_finite() && *t >= low && *t <= high)
                    && (norm < residual || norm <= 1e-10)
                {
                    next.copy_from_slice(trial);
                    residual = norm;
                    accepted = true;
                    break;
                }
                alpha *= 0.5;
            }
            if !accepted {
                return Err("thermal nonlinear column solve did not converge");
            }
        }
        Err("thermal nonlinear column solve did not converge")
    }
}

/// Exact time integral for two cells in one affine-cp material segment.
/// Solve for u=ln(initial gap / final gap); unlike time marching, work does not
/// grow with the relaxation time or requested transient accuracy.
#[allow(clippy::too_many_arguments)]
fn affine_heat(
    material: &Material,
    hot: f64,
    cold: f64,
    mh: f64,
    mc: f64,
    g: f64,
    dt: f64,
    slope: f64,
    tolerance: f64,
) -> Result<f64, &'static str> {
    let w = mh / (mh + mc);
    let v = mc / (mh + mc);
    let reduced_mass = mh * v;
    let gap = hot - cold;
    let ch = material.cp(hot);
    let cc = material.cp(cold);
    let c0 = w * ch + v * cc;
    let b = slope * slope * w * v;
    let curvature = b * gap * gap;
    let ce = (c0 * c0 + curvature).sqrt();
    let target = g * dt / reduced_mass;
    let (cp_min, cp_max) = (ch.min(cc), ch.max(cc));
    let (mut lo, mut hi) = (target / cp_max, target / cp_min);
    let mut u = (target * c0 / (ch * cc)).clamp(lo, hi);
    for _ in 0..64 {
        let ratio = (-u).exp();
        let one_minus = -(-u).exp_m1();
        let diff_squares = -(-2. * u).exp_m1();
        let c = (c0 * c0 + curvature * diff_squares).sqrt();
        let change = curvature * diff_squares / (c + c0);
        let elapsed = ce * u + ce * (change / (ce + c0)).ln_1p() - 2. * change
            + slope * (v - w) * gap * one_minus;
        let residual = elapsed - target;
        let temperature_error = residual.abs() / cp_min * gap * (-lo).exp();
        if temperature_error <= tolerance || (hi - lo) * gap * (-lo).exp() <= tolerance {
            // Reconstruct heat from the gap decrement, preserving transfers
            // smaller than the hot temperature's floating-point resolution.
            let mean_hot = (ch + c + slope * v * gap * ratio) / 2.;
            let mean_cold = (cc + c - slope * w * gap * ratio) / 2.;
            return Ok(reduced_mass * gap * one_minus * mean_hot * mean_cold / ((c0 + c) / 2.));
        }
        if residual > 0. {
            hi = u;
        } else {
            lo = u;
        }
        let d = gap * ratio;
        let derivative = (c + slope * v * d) * (c - slope * w * d) / c;
        let candidate = u - residual / derivative;
        u = if candidate.is_finite() && lo < candidate && candidate < hi {
            candidate
        } else {
            (lo + hi) / 2.
        };
    }
    Err("thermal affine pair solve did not converge")
}

// A pair has at most four known cp-knot events. Integrate their elapsed time
// in log remaining heat u=-ln(1-q/q_eq). dt/dq diverges near equilibrium;
// dt/du=(q_eq-q)/(G*(Th-Tc)) remains finite there. This removes the endpoint
// singularity instead of relaxing the heat-error budget or skipping a knot.
fn event_time(
    f: &impl Fn(f64) -> Option<f64>,
    lo: f64,
    hi: f64,
    tolerance: f64,
    max_time: f64,
) -> Result<f64, &'static str> {
    fn value(f: &impl Fn(f64) -> Option<f64>, q: f64) -> Result<f64, &'static str> {
        f(q).filter(|v| v.is_finite() && *v > 0.)
            .ok_or("thermal event has invalid heat rate")
    }
    #[allow(clippy::too_many_arguments)]
    fn refine(
        f: &impl Fn(f64) -> Option<f64>,
        lo: f64,
        hi: f64,
        samples: [f64; 3],
        whole: f64,
        tolerance: f64,
        depth: usize,
        max_time: f64,
    ) -> Result<f64, &'static str> {
        let mid = (lo + hi) / 2.;
        let a = value(f, (lo + mid) / 2.)?;
        let b = value(f, (mid + hi) / 2.)?;
        let left = (mid - lo) * (samples[0] + 4. * a + samples[1]) / 6.;
        let right = (hi - mid) * (samples[1] + 4. * b + samples[2]) / 6.;
        let difference = left + right - whole;
        if difference.abs() <= 15. * tolerance {
            return Ok(left + right + difference / 15.);
        }
        if depth == 0 || mid == lo || mid == hi {
            return Err("thermal knot time quadrature did not converge");
        }
        let first = refine(
            f,
            lo,
            mid,
            [samples[0], a, samples[1]],
            left,
            tolerance / 2.,
            depth - 1,
            max_time,
        )?;
        if first >= max_time {
            return Ok(max_time);
        }
        Ok(first
            + refine(
                f,
                mid,
                hi,
                [samples[1], b, samples[2]],
                right,
                tolerance / 2.,
                depth - 1,
                max_time - first,
            )?)
    }
    let samples = [value(f, lo)?, value(f, (lo + hi) / 2.)?, value(f, hi)?];
    let whole = (hi - lo) * (samples[0] + 4. * samples[1] + samples[2]) / 6.;
    refine(f, lo, hi, samples, whole, tolerance, 24, max_time)
}

/// Heat exchanged by two cells of the same material. Constant cp retains the
/// analytic exponential. Nonlinear cp integrates conserved heat, with checked
/// RK stages and step doubling; rejected trials never mutate temperatures.
pub(super) fn pair_heat(
    material: &Material,
    ta: f64,
    tb: f64,
    ma: f64,
    mb: f64,
    conductance: f64,
    duration: f64,
) -> Result<f64, &'static str> {
    if [ta, tb, ma, mb, conductance, duration]
        .iter()
        .any(|v| !v.is_finite())
        || ma <= 0.
        || mb <= 0.
        || conductance < 0.
        || duration < 0.
    {
        return Err("thermal pair has invalid state, mass, conductance or duration");
    }
    if conductance == 0. || duration == 0. || ta == tb {
        return Ok(0.);
    }
    if let Some(cp) = material.constant_cp_between(ta, tb) {
        if !cp.is_finite() || cp <= 0. {
            return Err("thermal pair has invalid heat capacity");
        }
        let (ca, cb) = (ma * cp, mb * cp);
        let fraction = -(-conductance * duration * (1. / ca + 1. / cb)).exp_m1();
        return Ok((ta - tb) * fraction * ca * cb / (ca + cb));
    }
    let (hot, cold, mh, mc, sign) = if ta >= tb {
        (ta, tb, ma, mb, 1.)
    } else {
        (tb, ta, mb, ma, -1.)
    };
    let (hh, hc) = (material.enthalpy(hot), material.enthalpy(cold));
    let limit = mh * (mc / (mh + mc)) * material.enthalpy_change(cold, hot);
    let cp_min = material.minimum_cp_between(cold, hot);
    let cp_max = material.maximum_cp_between(cold, hot);
    if !cp_min.is_finite() || cp_min <= 0. || !cp_max.is_finite() {
        return Err("thermal pair has invalid heat capacity");
    }
    let tolerance = 1e-8 + 1e-9 * (hot - cold);
    let gap_bound = (hot - cold) * (-conductance * duration * (1. / mh + 1. / mc) / cp_max).exp();
    if gap_bound <= tolerance {
        return Ok(sign * limit);
    }
    if let Some(slope) = material.cp_slope_between(cold, hot) {
        return affine_heat(
            material,
            hot,
            cold,
            mh,
            mc,
            conductance,
            duration,
            slope,
            1e-10,
        )
        .map(|heat| sign * heat);
    }
    let mut knots = Vec::with_capacity(4);
    for knot in [material.lo_c, material.hi_c] {
        for q in [
            mh * material.enthalpy_change(knot, hot),
            mc * material.enthalpy_change(cold, knot),
        ] {
            if 0. < q && q < limit {
                knots.push(q);
            }
        }
    }
    if !limit.is_finite() || limit <= 0. || !conductance.is_finite() || conductance < 0. {
        return Err("thermal pair has invalid enthalpy or conductance");
    }
    let temperatures = |q: f64| -> Option<[f64; 2]> {
        if !(0.0..=limit).contains(&q) {
            return None;
        }
        let a = material.temperature_of_enthalpy(hh - q / mh);
        let b = material.temperature_of_enthalpy(hc + q / mc);
        if !a.is_finite() || !b.is_finite() || material.cp(a) <= 0. || material.cp(b) <= 0. {
            return None;
        }
        Some([a, b])
    };
    let rate = |q: f64| -> Option<f64> {
        let [a, b] = temperatures(q)?;
        // Roundoff at equilibrium must not reverse heat flow.
        if a < b && b - a > 1e-10 {
            return None;
        }
        Some(conductance * (a - b).max(0.))
    };
    let energy_budget = tolerance * mh.min(mc) * cp_min;
    let mut q = 0.;
    let mut time = 0.;
    let mut ceiling = limit;
    knots.sort_by(f64::total_cmp);
    knots.dedup();
    for knot in knots {
        let rate_now = rate(q).ok_or("thermal event has invalid heat rate")?;
        if rate_now <= 0. || (knot - q) / rate_now >= duration - time {
            ceiling = knot;
            break;
        }
        // Convert the heat budget at the event to a time budget. Using the
        // starting rate overconstrains a knot close to equilibrium by orders
        // of magnitude. The rate one heat budget before the knot bounds the
        // entire admissible timing displacement because rate(q) decreases.
        let heat_tolerance = energy_budget / 16.;
        let timing_rate =
            rate((knot - heat_tolerance).max(q)).ok_or("thermal event has invalid heat rate")?;
        let seconds = event_time(
            &|u| {
                let remaining_heat = limit * (-u).exp();
                rate(limit - remaining_heat).map(|r| remaining_heat / r)
            },
            -(-q / limit).ln_1p(),
            -(-knot / limit).ln_1p(),
            heat_tolerance / timing_rate,
            duration - time,
        )?;
        if seconds >= duration - time {
            ceiling = knot;
            break;
        }
        q = knot;
        time += seconds;
    }
    let rk4 = |q: f64, dt: f64| -> Option<f64> {
        let stage = |value: f64| -> Option<f64> {
            if value < q || value > ceiling {
                None
            } else {
                rate(value)
            }
        };
        let k1 = stage(q)?;
        let k2 = stage(q + dt * k1 / 2.)?;
        let k3 = stage(q + dt * k2 / 2.)?;
        let k4 = stage(q + dt * k3)?;
        let next = q + dt * (k1 + 2. * k2 + 2. * k3 + k4) / 6.;
        stage(next)?;
        Some(next)
    };
    let mut step = duration - time;
    let mut used_budget = 0.;
    // Reserve one quarter of the budget for the at most four knot-time integrals.
    for _ in 0..100_000 {
        if time >= duration {
            return Ok(sign * q);
        }
        let remaining_budget = 0.75 * tolerance - used_budget;
        // The heat rate decreases monotonically. This bounds all omitted heat
        // when the remaining time is too short to represent another update.
        if rate(q).ok_or("thermal pair has invalid heat rate")? * (duration - time)
            <= remaining_budget * mh.min(mc) * cp_min
        {
            return Ok(sign * q);
        }
        let [a, b] = temperatures(q).ok_or("thermal pair has invalid temperatures")?;
        // A passive two-body solution stays between its current temperatures
        // and their shared equilibrium. This bounds the entire remaining tail.
        // d(Th-Tc)/dt = -G*(Th-Tc)*(1/Ca+1/Cb). A maximum
        // cp gives a rigorous upper bound on the gap after the remaining time.
        let gap_bound =
            (a - b).abs() * (-conductance * (duration - time) * (1. / mh + 1. / mc) / cp_max).exp();
        if gap_bound <= remaining_budget {
            return Ok(sign * limit);
        }
        if let Some(slope) = material.cp_slope_between(b, a) {
            let tail = affine_heat(
                material,
                a,
                b,
                mh,
                mc,
                conductance,
                duration - time,
                slope,
                remaining_budget.min(1e-10),
            )?;
            return Ok(sign * (q + tail));
        }
        let dt = step.min(duration - time);
        if dt <= 0. || time + dt == time {
            return Err("thermal pair time step cannot advance");
        }
        let trial = (|| {
            let full = rk4(q, dt)?;
            let half = rk4(rk4(q, dt / 2.)?, dt / 2.)?;
            let error = (half - full).abs() / (15. * mh.min(mc) * cp_min);
            Some((half, error))
        })();
        if let Some((half, error)) = trial {
            let budget = 0.75 * tolerance * dt / duration;
            if error <= budget {
                q = half;
                used_budget += error;
                time += dt;
                step = if error < budget / 32. { dt * 2. } else { dt };
                continue;
            }
        }
        step = dt / 2.;
    }
    Err("thermal nonlinear pair solve did not converge")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_sweep_preserves_passive_heat_flow_across_material_events() {
        let material = Material::new(58., 1250., 5., 2020., 1.05, 0.13, 0.19, 6.);
        let mut state = 52137_u64;
        let mut sample = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 11) as f64 / (1_u64 << 53) as f64
        };
        for _ in 0..10000 {
            let hot = 55. + 180. * sample();
            let cold = 20. + 35. * sample();
            let mh = 10_f64.powf(-10. + 4. * sample());
            let mc = 10_f64.powf(-10. + 4. * sample());
            let g = 1e-5;
            let dt = 10_f64.powf(-5. + 7. * sample());
            let q = pair_heat(&material, hot, cold, mh, mc, g, dt).unwrap_or_else(|e| {
                panic!("{e}: hot={hot:?} cold={cold:?} mh={mh:?} mc={mc:?} g={g:?} dt={dt:?}")
            });
            let a = material.temperature_of_enthalpy(material.enthalpy(hot) - q / mh);
            let b = material.temperature_of_enthalpy(material.enthalpy(cold) + q / mc);
            assert!(
                a >= b - 1e-8 && a <= hot + 1e-8 && b >= cold - 1e-8,
                "{a}, {b}"
            );
        }
    }

    #[test]
    fn real_print_pair_near_material_knot_converges() {
        let material = Material::new(58., 1250., 5., 2020., 1.05, 0.13, 0.19, 6.);
        let (hot, cold, mh, mc, g, dt) = (
            76.30212594611963,
            49.98403424171909,
            1.3661307324020052e-9,
            2.464944514345847e-9,
            9.885770241307478e-6,
            2.505009927077481,
        );
        let q = pair_heat(&material, hot, cold, mh, mc, g, dt).unwrap();
        let a = material.temperature_of_enthalpy(material.enthalpy(hot) - q / mh);
        let b = material.temperature_of_enthalpy(material.enthalpy(cold) + q / mc);
        assert!(a >= b - 1e-10 && a <= hot && b >= cold, "{a}, {b}");
        // Independently integrate the temperature ODE with midpoint steps.
        let (mut x, mut y) = (hot, cold);
        let step = dt / 262144.;
        for _ in 0..262144 {
            let power = g * (x - y);
            let xm = x - step * power / (2. * mh * material.cp(x));
            let ym = y + step * power / (2. * mc * material.cp(y));
            let pm = g * (xm - ym);
            x -= step * pm / (mh * material.cp(xm));
            y += step * pm / (mc * material.cp(ym));
        }
        assert!(
            (a - x).abs() < 1e-7 && (b - y).abs() < 1e-7,
            "{a} vs {x}, {b} vs {y}"
        );
    }

    #[test]
    fn whole_cube_pair_with_equilibrium_near_glass_knot_matches_ode() {
        // Captured from the actual QIDI-sliced benign cube (source SHA-256
        // d33215b8f5a5afbd105e0c23e7f4591b9c9bc84844048f468e67366f2f18e72b).
        // The equilibrium is only 3.16 microkelvin above the 55 C cp knot.
        // Direct integration of dt/dq failed despite a well-conditioned ODE.
        let material = Material::new(58., 1250., 5., 2020., 1.05, 0.13, 0.19, 6.);
        let (hot, cold, mh, mc, g) = (
            59.23104707569024,
            51.572155798150305,
            1.408359049304115e-9,
            2.0235621176207117e-9,
            9.7833253558182e-6,
        );
        for dt in [0.1, 1.0, 2.0662322470060985, 10.0] {
            let q = pair_heat(&material, hot, cold, mh, mc, g, dt).unwrap();
            let a = material.temperature_of_enthalpy(material.enthalpy(hot) - q / mh);
            let b = material.temperature_of_enthalpy(material.enthalpy(cold) + q / mc);
            let (mut x, mut y) = (hot, cold);
            let step = dt / 262144.;
            for _ in 0..262144 {
                let p = g * (x - y);
                let xm = x - step * p / (2. * mh * material.cp(x));
                let ym = y + step * p / (2. * mc * material.cp(y));
                let pm = g * (xm - ym);
                x -= step * pm / (mh * material.cp(xm));
                y += step * pm / (mc * material.cp(ym));
            }
            assert!(
                (a - x).abs() < 1e-7 && (b - y).abs() < 1e-7,
                "dt={dt}: {a} vs {x}, {b} vs {y}"
            );
            assert!(a >= b - 1e-8 && a <= hot && b >= cold);
            assert!(
                (mh * material.enthalpy_change(hot, a) + mc * material.enthalpy_change(cold, b))
                    .abs()
                    < 1e-16
            );
            assert_eq!(pair_heat(&material, cold, hot, mc, mh, g, dt).unwrap(), -q);
            let q2 = pair_heat(&material, hot, cold, mh, mc, g, dt / 2.).unwrap();
            let ah = material.temperature_of_enthalpy(material.enthalpy(hot) - q2 / mh);
            let bh = material.temperature_of_enthalpy(material.enthalpy(cold) + q2 / mc);
            let tail = pair_heat(&material, ah, bh, mh, mc, g, dt / 2.).unwrap();
            assert!((q - q2 - tail).abs() / (mh.min(mc) * 1250.) < 1e-7);
        }
    }

    #[test]
    fn affine_pair_matches_temperature_ode_for_both_slopes_and_mass_orders() {
        for slope in [-5., 1e-12, 5.] {
            let material =
                Material::new(300., 1000. + 25. * slope, slope, 3000., 0., 0.18, 0.18, 6.);
            for (mh, mc) in [(1e-7, 1e-6), (1e-6, 1e-7)] {
                for dt in [0.001, 0.1, 1.] {
                    let g = 1e-4;
                    let q = pair_heat(&material, 100., 0., mh, mc, g, dt).unwrap();
                    let a = material.temperature_of_enthalpy(material.enthalpy(100.) - q / mh);
                    let b = material.temperature_of_enthalpy(material.enthalpy(0.) + q / mc);
                    let (mut x, mut y) = (100., 0.);
                    let step = dt / 131072.;
                    for _ in 0..131072 {
                        let p = g * (x - y);
                        let xm = x - step * p / (2. * mh * (1000. + slope * x));
                        let ym = y + step * p / (2. * mc * (1000. + slope * y));
                        let pm = g * (xm - ym);
                        x -= step * pm / (mh * (1000. + slope * xm));
                        y += step * pm / (mc * (1000. + slope * ym));
                    }
                    assert!(
                        (a - x).abs() < 1e-7 && (b - y).abs() < 1e-7,
                        "slope {slope}, masses {mh},{mc}, dt {dt}: {a} vs {x}, {b} vs {y}"
                    );
                }
            }
        }
    }

    #[test]
    fn tiny_affine_transfer_survives_unresolvable_hot_temperature_change() {
        let material = Material::new(300., 1250., 10., 4000., 0., 0.18, 0.18, 6.);
        let q = pair_heat(&material, 100., 0., 1., 1e-10, 1., 1e-13).unwrap();
        assert!((q / 1e-11 - 1.).abs() < 1e-6, "{q}");
    }
}
