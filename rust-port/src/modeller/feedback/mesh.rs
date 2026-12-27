//! The exported mesh in the proven plate frame: affine transform, per-layer sections through
//! z buckets, and a uniform-grid nearest-face query for mapping located slice evidence back
//! to exported triangle indices (and so to named features).

pub type Tri = [[f64; 3]; 3];

/// Column-vector affine map: p' = R p + t, with R stored row-major.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub r: [[f64; 3]; 3],
    pub t: [f64; 3],
}
impl Affine {
    pub const IDENTITY: Affine = Affine {
        r: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        t: [0.0; 3],
    };
    pub fn apply(&self, p: [f64; 3]) -> [f64; 3] {
        let r = &self.r;
        [
            r[0][0] * p[0] + r[0][1] * p[1] + r[0][2] * p[2] + self.t[0],
            r[1][0] * p[0] + r[1][1] * p[1] + r[1][2] * p[2] + self.t[1],
            r[2][0] * p[0] + r[2][1] * p[1] + r[2][2] * p[2] + self.t[2],
        ]
    }
    pub fn linear(&self, v: [f64; 3]) -> [f64; 3] {
        let r = &self.r;
        [
            r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2],
            r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2],
            r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2],
        ]
    }
    /// self after other: p -> self(other(p)).
    pub fn compose(&self, other: &Affine) -> Affine {
        let mut r = [[0.0; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| self.r[i][k] * other.r[k][j]).sum();
            }
        }
        Affine {
            r,
            t: self.apply(other.t),
        }
    }
    pub fn det(&self) -> f64 {
        let m = &self.r;
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    }
    pub fn inverse(&self) -> Option<Affine> {
        let d = self.det();
        if !d.is_finite() || d.abs() < 1e-12 {
            return None;
        }
        let m = &self.r;
        let c = |a: usize, b: usize, e: usize, f: usize| m[a][b] * m[e][f] - m[a][f] * m[e][b];
        let r = [
            [c(1, 1, 2, 2) / d, -c(0, 1, 2, 2) / d, c(0, 1, 1, 2) / d],
            [-c(1, 0, 2, 2) / d, c(0, 0, 2, 2) / d, -c(0, 0, 1, 2) / d],
            [c(1, 0, 2, 1) / d, -c(0, 0, 2, 1) / d, c(0, 0, 1, 1) / d],
        ];
        let lin = Affine { r, t: [0.0; 3] };
        let t = lin.apply(self.t);
        Some(Affine {
            r,
            t: [-t[0], -t[1], -t[2]],
        })
    }
    /// Largest deviation of R^T R from the identity (0 for a rigid rotation).
    pub fn orthonormal_error(&self) -> f64 {
        let mut worst: f64 = 0.0;
        for i in 0..3 {
            for j in 0..3 {
                let dot: f64 = (0..3).map(|k| self.r[k][i] * self.r[k][j]).sum();
                worst = worst.max((dot - if i == j { 1.0 } else { 0.0 }).abs());
            }
        }
        worst
    }
    /// Rotation about +Z in degrees, from the image of +X.
    pub fn z_rotation_deg(&self) -> f64 {
        self.r[1][0].atan2(self.r[0][0]).to_degrees()
    }
}

pub fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

/// Area and unit geometric normal (None when degenerate).
pub fn area_normal(t: &Tri) -> (f64, Option<[f64; 3]>) {
    let n = cross(sub(t[1], t[0]), sub(t[2], t[0]));
    let len = norm(n);
    let area = 0.5 * len;
    if len <= 1e-18 {
        (area, None)
    } else {
        (area, Some([n[0] / len, n[1] / len, n[2] / len]))
    }
}

pub fn point_triangle_distance(p: [f64; 3], t: &Tri) -> f64 {
    // Ericson, closest point on triangle.
    let (a, b, c) = (t[0], t[1], t[2]);
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return norm(ap);
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return norm(bp);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return norm(sub(p, [a[0] + v * ab[0], a[1] + v * ab[1], a[2] + v * ab[2]]));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return norm(cp);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return norm(sub(p, [a[0] + w * ac[0], a[1] + w * ac[1], a[2] + w * ac[2]]));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        let bc = sub(c, b);
        return norm(sub(p, [b[0] + w * bc[0], b[1] + w * bc[1], b[2] + w * bc[2]]));
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let q = [
        a[0] + ab[0] * v + ac[0] * w,
        a[1] + ab[1] * v + ac[1] * w,
        a[2] + ab[2] * v + ac[2] * w,
    ];
    norm(sub(p, q))
}

