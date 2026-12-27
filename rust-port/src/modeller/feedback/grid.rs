//! Plate-frame occupancy raster: bead capsules, even-odd section fill, square dilation and
//! 8-connected components. Cells are sampled at their centres.

pub const MODEL: u8 = 1;
pub const SUPPORT: u8 = 2;
pub const INTERFACE: u8 = 4;
pub const SECTION: u8 = 8;
pub const ANY_SUPPORT: u8 = SUPPORT | INTERFACE;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub x0: f64,
    pub y0: f64,
    pub cell: f64,
    pub nx: usize,
    pub ny: usize,
}

/// Half-open cell window `[x0,x1) x [y0,y1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Window {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}
impl Window {
    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    pub fn union(self, o: Window) -> Window {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        Window {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
    pub fn grow(self, k: usize, g: &Grid) -> Window {
        if self.is_empty() {
            return self;
        }
        Window {
            x0: self.x0.saturating_sub(k),
            y0: self.y0.saturating_sub(k),
            x1: (self.x1 + k).min(g.nx),
            y1: (self.y1 + k).min(g.ny),
        }
    }
}

impl Grid {
    pub fn cells(&self) -> usize {
        self.nx * self.ny
    }
    pub fn centre(&self, ix: usize, iy: usize) -> [f64; 2] {
        [
            self.x0 + (ix as f64 + 0.5) * self.cell,
            self.y0 + (iy as f64 + 0.5) * self.cell,
        ]
    }
    /// Cell whose centre is nearest (clamped), for locating a point.
    pub fn cell_of(&self, p: [f64; 2]) -> Option<(usize, usize)> {
        let fx = ((p[0] - self.x0) / self.cell).floor();
        let fy = ((p[1] - self.y0) / self.cell).floor();
        if fx < 0.0 || fy < 0.0 || fx >= self.nx as f64 || fy >= self.ny as f64 {
            return None;
        }
        Some((fx as usize, fy as usize))
    }
    /// Cells whose centres lie in [lo, hi] (inclusive), clamped to the grid.
    pub fn window_of(&self, lo: [f64; 2], hi: [f64; 2]) -> Window {
        let first = |v: f64, o: f64, n: usize| {
            (((v - o) / self.cell - 0.5).ceil().max(0.0) as usize).min(n)
        };
        let last = |v: f64, o: f64, n: usize| {
            let t = ((v - o) / self.cell - 0.5).floor();
            if t < 0.0 { 0 } else { ((t as usize) + 1).min(n) }
        };
        Window {
            x0: first(lo[0], self.x0, self.nx),
            y0: first(lo[1], self.y0, self.ny),
            x1: last(hi[0], self.x0, self.nx),
            y1: last(hi[1], self.y0, self.ny),
        }
    }
    pub fn at(&self, ix: usize, iy: usize) -> usize {
        iy * self.nx + ix
    }
}

fn row_interval_disc(c: [f64; 2], r: f64, y: f64) -> Option<(f64, f64)> {
    let dy = y - c[1];
    if dy.abs() > r {
        return None;
    }
    let h = (r * r - dy * dy).max(0.0).sqrt();
    Some((c[0] - h, c[0] + h))
}

/// Intersection of a horizontal line with a convex quadrilateral, as an x interval.
fn row_interval_quad(q: &[[f64; 2]; 4], y: f64) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let (ya, yb) = (a[1], b[1]);
        if (ya <= y && y <= yb) || (yb <= y && y <= ya) {
            if (yb - ya).abs() < 1e-15 {
                lo = lo.min(a[0].min(b[0]));
                hi = hi.max(a[0].max(b[0]));
            } else {
                let x = a[0] + (y - ya) / (yb - ya) * (b[0] - a[0]);
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// Set `bit` in every cell whose centre lies within `r` of segment `a`-`b`, and return the
/// touched window.
pub fn capsule(g: &Grid, mask: &mut [u8], bit: u8, a: [f64; 2], b: [f64; 2], r: f64) -> Window {
    let lo = [a[0].min(b[0]) - r, a[1].min(b[1]) - r];
    let hi = [a[0].max(b[0]) + r, a[1].max(b[1]) + r];
    let win = g.window_of(lo, hi);
    if win.is_empty() {
        return win;
    }
    let d = [b[0] - a[0], b[1] - a[1]];
    let len = d[0].hypot(d[1]);
    let quad = if len > 1e-12 {
        let n = [-d[1] / len * r, d[0] / len * r];
        Some([
            [a[0] + n[0], a[1] + n[1]],
            [b[0] + n[0], b[1] + n[1]],
            [b[0] - n[0], b[1] - n[1]],
            [a[0] - n[0], a[1] - n[1]],
        ])
    } else {
        None
    };
    for iy in win.y0..win.y1 {
        let y = g.y0 + (iy as f64 + 0.5) * g.cell;
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for iv in [
            row_interval_disc(a, r, y),
            row_interval_disc(b, r, y),
            quad.as_ref().and_then(|q| row_interval_quad(q, y)),
        ]
        .into_iter()
        .flatten()
        {
            lo = lo.min(iv.0);
            hi = hi.max(iv.1);
        }
        if lo > hi {
            continue;
        }
        let row = g.window_of([lo, y], [hi, y]);
        let base = iy * g.nx;
        for ix in row.x0..row.x1 {
            mask[base + ix] |= bit;
        }
    }
    win
}

/// Even-odd fill of closed section loops given as unordered segments.
pub fn fill_even_odd(g: &Grid, mask: &mut [u8], bit: u8, segments: &[[[f64; 2]; 2]]) -> Window {
    if segments.is_empty() {
        return Window::default();
    }
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for s in segments {
        for p in s {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
    }
    let win = g.window_of(lo, hi);
    let mut xs: Vec<f64> = Vec::new();
    // Bucket segments by first row to avoid scanning every segment per row.
    let rows = win.y1.saturating_sub(win.y0);
    let mut by_row: Vec<Vec<u32>> = vec![Vec::new(); rows];
    for (i, s) in segments.iter().enumerate() {
        let (ya, yb) = (s[0][1].min(s[1][1]), s[0][1].max(s[1][1]));
        let w = g.window_of([lo[0], ya], [lo[0], yb]);
        for iy in w.y0.max(win.y0)..w.y1.min(win.y1) {
            by_row[iy - win.y0].push(i as u32);
        }
    }
    for iy in win.y0..win.y1 {
        let y = g.y0 + (iy as f64 + 0.5) * g.cell;
        xs.clear();
        for &i in &by_row[iy - win.y0] {
            let [a, b] = segments[i as usize];
            // Half-open rule on y so shared vertices count once.
            if (a[1] <= y) != (b[1] <= y) {
                xs.push(a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
            }
        }
        xs.sort_by(|p, q| p.total_cmp(q));
        let base = iy * g.nx;
        for pair in xs.chunks_exact(2) {
            let row = g.window_of([pair[0], y], [pair[1], y]);
            for ix in row.x0..row.x1 {
                mask[base + ix] |= bit;
            }
        }
    }
    win
}

/// out[c] = 1 where any cell within Chebyshev distance k of c (inside `win`) has a bit of
/// `bits` in any of `sources`. Only cells inside `win` are written.
pub fn dilate(g: &Grid, sources: &[&[u8]], bits: u8, k: usize, win: Window, out: &mut [u8]) {
    if win.is_empty() {
        return;
    }
    let w = win.x1 - win.x0;
    let h = win.y1 - win.y0;
    // Horizontal pass into a window-local buffer, then vertical pass into `out`.
    let mut row = vec![0u8; w * h];
    for iy in win.y0..win.y1 {
        let base = iy * g.nx;
        let mut count = 0usize;
        let present = |ix: usize| -> bool { sources.iter().any(|s| s[base + ix] & bits != 0) };
        // Sliding window [ix-k, ix+k] clipped to [win.x0, win.x1).
        let mut right = win.x0;
        let mut left = win.x0;
        for ix in win.x0..win.x1 {
            let want_right = (ix + k + 1).min(win.x1);
            while right < want_right {
                if present(right) {
                    count += 1;
                }
                right += 1;
            }
            let want_left = ix.saturating_sub(k).max(win.x0);
            while left < want_left {
                if present(left) {
                    count -= 1;
                }
                left += 1;
            }
            row[(iy - win.y0) * w + (ix - win.x0)] = u8::from(count > 0);
        }
    }
    for ix in 0..w {
        let mut count = 0usize;
        let mut right = 0usize;
        let mut left = 0usize;
        for iy in 0..h {
            let want_right = (iy + k + 1).min(h);
            while right < want_right {
                count += row[right * w + ix] as usize;
                right += 1;
            }
            let want_left = iy.saturating_sub(k);
            while left < want_left {
                count -= row[left * w + ix] as usize;
                left += 1;
            }
            out[(iy + win.y0) * g.nx + ix + win.x0] = u8::from(count > 0);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Component {
    pub cells: Vec<u32>,
    pub bbox: Window,
}

/// 8-connected components of cells with `bits` set inside `win`. `labels` is scratch of
/// grid size and is left zeroed inside `win`.
pub fn components(
    g: &Grid,
    mask: &[u8],
    bits: u8,
    win: Window,
    labels: &mut [u32],
    max_cells: usize,
) -> Vec<Component> {
    let mut out = Vec::new();
    if win.is_empty() {
        return out;
    }
    let mut stack: Vec<u32> = Vec::new();
    let mut touched: Vec<u32> = Vec::new();
    for iy in win.y0..win.y1 {
        for ix in win.x0..win.x1 {
            let c = g.at(ix, iy);
            if mask[c] & bits == 0 || labels[c] != 0 {
                continue;
            }
            let id = out.len() as u32 + 1;
            labels[c] = id;
            touched.push(c as u32);
            stack.push(c as u32);
            let mut comp = Component {
                cells: Vec::new(),
                bbox: Window {
                    x0: ix,
                    y0: iy,
                    x1: ix + 1,
                    y1: iy + 1,
                },
            };
            while let Some(cur) = stack.pop() {
                let cur = cur as usize;
                if comp.cells.len() < max_cells {
                    comp.cells.push(cur as u32);
                }
                let (cx, cy) = (cur % g.nx, cur / g.nx);
                comp.bbox.x0 = comp.bbox.x0.min(cx);
                comp.bbox.y0 = comp.bbox.y0.min(cy);
                comp.bbox.x1 = comp.bbox.x1.max(cx + 1);
                comp.bbox.y1 = comp.bbox.y1.max(cy + 1);
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (nx, ny) = (cx as i64 + dx, cy as i64 + dy);
                        if nx < win.x0 as i64
                            || ny < win.y0 as i64
                            || nx >= win.x1 as i64
                            || ny >= win.y1 as i64
                        {
                            continue;
                        }
                        let n = g.at(nx as usize, ny as usize);
                        if mask[n] & bits != 0 && labels[n] == 0 {
                            labels[n] = id;
                            touched.push(n as u32);
                            stack.push(n as u32);
                        }
                    }
                }
            }
            out.push(comp);
        }
    }
    for c in touched {
        labels[c as usize] = 0;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        Grid {
            x0: 0.0,
            y0: 0.0,
            cell: 0.1,
            nx: 100,
            ny: 100,
        }
    }

    #[test]
    fn capsule_covers_width_and_nothing_beyond() {
        let g = grid();
        let mut m = vec![0u8; g.cells()];
        capsule(&g, &mut m, MODEL, [2.0, 5.0], [8.0, 5.0], 0.21);
        // Centres at y = 4.85, 4.95, 5.05, 5.15 lie within 0.21; 4.75 and 5.25 do not.
        let column: Vec<u8> = (0..100).map(|iy| m[g.at(50, iy)]).collect();
        let set: Vec<usize> = (0..100).filter(|&i| column[i] != 0).collect();
        assert_eq!(set, [48, 49, 50, 51]);
        assert_eq!(m[g.at(17, 50)], 0, "x = 1.75 is beyond the end cap");
        assert_eq!(m[g.at(18, 50)], MODEL, "x = 1.85 is inside the end cap");
    }

    #[test]
    fn even_odd_fill_keeps_holes() {
        let g = grid();
        let mut m = vec![0u8; g.cells()];
        let sq = |lo: f64, hi: f64| {
            vec![
                [[lo, lo], [hi, lo]],
                [[hi, lo], [hi, hi]],
                [[hi, hi], [lo, hi]],
                [[lo, hi], [lo, lo]],
            ]
        };
        let mut segs = sq(1.0, 9.0);
        segs.extend(sq(4.0, 6.0));
        fill_even_odd(&g, &mut m, SECTION, &segs);
        assert_eq!(m[g.at(20, 20)], SECTION);
        assert_eq!(m[g.at(50, 50)], 0, "hole stays empty");
        assert_eq!(m[g.at(5, 5)], 0);
        let filled = m.iter().filter(|v| **v != 0).count();
        assert_eq!(filled, 80 * 80 - 20 * 20);
    }

    #[test]
    fn dilation_and_components() {
        let g = grid();
        let mut m = vec![0u8; g.cells()];
        m[g.at(10, 10)] = MODEL;
        m[g.at(11, 11)] = MODEL; // diagonal neighbour: same 8-component
        m[g.at(30, 30)] = SUPPORT;
        let mut labels = vec![0u32; g.cells()];
        let all = Window {
            x0: 0,
            y0: 0,
            x1: 100,
            y1: 100,
        };
        let comps = components(&g, &m, MODEL, all, &mut labels, usize::MAX);
        assert_eq!(comps.len(), 1);
        assert_eq!(comps[0].cells.len(), 2);
        assert!(labels.iter().all(|l| *l == 0));
        let mut out = vec![0u8; g.cells()];
        dilate(&g, &[&m], SUPPORT, 2, all, &mut out);
        assert_eq!(out[g.at(32, 32)], 1);
        assert_eq!(out[g.at(33, 30)], 0);
        assert_eq!(out.iter().filter(|v| **v != 0).count(), 25);
    }
}
