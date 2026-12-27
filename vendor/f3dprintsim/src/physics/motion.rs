//! Trapezoidal move timing, Klipper shaper impulses and damped nozzle offset.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct Phase {
    pub seconds: f64,
    pub entry_mm_s: f64,
    pub exit_mm_s: f64,
    pub distance_mm: f64,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub length_mm: f64,
    pub phases: Vec<Phase>,
    pub duration_s: f64,
}

impl Profile {
    /// A trapezoid (or triangle) whose two ends are mutually reachable within `length_mm`
    /// at `accel`. An end the other end cannot reach is lowered, never raised: the buffered
    /// planner (`sim_engine::process::TimedStepper`, two-pass look-ahead) already limits the
    /// entry of a move that is too short to decelerate, so this guard only catches
    /// inconsistent direct calls. The pre-I9(a) constructor raised the exit instead
    /// (`Profile::one_pass_legacy`), which let every move of a short decelerating chain leave
    /// faster than it could brake (DIAGNOSIS §2.5 D4).
    pub fn new(length_mm: f64, entry: f64, cruise: f64, exit: f64, accel: f64) -> Self {
        let mut entry = entry.min(cruise).max(0.0);
        let mut exit = exit.min(cruise).max(0.0);
        if length_mm <= 0.0 {
            return Self {
                length_mm,
                phases: Vec::new(),
                duration_s: 0.0,
            };
        }
        // Speed² exchangeable for distance over the whole move: v1² − v0² = 2·a·L.
        let reach_v2 = 2.0 * accel * length_mm;
        if exit * exit > entry * entry + reach_v2 {
            exit = (entry * entry + reach_v2).sqrt();
        } else if entry * entry > exit * exit + reach_v2 {
            entry = (exit * exit + reach_v2).sqrt();
        }
        let mut accel_distance = (cruise * cruise - entry * entry) / (2.0 * accel);
        let mut decel_distance = (cruise * cruise - exit * exit) / (2.0 * accel);
        let (peak, cruise_distance) = if accel_distance + decel_distance <= length_mm {
            (cruise, length_mm - accel_distance - decel_distance)
        } else {
            // Triangle. Both ends are reachable from each other, so this peak is at least
            // max(entry, exit) and the two ramps are non-negative and sum to the length.
            let peak_v2 = (reach_v2 + entry * entry + exit * exit) / 2.0;
            accel_distance = ((peak_v2 - entry * entry) / (2.0 * accel)).clamp(0.0, length_mm);
            decel_distance = length_mm - accel_distance;
            (peak_v2.sqrt(), 0.0)
        };
        Self::from_ramps(
            length_mm,
            cruise,
            [
                (accel_distance, entry, peak),
                (cruise_distance, peak, peak),
                (decel_distance, peak, exit),
            ],
        )
    }

    /// The pre-I9(a) arithmetic, kept bit-for-bit: when a move is too short to reach `exit`
    /// from `entry`, the exit is *raised* to whatever the move can brake to. Used only by
    /// `sim_engine::process::Lookahead::OnePassLegacy`, retained for one release after I9(a)
    /// so I9(c)'s layer-time threshold can be compared under both models; delete with it.
    pub fn one_pass_legacy(length_mm: f64, entry: f64, cruise: f64, exit: f64, accel: f64) -> Self {
        let entry = entry.min(cruise);
        let mut exit = exit.min(cruise);
        if length_mm <= 0.0 {
            return Self {
                length_mm,
                phases: Vec::new(),
                duration_s: 0.0,
            };
        }
        let mut accel_distance = (cruise * cruise - entry * entry) / (2.0 * accel);
        let mut decel_distance = (cruise * cruise - exit * exit) / (2.0 * accel);
        let (peak, cruise_distance) = if accel_distance + decel_distance <= length_mm {
            (cruise, length_mm - accel_distance - decel_distance)
        } else {
            let peak = ((2.0 * accel * length_mm + entry * entry + exit * exit) / 2.0)
                .max(entry.max(exit).powi(2))
                .sqrt();
            accel_distance = ((peak * peak - entry * entry) / (2.0 * accel)).max(0.0);
            decel_distance = (length_mm - accel_distance).max(0.0);
            exit = (peak * peak - 2.0 * accel * decel_distance).max(0.0).sqrt();
            (peak, 0.0)
        };
        Self::from_ramps(
            length_mm,
            cruise,
            [
                (accel_distance, entry, peak),
                (cruise_distance, peak, peak),
                (decel_distance, peak, exit),
            ],
        )
    }

    fn from_ramps(length_mm: f64, cruise: f64, ramps: [(f64, f64, f64); 3]) -> Self {
        let mut phases = Vec::new();
        for (distance, v0, v1) in ramps {
            if distance > 1e-12 {
                let mean = (v0 + v1) / 2.0;
                if mean > 1e-12 {
                    phases.push(Phase {
                        seconds: distance / mean,
                        entry_mm_s: v0,
                        exit_mm_s: v1,
                        distance_mm: distance,
                    });
                }
            }
        }
        if phases.is_empty() {
            phases.push(Phase {
                seconds: length_mm / cruise.max(1e-3),
                entry_mm_s: cruise,
                exit_mm_s: cruise,
                distance_mm: length_mm,
            });
        }
        let duration_s = phases.iter().map(|phase| phase.seconds).sum();
        Self {
            length_mm,
            phases,
            duration_s,
        }
    }

