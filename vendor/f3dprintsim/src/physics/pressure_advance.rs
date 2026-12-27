//! Planned extruder motor position, in mm of filament.
//!
//! Klipper's documented law is a symmetric tent convolution of E + K dE/dt,
//! not a causal filter of flow or of the rendered bead. Two-point Gaussian
//! quadrature is exact for each cubic (quadratic position * linear tent)
//! piece. All quadrature coordinates are local to avoid long-job cancellation.
//! https://www.klipper3d.org/Kinematics.html#pressure-advance
use crate::sim_engine::process::{Kind, TimedMove};

#[derive(Clone, Debug)]
struct Segment {
    start: f64,
    end: f64,
    position: f64,
    velocity: f64,
    acceleration: f64,
    advance: f64,
    window: f64,
}
impl Segment {
    fn nominal(&self, time: f64) -> f64 {
        let t = (time - self.start).clamp(0., self.end - self.start);
        self.position + t * (self.velocity + 0.5 * self.acceleration * t)
    }
    fn relative_position(&self, time: f64, base: f64) -> f64 {
        let t = time - self.start;
        (self.position - base)
            + t * (self.velocity + 0.5 * self.acceleration * t)
            + self.advance * (self.velocity + self.acceleration * t)
    }
}

#[derive(Clone, Debug)]
pub struct Command {
    segments: Vec<Segment>,
    pub window_s: f64,
}
impl Command {
    pub fn for_tool(moves: &[TimedMove], tool: u32, advance: f64, window_s: f64) -> Self {
        let mut segments = Vec::new();
        let mut position = 0.;
        for timed in moves {
            let m = &timed.move_data;
            let active = m.tool == Some(tool);
            let e = if active { m.e_cmd_mm } else { 0. };
            let pa = m.pressure_advance.unwrap_or(advance);
            // Klipper only applies PA to positive extrusion on XY motion.
            let eligible =
                active && e > 0. && (timed.direction[0] != 0. || timed.direction[1] != 0.);
            let window = if pa == 0. {
                0.
            } else {
                m.pressure_advance_smooth_time.unwrap_or(window_s)
            };
            let mut start = timed.started_s;
            let phases = if let Some(p) = &timed.profile {
                p.phases
                    .iter()
                    .map(|p| {
                        let ratio = if m.length_mm > 0. {
                            e / m.length_mm
                        } else {
                            0.
                        };
                        (p.seconds, p.entry_mm_s * ratio, p.exit_mm_s * ratio)
                    })
                    .collect::<Vec<_>>()
            } else if timed.duration_s > 0. {
                let v = if m.kind == Kind::Extruder {
                    e / timed.duration_s
                } else {
                    0.
                };
                vec![(timed.duration_s, v, v)]
            } else {
                Vec::new()
            };
            for (duration, v0, v1) in phases {
                if duration <= 0. {
                    continue;
                }
                segments.push(Segment {
                    start,
                    end: start + duration,
                    position,
                    velocity: v0,
                    acceleration: (v1 - v0) / duration,
                    advance: if eligible { pa } else { 0. },
                    window,
                });
                position += (v0 + v1) * 0.5 * duration;
                start += duration;
            }
        }
        Self { segments, window_s }
    }

    pub fn window_at(&self, time: f64) -> f64 {
        let i = self.segments.partition_point(|s| s.end <= time);
        self.segments
            .get(i)
            .or(self.segments.last())
            .map_or(self.window_s, |s| s.window)
    }

    pub fn nominal(&self, time: f64) -> f64 {
        let i = self.segments.partition_point(|s| s.end <= time);
        self.segments
            .get(i)
            .or(self.segments.last())
            .map_or(0., |s| s.nominal(time))
    }

    pub fn position(&self, time: f64) -> f64 {
        let h = self.window_at(time) * 0.5;
        let base = self.nominal(time);
        if h <= 0. || self.segments.is_empty() {
            return base;
        }
        let left = time - h;
        let right = time + h;
        let mut sum = 0.;
        // Constant-position continuation beyond the known motor trajectory.
        // Unknown-duration macros remain timing gaps in the prediction.
        let first = self.segments.first().unwrap();
        let last = self.segments.last().unwrap();
        if left < first.start {
            sum += integrate(left, right.min(first.start), time, h, |_| {
                first.position - base
            });
        }
        let begin = self.segments.partition_point(|s| s.end <= left);
        for s in &self.segments[begin..] {
            if s.start >= right {
                break;
            }
            sum += integrate(left.max(s.start), right.min(s.end), time, h, |t| {
                s.relative_position(t, base)
            });
        }
        if right > last.end {
            sum += integrate(left.max(last.end), right, time, h, |_| {
                last.nominal(last.end) - base
            });
        }
        base + sum / (h * h)
    }
}

