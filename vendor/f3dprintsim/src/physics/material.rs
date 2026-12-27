//! Piecewise heat capacity, conductivity and specific enthalpy of print material.

#[derive(Clone, Copy, Debug)]
struct Segment {
    start_c: f64,
    cp_start: f64,
    cp_slope: f64,
    enthalpy_start: f64,
    conductivity_start: f64,
    conductivity_slope: f64,
}

#[derive(Clone, Debug)]
pub struct Material {
    pub lo_c: f64,
    pub hi_c: f64,
    knots_h: [f64; 4],
    segments: [Segment; 3],
}

impl Material {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tg_c: f64,
        cp_glass_25: f64,
        cp_glass_slope: f64,
        cp_melt_tg: f64,
        cp_melt_slope: f64,
        k_glass: f64,
        k_melt: f64,
        step_k: f64,
    ) -> Self {
        let lo = tg_c - step_k / 2.0;
        let hi = tg_c + step_k / 2.0;
        let knots = [-100.0, lo, hi, 600.0];
        let cp = [
            cp_glass_25 + cp_glass_slope * (-100.0 - 25.0),
            cp_glass_25 + cp_glass_slope * (lo - 25.0),
            cp_melt_tg + cp_melt_slope * (hi - tg_c),
            cp_melt_tg + cp_melt_slope * (600.0 - tg_c),
        ];
        let k = [k_glass, k_glass, k_melt, k_melt];
        let mut h = [0.0; 4];
        for index in 0..3 {
            h[index + 1] =
                h[index] + (knots[index + 1] - knots[index]) * (cp[index] + cp[index + 1]) / 2.0;
        }
        let segments = std::array::from_fn(|index| {
            let width = knots[index + 1] - knots[index];
            Segment {
                start_c: knots[index],
                cp_start: cp[index],
                cp_slope: (cp[index + 1] - cp[index]) / width,
                enthalpy_start: h[index],
                conductivity_start: k[index],
                conductivity_slope: (k[index + 1] - k[index]) / width,
            }
        });
        Self {
            lo_c: lo,
            hi_c: hi,
            knots_h: h,
            segments,
        }
    }

    pub fn constant(cp: f64, conductivity: f64) -> Self {
        Self::new(0.0, cp, 0.0, cp, 0.0, conductivity, conductivity, 6.0)
    }

    fn segment(&self, temp_c: f64) -> Segment {
        self.segments[if temp_c < self.lo_c {
            0
        } else if temp_c < self.hi_c {
            1
        } else {
            2
        }]
    }

    pub fn cp(&self, temp_c: f64) -> f64 {
        let s = self.segment(temp_c);
        s.cp_start + s.cp_slope * (temp_c - s.start_c)
    }

    /// Integrate cp directly so small heat changes do not subtract large H values.
    pub fn enthalpy_change(&self, from: f64, to: f64) -> f64 {
        if !from.is_finite() || !to.is_finite() {
            return f64::NAN;
        }
        if to == from {
            return 0.;
        }
        if to < from {
            return -self.enthalpy_change(to, from);
        }
        let index = if from < self.lo_c {
            0
        } else if from < self.hi_c {
            1
        } else {
            2
        };
        if index == 2 || to <= self.segments[index + 1].start_c {
            let segment = self.segments[index];
            let delta = to - from;
            return delta
                * (segment.cp_start
                    + segment.cp_slope * (from - segment.start_c)
                    + segment.cp_slope * delta / 2.);
        }
        let mut total = 0.;
        for (i, segment) in self.segments.iter().enumerate() {
            let lo = if i == 0 {
                from
            } else {
                from.max(segment.start_c)
            };
            let hi = if i == 2 {
                to
            } else {
                to.min(self.segments[i + 1].start_c)
            };
            if hi > lo {
                let delta = hi - lo;
                total += delta
                    * (segment.cp_start
                        + segment.cp_slope * (lo - segment.start_c)
                        + segment.cp_slope * delta / 2.);
            }
        }
        total
    }

    pub fn minimum_cp_between(&self, first: f64, second: f64) -> f64 {
        let low = first.min(second);
        let high = first.max(second);
        let mut minimum = self.cp(low).min(self.cp(high));
        for knot in [self.lo_c, self.hi_c] {
            if low < knot && knot < high {
                minimum = minimum.min(self.cp(knot));
            }
        }
        minimum
    }

    pub fn maximum_cp_between(&self, first: f64, second: f64) -> f64 {
        let low = first.min(second);
        let high = first.max(second);
        let mut maximum = self.cp(low).max(self.cp(high));
        for knot in [self.lo_c, self.hi_c] {
            if low < knot && knot < high {
                maximum = maximum.max(self.cp(knot));
            }
        }
        maximum
    }

    /// Slope of cp when no material knot lies inside the interval.
    pub fn cp_slope_between(&self, first: f64, second: f64) -> Option<f64> {
        let (low, high) = (first.min(second), first.max(second));
        if [self.lo_c, self.hi_c].iter().any(|&k| low < k && k < high) {
            return None;
        }
        Some(self.segment(low).cp_slope)
    }

    /// A constant heat capacity across the entire interval, including every knot.
    pub fn constant_cp_between(&self, first: f64, second: f64) -> Option<f64> {
        let (low, high) = (first.min(second), first.max(second));
        let cp = self.cp(low);
        for (i, segment) in self.segments.iter().enumerate() {
            let start = if i == 0 {
                f64::NEG_INFINITY
            } else {
                segment.start_c
            };
            let end = if i == 2 {
                f64::INFINITY
            } else {
                self.segments[i + 1].start_c
            };
            if start < high && end > low && (segment.cp_slope != 0.0 || segment.cp_start != cp) {
                return None;
            }
        }
        Some(cp)
    }

    pub fn conductivity(&self, temp_c: f64) -> f64 {
        let s = self.segment(temp_c);
        s.conductivity_start + s.conductivity_slope * (temp_c - s.start_c)
    }

    /// Kirchhoff conductivity potential difference, in W/m. Integrating each
    /// affine segment directly preserves small temperature differences and
    /// includes every conductivity knot without freezing a face coefficient.
    pub fn conductivity_integral(&self, from: f64, to: f64) -> f64 {
        if !from.is_finite() || !to.is_finite() {
            return f64::NAN;
        }
        if from == to {
            return 0.0;
        }
        if to < from {
            return -self.conductivity_integral(to, from);
        }
        let mut total = 0.0;
        for (i, segment) in self.segments.iter().enumerate() {
            let lo = if i == 0 {
                from
            } else {
                from.max(segment.start_c)
            };
            let hi = if i == 2 {
                to
            } else {
                to.min(self.segments[i + 1].start_c)
            };
            if hi > lo {
                let delta = hi - lo;
                total += delta
                    * (segment.conductivity_start
                        + segment.conductivity_slope * (lo - segment.start_c)
                        + 0.5 * segment.conductivity_slope * delta);
            }
        }
        total
    }

    pub fn props(&self, temp_c: f64) -> (f64, f64) {
        (self.cp(temp_c), self.conductivity(temp_c))
    }

    pub fn enthalpy(&self, temp_c: f64) -> f64 {
        let s = self.segment(temp_c);
        let delta = temp_c - s.start_c;
        s.enthalpy_start + s.cp_start * delta + s.cp_slope * delta * delta / 2.0
    }

    pub fn temperature_of_enthalpy(&self, enthalpy: f64) -> f64 {
        let s = self.segments[if enthalpy < self.knots_h[1] {
            0
        } else if enthalpy < self.knots_h[2] {
            1
        } else {
            2
        }];
        let delta = enthalpy - s.enthalpy_start;
        if s.cp_slope == 0.0 {
            return s.start_c + delta / s.cp_start;
        }
        // Rationalize the quadratic root: subtracting two almost equal heat
        // capacities loses small temperature changes when the slope is tiny.
        s.start_c
            + 2.0 * delta
                / (s.cp_start
                    + (s.cp_start * s.cp_start + 2.0 * s.cp_slope * delta)
                        .max(0.0)
                        .sqrt())
    }
}