    pub fn position(&self, mut seconds: f64) -> f64 {
        let mut distance = 0.0;
        for phase in &self.phases {
            if seconds <= phase.seconds {
                return distance
                    + phase.entry_mm_s * seconds
                    + (phase.exit_mm_s - phase.entry_mm_s) / phase.seconds * seconds * seconds
                        / 2.0;
            }
            seconds -= phase.seconds;
            distance += phase.distance_mm;
        }
        self.length_mm
    }

    pub fn time_at(&self, mut distance: f64) -> f64 {
        let mut seconds = 0.0;
        for phase in &self.phases {
            if distance <= phase.distance_mm {
                let accel = (phase.exit_mm_s - phase.entry_mm_s) / phase.seconds;
                if accel.abs() < 1e-9 {
                    return seconds + distance / phase.entry_mm_s;
                }
                let discriminant =
                    (phase.entry_mm_s * phase.entry_mm_s + 2.0 * accel * distance).max(0.0);
                return seconds + (discriminant.sqrt() - phase.entry_mm_s) / accel;
            }
            distance -= phase.distance_mm;
            seconds += phase.seconds;
        }
        self.duration_s
    }

    pub fn steps(&self) -> Vec<(f64, f64)> {
        let mut out = Vec::new();
        let mut seconds = 0.0;
        let mut previous_accel = 0.0;
        for phase in &self.phases {
            let accel = (phase.exit_mm_s - phase.entry_mm_s) / phase.seconds;
            if (accel - previous_accel).abs() > 1e-9 {
                out.push((seconds, accel - previous_accel));
                previous_accel = accel;
            }
            seconds += phase.seconds;
        }
        if previous_accel.abs() > 1e-9 {
            out.push((seconds, -previous_accel));
        }
        out
    }
}

#[derive(Clone, Debug)]
pub struct ScaledProfile {
    pub original: Profile,
    pub scale: f64,
}
impl ScaledProfile {
    pub fn new(original: Profile, scale: f64) -> Self {
        Self {
            original,
            scale: scale.max(1e-9),
        }
    }
    pub fn duration_s(&self) -> f64 {
        self.original.duration_s * self.scale
    }
    pub fn phases(&self) -> Vec<Phase> {
        self.original
            .phases
            .iter()
            .map(|phase| Phase {
                seconds: phase.seconds * self.scale,
                entry_mm_s: phase.entry_mm_s / self.scale,
                exit_mm_s: phase.exit_mm_s / self.scale,
                distance_mm: phase.distance_mm,
            })
            .collect()
    }
    pub fn position(&self, seconds: f64) -> f64 {
        self.original.position(seconds / self.scale)
    }
    pub fn time_at(&self, distance: f64) -> f64 {
        self.original.time_at(distance) * self.scale
    }
    pub fn steps(&self) -> Vec<(f64, f64)> {
        self.original
            .steps()
            .into_iter()
            .map(|(t, a)| (t * self.scale, a / self.scale.powi(2)))
            .collect()
    }
}

pub fn shaper(
    kind: Option<&str>,
    frequency_hz: f64,
    damping: f64,
) -> Result<Vec<(f64, f64)>, String> {
    if kind.is_none_or(|value| value == "none") {
        return Ok(vec![(1.0, 0.0)]);
    }
    let decay_factor = (1.0 - damping * damping).sqrt();
    let period = 1.0 / (frequency_hz * decay_factor);
    let (amplitudes, times) = match kind.unwrap() {
        "zv" => {
            let k = (-damping * PI / decay_factor).exp();
            (vec![1.0, k], vec![0.0, 0.5 * period])
        }
        "mzv" => {
            let k = (-0.75 * damping * PI / decay_factor).exp();
            let a1 = 1.0 - 1.0 / 2.0_f64.sqrt();
            (
                vec![a1, (2.0_f64.sqrt() - 1.0) * k, a1 * k * k],
                vec![0.0, 0.375 * period, 0.75 * period],
            )
        }
        "zvd" => {
            let k = (-damping * PI / decay_factor).exp();
            (vec![1.0, 2.0 * k, k * k], vec![0.0, 0.5 * period, period])
        }
        "ei" => {
            let tolerance: f64 = 0.05;
            let k = (-damping * PI / decay_factor).exp();
            let a1 = 0.25 * (1.0 + tolerance);
            (
                vec![a1, 0.5 * (1.0 - tolerance) * k, a1 * k * k],
                vec![0.0, 0.5 * period, period],
            )
        }
        "3hump_ei" => {
            let tolerance: f64 = 0.05;
            let k = (-damping * PI / decay_factor).exp();
            let a1 = 0.0625
                * (1.0 + 3.0 * tolerance + 2.0 * (2.0 * (tolerance + 1.0) * tolerance).sqrt());
            let a2 = 0.25 * (1.0 - tolerance) * k;
            let a3 = (0.5 * (1.0 + tolerance) - 2.0 * a1) * k * k;
            (
                vec![a1, a2, a3, a2 * k * k, a1 * k.powi(4)],
                vec![0.0, 0.5 * period, period, 1.5 * period, 2.0 * period],
            )
        }
        value => {
            return Err(format!(
                "unknown input shaper {value:?}; use zv, mzv, zvd, ei, 3hump_ei or none"
            ));
        }
    };
    let total: f64 = amplitudes.iter().sum();
    Ok(amplitudes
        .into_iter()
        .zip(times)
        .map(|(a, t)| (a / total, t))
        .collect())
}

