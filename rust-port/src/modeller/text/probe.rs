//! Native surface probe for attached text: rays along -n through the text footprint.
//!
//! The text frame is orthonormal and right-handed: `u` reads along the line, `v` is up the
//! letters and `n = u x v` points out of the surface toward the viewer. Every face of the
//! target mesh whose frame bounds overlap the probed box is projected onto (u, v) once and
//! bucketed in a uniform grid. A query at (u, v) returns every crossing of the line
//! {(u, v, t)} with the surface: its height t along n and whether the surface faces +n there
//! (entering the solid when travelling along -n).
use super::super::mesh::{Mesh, ModelError, ModelResult};
use super::super::operations::Work;

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Frame {
    pub origin: [f64; 3],
    pub u: [f64; 3],
    pub v: [f64; 3],
    pub n: [f64; 3],
}

pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

impl Frame {
    /// Frame from an anchor, an outward surface normal and an up hint (projected off n).
    pub fn new(origin: [f64; 3], normal: [f64; 3], up: [f64; 3]) -> Result<Self, String> {
        let ln = norm(normal);
        if !(ln.is_finite() && ln > 0.0) {
            return Err("normal must be a finite nonzero vector".into());
        }
        let n = normal.map(|c| c / ln);
        let along = dot(up, n);
        let v = [up[0] - along * n[0], up[1] - along * n[1], up[2] - along * n[2]];
        let lv = norm(v);
        let lu = norm(up);
        if !(lu.is_finite() && lu > 0.0 && lv > 1e-6 * lu) {
            return Err("up must be a finite vector that is not parallel to the normal".into());
        }
        let v = v.map(|c| c / lv);
        let u = cross(v, n);
        Ok(Self { origin, u, v, n })
    }

    pub fn to_frame(&self, p: [f64; 3]) -> [f64; 3] {
        let d = [p[0] - self.origin[0], p[1] - self.origin[1], p[2] - self.origin[2]];
        [dot(d, self.u), dot(d, self.v), dot(d, self.n)]
    }

    pub fn to_world(&self, q: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|k| self.origin[k] + q[0] * self.u[k] + q[1] * self.v[k] + q[2] * self.n[k])
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Crossing {
    pub t: f64,
    /// The surface faces +n here (the solid lies on the -n side).
    pub entering: bool,
    pub face: u32,
}

pub struct Probe {
    lo: [f64; 2],
    cell: f64,
    nx: usize,
    ny: usize,
    cells: Vec<Vec<u32>>,
    /// Frame coordinates of the corners of each bucketed face.
    corners: Vec<[[f64; 3]; 3]>,
    faces: Vec<u32>,
}

const ENTRY_BYTES: u64 = 4 + 72 + 4;

impl Probe {
    /// Bucket every face whose frame bounds overlap [lo, hi] x [t_lo, t_hi].
    pub fn build(
        mesh: &Mesh,
        frame: &Frame,
        lo: [f64; 2],
        hi: [f64; 2],
        t_range: [f64; 2],
        cell: f64,
        work: &mut Work,
    ) -> ModelResult<Self> {
        let nx = (((hi[0] - lo[0]) / cell).ceil() as usize).max(1);
        let ny = (((hi[1] - lo[1]) / cell).ceil() as usize).max(1);
        if nx.saturating_mul(ny) > 16_000_000 {
            return Err(ModelError::new(
                "edit_text_probe_too_large",
                format!("The probe grid would need {nx} x {ny} cells; place smaller text"),
                2,
            ));
        }
        work.admit((nx * ny) as u64 * 24)?;
        let mut probe = Self {
            lo,
            cell,
            nx,
            ny,
            cells: vec![Vec::new(); nx * ny],
            corners: Vec::new(),
            faces: Vec::new(),
        };
        for (f, row) in mesh.triangles.iter().enumerate() {
            if f % 4096 == 0 {
                work.step(4096)?;
            }
            let q = row.map(|i| frame.to_frame(mesh.positions[i as usize]));
            let (mut a, mut b) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
            for p in &q {
                for k in 0..3 {
                    a[k] = a[k].min(p[k]);
                    b[k] = b[k].max(p[k]);
                }
            }
            if b[0] < lo[0] || a[0] > hi[0] || b[1] < lo[1] || a[1] > hi[1] || b[2] < t_range[0] || a[2] > t_range[1] {
                continue;
            }
            let index = probe.faces.len() as u32;
            work.admit(ENTRY_BYTES)?;
            probe.faces.push(f as u32);
            probe.corners.push(q);
            let i0 = probe.ix(a[0]);
            let i1 = probe.ix(b[0]);
            let j0 = probe.iy(a[1]);
            let j1 = probe.iy(b[1]);
            for j in j0..=j1 {
                for i in i0..=i1 {
                    work.admit(4)?;
                    probe.cells[j * nx + i].push(index);
                }
            }
        }
        Ok(probe)
    }

    fn ix(&self, x: f64) -> usize {
        (((x - self.lo[0]) / self.cell).floor().max(0.0) as usize).min(self.nx - 1)
    }
    fn iy(&self, y: f64) -> usize {
        (((y - self.lo[1]) / self.cell).floor().max(0.0) as usize).min(self.ny - 1)
    }

    pub fn bucketed_faces(&self) -> usize {
        self.faces.len()
    }

    /// Crossings of the line through (x, y) along n, sorted by decreasing t.
    pub fn crossings(&self, x: f64, y: f64) -> Vec<Crossing> {
        let mut out: Vec<Crossing> = Vec::new();
        if x < self.lo[0] || y < self.lo[1] {
            return out;
        }
        let i = ((x - self.lo[0]) / self.cell).floor() as usize;
        let j = ((y - self.lo[1]) / self.cell).floor() as usize;
        if i >= self.nx || j >= self.ny {
            return out;
        }
        for &k in &self.cells[j * self.nx + i] {
            let [a, b, c] = self.corners[k as usize];
            let d = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if d == 0.0 {
                continue; // parallel to n: a wall seen edge-on
            }
            let w1 = ((x - a[0]) * (c[1] - a[1]) - (y - a[1]) * (c[0] - a[0])) / d;
            let w2 = ((b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])) / d;
            if w1 >= 0.0 && w2 >= 0.0 && w1 + w2 <= 1.0 {
                out.push(Crossing {
                    t: a[2] + w1 * (b[2] - a[2]) + w2 * (c[2] - a[2]),
                    entering: d > 0.0,
                    face: self.faces[k as usize],
                });
            }
        }
        out.sort_by(|p, q| q.t.total_cmp(&p.t));
        // A sample exactly on a shared edge meets both neighbours at the same height.
        out.dedup_by(|p, q| p.entering == q.entering && (p.t - q.t).abs() <= 1e-9);
        out
    }
}
