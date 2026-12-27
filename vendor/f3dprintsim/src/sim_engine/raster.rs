//! Sparse pixel footprints for contact queries between deposited layers.

use std::collections::HashMap;

/// Fractions at which a line crosses the footprint grid. Queries inside each
/// resulting open interval visit a constant pixel, including for negative XY.
pub fn grid_crossings(start: [f64; 2], end: [f64; 2], pixel_mm: f64, out: &mut Vec<f64>) {
    for axis in 0..2 {
        let delta = end[axis] - start[axis];
        if delta.abs() < 1e-12 {
            continue;
        }
        let lo = (start[axis].min(end[axis]) / pixel_mm).floor() as i64 + 1;
        let hi = (start[axis].max(end[axis]) / pixel_mm).ceil() as i64;
        for cell in lo..hi {
            let t = (cell as f64 * pixel_mm - start[axis]) / delta;
            if t > 0.0 && t < 1.0 {
                out.push(t);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Raster {
    pub z_mm: f64,
    pub pixel_mm: f64,
    pixels: HashMap<(i32, i32), i32>,
}

impl Raster {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        m.map(&self.pixels)?;
        Ok(())
    }

    pub fn new(z_mm: f64, pixel_mm: f64) -> Self {
        Self {
            z_mm,
            pixel_mm,
            pixels: HashMap::new(),
        }
    }

    pub fn get(&self, x_mm: f64, y_mm: f64) -> i32 {
        let x = (x_mm / self.pixel_mm).floor() as i32;
        let y = (y_mm / self.pixel_mm).floor() as i32;
        self.pixels.get(&(x, y)).copied().unwrap_or(-1)
    }

    pub fn paint(&mut self, start: [f64; 2], end: [f64; 2], half_width_mm: f64, index: i32) {
        let lo_x = (start[0].min(end[0]) - half_width_mm)
            .div_euclid(self.pixel_mm)
            .floor() as i32;
        let hi_x = (start[0].max(end[0]) + half_width_mm)
            .div_euclid(self.pixel_mm)
            .floor() as i32;
        let lo_y = (start[1].min(end[1]) - half_width_mm)
            .div_euclid(self.pixel_mm)
            .floor() as i32;
        let hi_y = (start[1].max(end[1]) + half_width_mm)
            .div_euclid(self.pixel_mm)
            .floor() as i32;
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let length2 = dx * dx + dy * dy;
        let limit = half_width_mm * half_width_mm;
        for iy in lo_y..=hi_y {
            let cy = (iy as f64 + 0.5) * self.pixel_mm;
            for ix in lo_x..=hi_x {
                let cx = (ix as f64 + 0.5) * self.pixel_mm;
                let (ex, ey) = if length2 > 0.0 {
                    let t =
                        (((cx - start[0]) * dx + (cy - start[1]) * dy) / length2).clamp(0.0, 1.0);
                    (start[0] + t * dx - cx, start[1] + t * dy - cy)
                } else {
                    (start[0] - cx, start[1] - cy)
                };
                if ex * ex + ey * ey <= limit {
                    self.pixels.insert((ix, iy), index);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Raster, grid_crossings};

    #[test]
    fn crossings_resolve_negative_diagonal_and_reverse_paths() {
        let a = [-0.35, -0.25];
        let b = [0.25, 0.35];
        let mut forward = vec![0.0, 1.0];
        let mut backward = vec![0.0, 1.0];
        grid_crossings(a, b, 0.1, &mut forward);
        grid_crossings(b, a, 0.1, &mut backward);
        backward.iter_mut().for_each(|t| *t = 1.0 - *t);
        forward.sort_by(f64::total_cmp);
        backward.sort_by(f64::total_cmp);
        assert_eq!(forward.len(), backward.len());
        for (a, b) in forward.iter().zip(backward) {
            assert!((a - b).abs() < 1e-12);
        }
        for interval in forward.windows(2).filter(|w| w[1] - w[0] > 1e-10) {
            for axis in 0..2 {
                let cells = [0.01, 0.5, 0.99].map(|f| {
                    ((a[axis]
                        + (b[axis] - a[axis]) * (interval[0] + f * (interval[1] - interval[0])))
                        / 0.1)
                        .floor() as i32
                });
                assert_eq!(cells[0], cells[1]);
                assert_eq!(cells[1], cells[2]);
            }
        }
    }

    #[test]
    fn painted_capsule_covers_center_and_ends_in_positive_and_negative_tiles() {
        let mut raster = Raster::new(0.2, 0.1);
        raster.paint([-1.0, -0.5], [1.0, -0.5], 0.21, 7);
        assert_eq!(raster.get(0.0, -0.5), 7);
        assert_eq!(raster.get(-1.0, -0.5), 7);
        assert_eq!(raster.get(1.0, -0.5), 7);
        assert_eq!(raster.get(0.0, 0.0), -1);
    }
}
