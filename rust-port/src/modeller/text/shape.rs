//! Planar text footprints: exact polygon union, area, and morphological stroke and gap widths.
//!
//! Coordinates are millimetres in the text plane, held as Clipper2 integer paths at
//! `SCALE` units per millimetre (1 nm). The footprint is the NonZero union of every glyph
//! contour; Clipper returns outer boundaries counter-clockwise and holes clockwise.
//!
//! Stroke and gap widths are measured by morphological opening and closing with a disk:
//! the opening of G by a disk of diameter d removes every part of G narrower than d, and the
//! closing fills every channel of the complement narrower than d. Both are monotone in d
//! (granulometry), so the largest d whose removed (or filled) area stays within a declared
//! fraction of the footprint area is found by bisection. The fraction admits the small corner
//! losses every disk opening makes at stroke ends ((1 - pi/4) r^2 per right-angle corner).
use clipper2_rust::{
    EndType, FillRule, JoinType, Path64, Paths64, Point64, area_paths, inflate_paths_64,
    union_subjects_64,
};

/// Integer units per millimetre.
pub const SCALE: f64 = 1.0e6;

#[derive(Debug, Clone)]
pub struct Footprint {
    pub paths: Paths64,
}

fn to_i(v: f64) -> i64 {
    (v * SCALE).round() as i64
}

pub fn to_path(contour: &[[f64; 2]]) -> Path64 {
    contour.iter().map(|p| Point64::new(to_i(p[0]), to_i(p[1]))).collect()
}

pub fn mm(p: &Point64) -> [f64; 2] {
    [p.x as f64 / SCALE, p.y as f64 / SCALE]
}