/// Uniform 3D grid over triangle bounding boxes (CSR), for bounded nearest-face queries.
pub struct FaceIndex {
    lo: [f64; 3],
    cell: f64,
    dims: [usize; 3],
    start: Vec<u32>,
    items: Vec<u32>,
}

impl FaceIndex {
    pub fn build(tris: &[Tri], cell: f64, max_entries: usize) -> Result<Self, String> {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for t in tris {
            for p in t {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        if tris.is_empty() {
            return Err("empty mesh".into());
        }
        let dims = [0, 1, 2].map(|k| (((hi[k] - lo[k]) / cell).floor() as usize + 1).max(1));
        let cells = dims[0]
            .checked_mul(dims[1])
            .and_then(|v| v.checked_mul(dims[2]))
            .ok_or("face index grid overflow")?;
        if cells > max_entries {
            return Err(format!(
                "face index needs {cells} cells, above max_index_entries {max_entries}"
            ));
        }
        let range = |t: &Tri| -> [[usize; 2]; 3] {
            [0, 1, 2].map(|k| {
                let a = t.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min);
                let b = t.iter().map(|p| p[k]).fold(f64::NEG_INFINITY, f64::max);
                let i0 = (((a - lo[k]) / cell).floor().max(0.0) as usize).min(dims[k] - 1);
                let i1 = (((b - lo[k]) / cell).floor().max(0.0) as usize).min(dims[k] - 1);
                [i0, i1]
            })
        };
        let mut count = vec![0u32; cells + 1];
        let mut total = 0usize;
        for t in tris {
            let r = range(t);
            for z in r[2][0]..=r[2][1] {
                for y in r[1][0]..=r[1][1] {
                    for x in r[0][0]..=r[0][1] {
                        count[(z * dims[1] + y) * dims[0] + x] += 1;
                        total += 1;
                    }
                }
            }
            if total > max_entries {
                return Err(format!(
                    "face index exceeds max_index_entries {max_entries}"
                ));
            }
        }
        let mut start = vec![0u32; cells + 1];
        for i in 0..cells {
            start[i + 1] = start[i] + count[i];
        }
        let mut fill = start.clone();
        let mut items = vec![0u32; total];
        for (i, t) in tris.iter().enumerate() {
            let r = range(t);
            for z in r[2][0]..=r[2][1] {
                for y in r[1][0]..=r[1][1] {
                    for x in r[0][0]..=r[0][1] {
                        let c = (z * dims[1] + y) * dims[0] + x;
                        items[fill[c] as usize] = i as u32;
                        fill[c] += 1;
                    }
                }
            }
        }
        Ok(Self {
            lo,
            cell,
            dims,
            start,
            items,
        })
    }

    /// Nearest triangle within `radius` of `p`, lowest index on ties.
    pub fn nearest(&self, tris: &[Tri], p: [f64; 3], radius: f64) -> Option<(u32, f64)> {
        let reach = (radius / self.cell).ceil() as i64;
        let home = [0, 1, 2].map(|k| ((p[k] - self.lo[k]) / self.cell).floor() as i64);
        let mut best: Option<(u32, f64)> = None;
        for z in (home[2] - reach).max(0)..=(home[2] + reach).min(self.dims[2] as i64 - 1) {
            for y in (home[1] - reach).max(0)..=(home[1] + reach).min(self.dims[1] as i64 - 1) {
                for x in (home[0] - reach).max(0)..=(home[0] + reach).min(self.dims[0] as i64 - 1)
                {
                    let c = (z as usize * self.dims[1] + y as usize) * self.dims[0] + x as usize;
                    for &i in &self.items[self.start[c] as usize..self.start[c + 1] as usize] {
                        let d = point_triangle_distance(p, &tris[i as usize]);
                        if d <= radius
                            && best.is_none_or(|(bi, bd)| d < bd || (d == bd && i < bi))
                        {
                            best = Some((i, d));
                        }
                    }
                }
            }
        }
        best
    }
}

/// Per-layer triangle buckets: triangle i is in bucket l when the layer's mid plane
/// strictly crosses its z extent.
pub struct LayerBuckets {
    start: Vec<u32>,
    items: Vec<u32>,
}

impl LayerBuckets {
    pub fn build(tris: &[Tri], z_mid: &[f64], max_entries: usize) -> Result<Self, String> {
        if z_mid.windows(2).any(|w| w[0] > w[1]) {
            return Err("layer mid planes are not monotone".into());
        }
        let span = |t: &Tri| -> (usize, usize) {
            let a = t.iter().map(|p| p[2]).fold(f64::INFINITY, f64::min);
            let b = t.iter().map(|p| p[2]).fold(f64::NEG_INFINITY, f64::max);
            // Layers with a < z_mid < b.
            let first = z_mid.partition_point(|z| *z <= a);
            let end = z_mid.partition_point(|z| *z < b);
            (first, end.max(first))
        };
        let mut count = vec![0u32; z_mid.len() + 1];
        let mut total = 0usize;
        for t in tris {
            let (a, b) = span(t);
            for c in &mut count[a..b] {
                *c += 1;
            }
            total += b - a;
            if total > max_entries {
                return Err(format!(
                    "layer buckets exceed max_index_entries {max_entries}"
                ));
            }
        }
        let mut start = vec![0u32; z_mid.len() + 1];
        for i in 0..z_mid.len() {
            start[i + 1] = start[i] + count[i];
        }
        let mut fill = start.clone();
        let mut items = vec![0u32; total];
        for (i, t) in tris.iter().enumerate() {
            let (a, b) = span(t);
            for l in a..b {
                items[fill[l] as usize] = i as u32;
                fill[l] += 1;
            }
        }
        Ok(Self { start, items })
    }
    pub fn layer(&self, l: usize) -> &[u32] {
        &self.items[self.start[l] as usize..self.start[l + 1] as usize]
    }
}

/// Section of the given triangles with the plane z: one 2D segment per crossing triangle.
pub fn section(tris: &[Tri], faces: &[u32], z: f64) -> Vec<([[f64; 2]; 2], u32)> {
    let mut out = Vec::with_capacity(faces.len());
    for &f in faces {
        let t = &tris[f as usize];
        let mut pts: [[f64; 2]; 2] = [[0.0; 2]; 2];
        let mut n = 0;
        for i in 0..3 {
            let a = t[i];
            let b = t[(i + 1) % 3];
            // Half-open: a vertex exactly on the plane counts as above.
            if (a[2] >= z) != (b[2] >= z) && n < 2 {
                let s = (z - a[2]) / (b[2] - a[2]);
                pts[n] = [a[0] + s * (b[0] - a[0]), a[1] + s * (b[1] - a[1])];
                n += 1;
            }
        }
        if n == 2 {
            out.push((pts, f));
        }
    }
    out
}

/// Uniform 2D grid over section segments for nearest-boundary distances.
pub struct SegmentIndex<'a> {
    segs: &'a [([[f64; 2]; 2], u32)],
    lo: [f64; 2],
    cell: f64,
    dims: [usize; 2],
    buckets: Vec<Vec<u32>>,
}