fn integrate(a: f64, b: f64, centre: f64, h: f64, f: impl Fn(f64) -> f64) -> f64 {
    if b <= a {
        return 0.;
    }
    let piece = |lo: f64, hi: f64| {
        if hi <= lo {
            return 0.;
        }
        let mid = (lo + hi) * 0.5;
        let radius = (hi - lo) * 0.5;
        let d = radius / 3_f64.sqrt();
        radius
            * ((h - (mid - d - centre).abs()) * f(mid - d)
                + (h - (mid + d - centre).abs()) * f(mid + d))
    };
    piece(a, b.min(centre)) + piece(a.max(centre), b)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn burst() -> Command {
        Command {
            segments: vec![Segment {
                start: 1.,
                end: 2.,
                position: 0.,
                velocity: 2.,
                acceleration: 0.,
                advance: 0.034,
                window: 0.03,
            }],
            window_s: 0.03,
        }
    }
    #[test]
    fn symmetric_motor_lookahead_has_tails_and_preserves_net_feed() {
        let c = burst();
        let h = 0.015;
        assert!(c.position(1. - h).abs() < 1e-12);
        assert!(
            c.position(1. - h / 2.) > 0.,
            "motor must precharge before nominal extrusion"
        );
        assert!((c.position(1.) - (2. * h / 6. + 0.034)).abs() < 1e-12);
        assert!((c.position(1.5) - (1. + 0.068)).abs() < 1e-12);
        assert!((c.position(2.) - (2. - 2. * h / 6. + 0.034)).abs() < 1e-12);
        assert!((c.position(2. + h) - c.position(1. - h) - 2.).abs() < 1e-12);
        assert!(
            c.position(2. + h / 2.) > c.position(2. + h),
            "post-stop PA retraction must remain in the motor plan"
        );
    }
    #[test]
    fn cross_move_convolution_matches_independent_dense_integration() {
        let c = Command {
            segments: vec![
                Segment {
                    start: 0.,
                    end: 1.,
                    position: 0.,
                    velocity: 1.,
                    acceleration: 2.,
                    advance: 0.034,
                    window: 0.03,
                },
                Segment {
                    start: 1.,
                    end: 2.,
                    position: 2.,
                    velocity: 1.5,
                    acceleration: -1.,
                    advance: 0.034,
                    window: 0.03,
                },
                Segment {
                    start: 2.,
                    end: 2.2,
                    position: 3.,
                    velocity: -4.,
                    acceleration: 0.,
                    advance: 0.,
                    window: 0.03,
                },
            ],
            window_s: 0.03,
        };
        // Independent midpoint quadrature of the documented position law,
        // including a discontinuous PA offset at a ratio change and retraction.
        for t in [0.993, 1., 1.007, 1.993, 2., 2.007] {
            let n = 60_000;
            let h = 0.015;
            let dt = 2. * h / n as f64;
            let mut expected = 0.;
            for j in 0..n {
                let x = t - h + (j as f64 + 0.5) * dt;
                let p = if x < 1. {
                    x + x * x + 0.034 * (1. + 2. * x)
                } else if x < 2. {
                    let u = x - 1.;
                    2. + 1.5 * u - 0.5 * u * u + 0.034 * (1.5 - u)
                } else {
                    3. - 4. * (x - 2.)
                };
                expected += p * (h - (t - x).abs()) * dt / (h * h);
            }
            assert!(
                (c.position(t) - expected).abs() < 2e-8,
                "{t}: {} != {expected}",
                c.position(t)
            );
        }
    }
    #[test]
    fn splitting_identical_motion_does_not_change_smoothing() {
        let c = burst();
        let mut split = c.clone();
        split.segments[0].end = 1.5;
        let mut s = c.segments[0].clone();
        s.start = 1.5;
        s.position = 1.;
        split.segments.push(s);
        for j in 0..1000 {
            let t = 0.98 + j as f64 * 0.0011;
            assert!((c.position(t) - split.position(t)).abs() < 1e-12);
        }
    }
}
