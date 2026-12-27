//! Deposited width at a thin-wall probe, measured from the slice's own beads.
//!
//! A scan line runs through the probe point along the XY projection of the probe's inward
//! normal. Each model bead of the probe's layer covers the points within half its width of
//! its centreline; the width of a bead is measured from its extrusion amount (`Seg::we`) and
//! falls back to the slicer's width comment, then the outer-wall line width. Adjacent beads
//! whose sections touch along the line form one contiguous run. The probe's deposited width
//! is the length of the run that meets the measured wall (from the surface to one line width
//! past the mesh thickness); a run reaching either scan end is censored ("at least").
//! A coverage fraction cannot vouch for a 0.002 mm wall; this width can: a crease on a bulky
//! body reads as a wide run, a dropped fin as no run, and a real thin wall as a thin bead.
use super::gcode::Seg;
use super::mesh::point_segment_distance_2d;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidthStatus {
    /// No model bead meets the probed wall.
    None,
    /// A contiguous run narrower than the thin-wall threshold: a real thin bead.
    ThinBead,
    /// A run at least the threshold wide, or censored at the scan end.
    Wide,
}

impl WidthStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ThinBead => "thin_bead",
            Self::Wide => "wide",
        }
    }
    /// Lower is worse for a thin wall (nothing deposited is the most severe).
    pub fn rank(self) -> u8 {
        match self {
            Self::None => 0,
            Self::ThinBead => 1,
            Self::Wide => 2,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Width {
    pub width_mm: f64,
    pub censored: bool,
    pub beads: usize,
    /// Mean width of the beads in the run (as used: extrusion-measured where known).
    pub bead_width_mm: Option<f64>,
    /// Beads in the run whose width came from the extrusion amount.
    pub beads_from_extrusion: usize,
    pub status: WidthStatus,
}

impl Width {
    pub fn to_json(&self) -> Value {
        json!({"deposited_width_mm": (self.width_mm * 1e4).round() / 1e4, "censored": self.censored,
            "status": self.status.name(), "beads": self.beads, "beads_from_extrusion": self.beads_from_extrusion,
            "bead_width_mm": self.bead_width_mm.map(|w| (w * 1e4).round() / 1e4)})
    }
}

pub struct Scan {
    pub scan_mm: f64,
    pub step_mm: f64,
    pub line_width: f64,
    pub threshold_mm: f64,
}

fn bead_width(s: &Seg, fallback: f64) -> (f64, bool) {
    if s.we > 0.0 {
        (s.we as f64, true)
    } else if s.w > 0.0 {
        (s.w as f64, false)
    } else {
        (fallback, false)
    }
}

/// `segs`: the probe layer's segments; `q`: probe point (plate XY); `u`: unit inward XY
/// direction; `wall_mm`: the mesh thickness measured at the probe.
pub fn deposited_width(segs: &[Seg], q: [f64; 2], u: [f64; 2], wall_mm: f64, scan: &Scan) -> Width {
    let reach = scan.scan_mm;
    let near: Vec<(&Seg, f64, bool)> = segs
        .iter()
        .filter(|s| s.role.is_model())
        .filter_map(|s| {
            let (w, measured) = bead_width(s, scan.line_width);
            let a = [s.a[0] as f64, s.a[1] as f64];
            let b = [s.b[0] as f64, s.b[1] as f64];
            (point_segment_distance_2d(q, a, b) <= reach + 0.5 * w).then_some((s, w, measured))
        })
        .collect();
    let n = (reach / scan.step_mm).ceil().max(1.0) as i64;
    let mut cover: Vec<Option<usize>> = Vec::with_capacity((2 * n + 1) as usize);
    for k in -n..=n {
        let s = k as f64 * scan.step_mm;
        let p = [q[0] + s * u[0], q[1] + s * u[1]];
        cover.push(near.iter().position(|(seg, w, _)| {
            point_segment_distance_2d(p, [seg.a[0] as f64, seg.a[1] as f64], [seg.b[0] as f64, seg.b[1] as f64]) <= 0.5 * w
        }));
    }
    // Runs of covered samples as [first, last] sample indices.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, c) in cover.iter().enumerate() {
        if c.is_some() {
            // A single uncovered sample between two beads is sampling at an exact touch
            // point, not a gap: the runs merge.
            match runs.last_mut() {
                Some(r) if r.1 + 2 >= i => r.1 = i,
                _ => runs.push((i, i)),
            }
        }
    }
    let at = |i: usize| (i as i64 - n) as f64 * scan.step_mm;
    let (lo, hi) = (-scan.line_width, wall_mm.max(0.0) + scan.line_width);
    let wall = (0.0, wall_mm.max(0.0));
    let chosen = runs
        .iter()
        .filter(|r| at(r.1) >= lo && at(r.0) <= hi)
        .min_by(|a, b| {
            let gap = |r: &&(usize, usize)| (wall.0 - at(r.1)).max(at(r.0) - wall.1).max(0.0);
            gap(a).total_cmp(&gap(b)).then(a.0.cmp(&b.0))
        });
    let Some(&(first, last)) = chosen else {
        return Width { width_mm: 0.0, censored: false, beads: 0, bead_width_mm: None, beads_from_extrusion: 0, status: WidthStatus::None };
    };
    let mut used: Vec<usize> = cover[first..=last].iter().flatten().copied().collect();
    used.sort_unstable();
    used.dedup();
    let width_mm = (last - first + 1) as f64 * scan.step_mm;
    // Within one sample of a scan end (the same tolerance as run merging) is censored.
    let censored = first <= 1 || last + 2 >= cover.len();
    let status = if censored || width_mm >= scan.threshold_mm { WidthStatus::Wide } else { WidthStatus::ThinBead };
    Width {
        width_mm,
        censored,
        beads: used.len(),
        bead_width_mm: Some(used.iter().map(|&i| near[i].1).sum::<f64>() / used.len() as f64),
        beads_from_extrusion: used.iter().filter(|&&i| near[i].2).count(),
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::super::gcode::Role;
    use super::*;

    fn seg(a: [f32; 2], b: [f32; 2], we: f32, role: Role) -> Seg {
        Seg { a, b, z: 0.2, w: 0.42, we, line: 1, role }
    }
    fn scan() -> Scan {
        Scan { scan_mm: 2.52, step_mm: 0.01, line_width: 0.42, threshold_mm: 0.84 }
    }

    #[test]
    fn a_single_thin_bead_is_measured_from_its_extrusion_width() {
        // A 0.3 mm bead along y at x = 10.15; the probe at x = 10 looks along +x.
        let segs = [seg([10.15, 0.0], [10.15, 10.0], 0.3, Role::OuterWall)];
        let w = deposited_width(&segs, [10.0, 5.0], [1.0, 0.0], 0.3, &scan());
        assert_eq!(w.status, WidthStatus::ThinBead);
        assert!((w.width_mm - 0.3).abs() <= 0.011, "{w:?}");
        assert_eq!((w.beads, w.beads_from_extrusion), (1, 1));
        assert!(!w.censored);
    }

    #[test]
    fn touching_beads_merge_and_a_bulky_body_is_censored_wide() {
        // Eight 0.42 beads at 0.42 spacing (exactly touching) from the surface inward: 3.36 mm,
        // more than the 2.52 mm scan, so the run is censored and wide.
        let segs: Vec<Seg> = (0..8)
            .map(|i| {
                let x = 0.21 + 0.42 * i as f32;
                seg([x, -5.0], [x, 5.0], 0.42, if i == 0 { Role::OuterWall } else { Role::ModelOther })
            })
            .collect();
        let w = deposited_width(&segs, [0.0, 0.0], [1.0, 0.0], 0.002, &scan());
        assert_eq!(w.status, WidthStatus::Wide);
        assert!(w.censored);
        assert!(w.beads >= 6);
        // Two touching 0.42 beads: 0.84 mm (one step of sampling resolution), at the threshold:
        // wide, not thin.
        let w = deposited_width(&segs[..2], [0.0, 0.0], [1.0, 0.0], 0.8, &scan());
        assert!((w.width_mm - 0.84).abs() <= 0.011, "{w:?}");
        assert!(!w.censored);
        assert_eq!(w.status, WidthStatus::Wide);
        assert_eq!(w.beads, 2);
        // A real 0.05 mm gap between two beads is not bridged: the probe's run is the first bead.
        let gapped = [seg([0.21, -5.0], [0.21, 5.0], 0.42, Role::OuterWall), seg([0.68, -5.0], [0.68, 5.0], 0.42, Role::ModelOther)];
        let w = deposited_width(&gapped, [0.0, 0.0], [1.0, 0.0], 0.3, &scan());
        assert!((w.width_mm - 0.42).abs() <= 0.011, "{w:?}");
        assert_eq!((w.beads, w.status), (1, WidthStatus::ThinBead));
    }

    #[test]
    fn nothing_deposited_at_the_wall_is_none_even_with_beads_elsewhere() {
        // A bead 1.5 mm behind the probe (outside the wall window) and support at the probe.
        let segs = [
            seg([-1.5, -5.0], [-1.5, 5.0], 0.42, Role::OuterWall),
            seg([0.15, -5.0], [0.15, 5.0], 0.42, Role::Support),
        ];
        let w = deposited_width(&segs, [0.0, 0.0], [1.0, 0.0], 0.3, &scan());
        assert_eq!(w.status, WidthStatus::None);
        assert_eq!(w.width_mm, 0.0);
    }

    #[test]
    fn a_bead_without_extrusion_width_uses_the_comment_width() {
        let segs = [seg([0.21, -5.0], [0.21, 5.0], 0.0, Role::OuterWall)];
        let w = deposited_width(&segs, [0.0, 0.0], [1.0, 0.0], 0.3, &scan());
        assert_eq!(w.beads_from_extrusion, 0);
        assert!((w.width_mm - 0.42).abs() <= 0.011, "{w:?}");
    }
}