pub fn point_segment_distance_2d(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len2 = d[0] * d[0] + d[1] * d[1];
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1])
}

impl<'a> SegmentIndex<'a> {
    pub fn new(segs: &'a [([[f64; 2]; 2], u32)], cell: f64) -> Option<Self> {
        if segs.is_empty() {
            return None;
        }
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for (s, _) in segs {
            for p in s {
                lo = [lo[0].min(p[0]), lo[1].min(p[1])];
                hi = [hi[0].max(p[0]), hi[1].max(p[1])];
            }
        }
        let dims = [0, 1].map(|k| (((hi[k] - lo[k]) / cell).floor() as usize + 1).clamp(1, 4096));
        let cell_k = [0, 1].map(|k| ((hi[k] - lo[k]) / dims[k] as f64).max(cell));
        let cell = cell_k[0].max(cell_k[1]);
        let dims = [0, 1].map(|k| (((hi[k] - lo[k]) / cell).floor() as usize + 1).max(1));
        let mut buckets = vec![Vec::new(); dims[0] * dims[1]];
        for (i, (s, _)) in segs.iter().enumerate() {
            let r = [0, 1].map(|k| {
                let a = s[0][k].min(s[1][k]);
                let b = s[0][k].max(s[1][k]);
                [
                    (((a - lo[k]) / cell).floor() as usize).min(dims[k] - 1),
                    (((b - lo[k]) / cell).floor() as usize).min(dims[k] - 1),
                ]
            });
            for y in r[1][0]..=r[1][1] {
                for x in r[0][0]..=r[0][1] {
                    buckets[y * dims[0] + x].push(i as u32);
                }
            }
        }
        Some(Self {
            segs,
            lo,
            cell,
            dims,
            buckets,
        })
    }
    /// Distance to the nearest segment, searching at most `radius`; None beyond it.
    pub fn nearest(&self, p: [f64; 2], radius: f64) -> Option<f64> {
        let reach = (radius / self.cell).ceil() as i64;
        let home = [0, 1].map(|k| ((p[k] - self.lo[k]) / self.cell).floor() as i64);
        let mut best: Option<f64> = None;
        for y in (home[1] - reach).max(0)..=(home[1] + reach).min(self.dims[1] as i64 - 1) {
            for x in (home[0] - reach).max(0)..=(home[0] + reach).min(self.dims[0] as i64 - 1) {
                for &i in &self.buckets[y as usize * self.dims[0] + x as usize] {
                    let (s, _) = &self.segs[i as usize];
                    let d = point_segment_distance_2d(p, s[0], s[1]);
                    if d <= radius && best.is_none_or(|b| d < b) {
                        best = Some(d);
                    }
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_and_rotation() {
        let (s, c) = (64f64.to_radians().sin(), 64f64.to_radians().cos());
        let a = Affine {
            r: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
            t: [135.4, 136.3, -0.3],
        };
        assert!((a.z_rotation_deg() - 64.0).abs() < 1e-9);
        assert!(a.orthonormal_error() < 1e-12);
        let inv = a.inverse().unwrap();
        let p = [1.0, -2.0, 3.0];
        let q = inv.apply(a.apply(p));
        assert!(norm(sub(p, q)) < 1e-12);
        let id = inv.compose(&a);
        assert!(norm(sub(id.t, [0.0; 3])) < 1e-12);
    }

    #[test]
    fn nearest_face_and_section() {
        // Two triangles of the unit square at z = 0 and one vertical triangle at x = 5.
        let tris: Vec<Tri> = vec![
            [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
            [[0.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
            [[5.0, 0.0, 0.0], [5.0, 1.0, 0.0], [5.0, 0.5, 2.0]],
        ];
        let index = FaceIndex::build(&tris, 0.5, 1000).unwrap();
        let (face, d) = index.nearest(&tris, [0.9, 0.1, 0.3], 1.0).unwrap();
        assert_eq!(face, 0);
        assert!((d - 0.3).abs() < 1e-12);
        assert_eq!(index.nearest(&tris, [0.1, 0.9, 0.0], 1.0).unwrap().0, 1);
        assert_eq!(index.nearest(&tris, [5.4, 0.5, 1.0], 0.5).unwrap().0, 2);
        assert_eq!(index.nearest(&tris, [3.0, 0.5, 1.0], 0.5), None);
        let buckets = LayerBuckets::build(&tris, &[0.5, 1.0, 1.5, 2.5], 1000).unwrap();
        assert_eq!(buckets.layer(0), &[2]);
        assert!(buckets.layer(3).is_empty());
        let s = section(&tris, buckets.layer(1), 1.0);
        assert_eq!(s.len(), 1);
        let [a, b] = s[0].0;
        assert!((a[0] - 5.0).abs() < 1e-12 && (b[0] - 5.0).abs() < 1e-12);
        assert!(((a[1] - b[1]).abs() - 0.5).abs() < 1e-12);
    }
}