pub fn residual_vibration(impulses: &[(f64, f64)], frequency_hz: f64, damping: f64) -> f64 {
    let omega = 2.0 * PI * frequency_hz;
    let damped = omega * (1.0 - damping * damping).sqrt();
    let end = impulses.last().map_or(0.0, |pulse| pulse.1);
    let c: f64 = impulses
        .iter()
        .map(|&(a, t)| a * (-damping * omega * (end - t)).exp() * (damped * t).cos())
        .sum();
    let s: f64 = impulses
        .iter()
        .map(|&(a, t)| a * (-damping * omega * (end - t)).exp() * (damped * t).sin())
        .sum();
    c.hypot(s)
}

#[derive(Clone, Debug)]
pub struct Ringing {
    omega: [f64; 2],
    damped: [f64; 2],
    damping: f64,
    pulses: [Vec<(f64, f64)>; 2],
    horizon_s: f64,
    steps: [Vec<(f64, f64)>; 2],
    settled: [f64; 2],
}
impl Ringing {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        for v in self.pulses.iter().chain(&self.steps) {
            m.vec(v)?;
        }
        Ok(())
    }

    pub fn new(
        frequencies_hz: [f64; 2],
        damping: f64,
        shaper_kinds: [Option<&str>; 2],
        shaper_frequencies_hz: [f64; 2],
        shaper_damping: f64,
        horizon_s: Option<f64>,
    ) -> Result<Self, String> {
        let omega = frequencies_hz.map(|f| 2.0 * PI * f);
        let damped = omega.map(|w| w * (1.0 - damping * damping).sqrt());
        let mut pulses = [Vec::new(), Vec::new()];
        for axis in 0..2 {
            let raw = shaper(
                shaper_kinds[axis],
                shaper_frequencies_hz[axis],
                shaper_damping,
            )?;
            let centre: f64 = raw.iter().map(|&(a, t)| a * t).sum();
            pulses[axis] = raw.into_iter().map(|(a, t)| (a, t - centre)).collect();
        }
        Ok(Self {
            omega,
            damped,
            damping,
            pulses,
            horizon_s: horizon_s.unwrap_or_else(|| 5.0 / (damping * omega[0].min(omega[1]))),
            steps: [Vec::new(), Vec::new()],
            settled: [0.0, 0.0],
        })
    }
    pub fn add_move(&mut self, start_s: f64, profile: &Profile, direction: [f64; 2]) {
        for (axis, &component) in direction.iter().enumerate() {
            if component.abs() < 1e-9 {
                continue;
            }
            for (offset, delta) in profile.steps() {
                self.steps[axis].push((start_s + offset, delta * component));
            }
        }
    }
    pub fn prune(&mut self, now_s: f64) {
        for axis in 0..2 {
            let lead = self.pulses[axis]
                .iter()
                .map(|pulse| pulse.1)
                .fold(f64::NEG_INFINITY, f64::max);
            let cut = self.steps[axis]
                .iter()
                .take_while(|(time, _)| *time < now_s - self.horizon_s - lead)
                .count();
            for &(_, delta) in &self.steps[axis][..cut] {
                self.settled[axis] += -delta / self.omega[axis].powi(2)
                    + delta
                        * self.pulses[axis]
                            .iter()
                            .map(|&(a, t)| a * t * t)
                            .sum::<f64>()
                        / 2.0;
            }
            self.steps[axis].drain(..cut);
        }
    }
    pub fn offset(&self, seconds: f64) -> [f64; 2] {
        let mut result = self.settled;
        for (axis, total) in result.iter_mut().enumerate() {
            let omega = self.omega[axis];
            let damped = self.damped[axis];
            for &(start, delta) in &self.steps[axis] {
                let age = seconds - start;
                let mut smooth = -age.max(0.0).powi(2) / 2.0;
                for &(amplitude, delay) in &self.pulses[axis] {
                    let u = age - delay;
                    if u <= 0.0 {
                        continue;
                    }
                    smooth += amplitude * u * u / 2.0;
                    let decay = (-self.damping * omega * u).exp();
                    *total -= amplitude * delta / omega.powi(2)
                        * (1.0
                            - decay
                                * ((damped * u).cos()
                                    + self.damping * omega / damped * (damped * u).sin()));
                }
                *total += delta * smooth;
            }
        }
        result
    }
}