impl Footprint {
    /// NonZero union of closed contours (millimetres).
    pub fn union(contours: &[Vec<[f64; 2]>]) -> Self {
        let paths: Paths64 = contours.iter().filter(|c| c.len() >= 3).map(|c| to_path(c)).collect();
        Self {
            paths: union_subjects_64(&paths, FillRule::NonZero),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn area_mm2(&self) -> f64 {
        area_paths(&self.paths) / (SCALE * SCALE)
    }

    pub fn vertex_count(&self) -> usize {
        self.paths.iter().map(Vec::len).sum()
    }

    /// [min, max] of every vertex, millimetres.
    pub fn bounds(&self) -> Option<[[f64; 2]; 2]> {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in self.paths.iter().flatten() {
            let q = mm(p);
            for k in 0..2 {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
            }
        }
        lo[0].is_finite().then_some([lo, hi])
    }

    /// Round-joined offset by `delta_mm` (negative erodes).
    pub fn offset(&self, delta_mm: f64, arc_tolerance_mm: f64) -> Self {
        Self {
            paths: inflate_paths_64(
                &self.paths,
                delta_mm * SCALE,
                JoinType::Round,
                EndType::Polygon,
                2.0,
                arc_tolerance_mm * SCALE,
            ),
        }
    }

    /// Area removed by opening with a disk of diameter `d`.
    pub fn opening_loss_mm2(&self, d: f64, arc: f64) -> f64 {
        if d <= 0.0 {
            return 0.0;
        }
        let opened = self.offset(-d / 2.0, arc).offset(d / 2.0, arc);
        (self.area_mm2() - opened.area_mm2()).max(0.0)
    }

    /// Area added by closing with a disk of diameter `d`.
    pub fn closing_gain_mm2(&self, d: f64, arc: f64) -> f64 {
        if d <= 0.0 {
            return 0.0;
        }
        let closed = self.offset(d / 2.0, arc).offset(-d / 2.0, arc);
        (closed.area_mm2() - self.area_mm2()).max(0.0)
    }

    /// Largest disk diameter in [0, hi] whose opening (stroke) or closing (gap) changes at most
    /// `fraction` of the footprint area, to within `resolution` mm. Returns (width, saturated)
    /// where saturated means even `hi` stays within the fraction.
    pub fn measured_width(&self, gap: bool, fraction: f64, hi: f64, resolution: f64, arc: f64) -> (f64, bool) {
        let area = self.area_mm2();
        let changed = |d: f64| {
            if gap {
                self.closing_gain_mm2(d, arc)
            } else {
                self.opening_loss_mm2(d, arc)
            }
        };
        let limit = fraction * area;
        if changed(hi) <= limit {
            return (hi, true);
        }
        let (mut lo, mut up) = (0.0, hi);
        while up - lo > resolution {
            let mid = 0.5 * (lo + up);
            if changed(mid) <= limit {
                lo = mid;
            } else {
                up = mid;
            }
        }
        (lo, false)
    }

    /// Nonzero winding containment of a point (millimetres).
    pub fn contains(&self, p: [f64; 2]) -> bool {
        let (x, y) = (p[0] * SCALE, p[1] * SCALE);
        let mut winding = 0i32;
        for path in &self.paths {
            let n = path.len();
            for i in 0..n {
                let (a, b) = (&path[i], &path[(i + 1) % n]);
                let (ax, ay, bx, by) = (a.x as f64, a.y as f64, b.x as f64, b.y as f64);
                if ay <= y {
                    if by > y && (bx - ax) * (y - ay) - (x - ax) * (by - ay) > 0.0 {
                        winding += 1;
                    }
                } else if by <= y && (bx - ax) * (y - ay) - (x - ax) * (by - ay) < 0.0 {
                    winding -= 1;
                }
            }
        }
        winding != 0
    }

    /// Closed polylines in millimetres (orientation as Clipper returns them).
    pub fn contours_mm(&self) -> Vec<Vec<[f64; 2]>> {
        self.paths.iter().map(|p| p.iter().map(mm).collect()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    #[test]
    fn union_area_and_holes_are_exact() {
        // A 10 x 10 square with a 4 x 4 clockwise hole (TrueType-style nesting).
        let outer = rect(0.0, 0.0, 10.0, 10.0);
        let mut hole = rect(3.0, 3.0, 7.0, 7.0);
        hole.reverse();
        let f = Footprint::union(&[outer.clone(), hole]);
        assert!((f.area_mm2() - 84.0).abs() < 1e-9, "{}", f.area_mm2());
        assert!(f.contains([1.0, 1.0]));
        assert!(!f.contains([5.0, 5.0]));
        assert!(!f.contains([11.0, 5.0]));
        // Overlapping glyphs are counted once.
        let g = Footprint::union(&[outer.clone(), rect(5.0, 0.0, 15.0, 10.0)]);
        assert!((g.area_mm2() - 150.0).abs() < 1e-9, "{}", g.area_mm2());
    }

    #[test]
    fn stroke_width_of_a_bar_is_its_width() {
        // A 0.5 mm wide, 20 mm long bar: its opening keeps it up to d = 0.5 (minus corners).
        let f = Footprint::union(&[rect(0.0, 0.0, 20.0, 0.5)]);
        let (w, saturated) = f.measured_width(false, 0.05, 5.0, 1e-4, 1e-4);
        assert!(!saturated);
        assert!((w - 0.5).abs() < 0.01, "{w}");
        // Planted contrast: a 0.3 mm bar measures 0.3 mm.
        let thin = Footprint::union(&[rect(0.0, 0.0, 20.0, 0.3)]);
        let (w, _) = thin.measured_width(false, 0.05, 5.0, 1e-4, 1e-4);
        assert!((w - 0.3).abs() < 0.01, "{w}");
    }

    #[test]
    fn gap_width_between_two_bars_is_the_gap() {
        let f = Footprint::union(&[rect(0.0, 0.0, 20.0, 2.0), rect(0.0, 2.35, 20.0, 4.35)]);
        let (g, _) = f.measured_width(true, 0.05, 5.0, 1e-4, 1e-4);
        assert!((g - 0.35).abs() < 0.01, "{g}");
    }
}
