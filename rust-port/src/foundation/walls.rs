//! Local overhang screening. A rooted perimeter can still turn back in air.
//! Measure the departure of each unsupported run from the chord between its
//! bearings. Straight two-ended bridges have zero departure regardless of length.
use super::{Audit, Bead, Index, point_distance2, round5};
use serde_json::json;

#[derive(Clone, Copy)]
struct Sample {
    xy: [f64; 2],
    index: usize,
    bearing: bool,
}

fn wall(b: &Bead) -> bool {
    matches!(
        b.role.as_str(),
        "Outer wall" | "Inner wall" | "Overhang wall"
    )
}

impl Audit {
    // Use only already deposited, rooted material below this point. A neighbour
    // elsewhere on this connected wall cannot anchor an unsupported turn.
    fn bearing(&mut self, b: &Bead, point: [f64; 2]) -> Result<bool, String> {
        let floor = b.z - b.h;
        let oldest = floor - ((self.gap - 1e-9) / b.h).ceil() * b.h - self.p.z_tolerance_mm;
        let cell = self.p.cell_mm;
        let keys = |v: f64| ((v - b.r) / cell).floor() as i64..=((v + b.r) / cell).floor() as i64;
        for (z, index) in self.history.iter().rev() {
            if *z < oldest {
                if self.retain_all {
                    continue;
                }
                break;
            }
            for x in keys(point[0]) {
                for y in keys(point[1]) {
                    let Some(ids) = index.cells.get(&(x, y)) else {
                        continue;
                    };
                    for &i in ids {
                        self.comparisons += 1;
                        if self.comparisons.is_multiple_of(4096) {
                            self.check_budget()?;
                        }
                        let old = &index.items[i];
                        if old.rooted && self.within_contact_height(b, old) {
                            let r = self.contact_radius(b, old);
                            if point_distance2(point, old.a, old.b) <= r * r {
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    pub(super) fn check_walls(&mut self, layer: &Index) -> Result<(), String> {
        let mut path = Vec::new();
        let mut samples = 0usize;
        for (i, b) in layer.items.iter().enumerate() {
            let check = b.rooted && wall(b) && b.z - b.h > self.p.z_tolerance_mm;
            if !path.is_empty()
                && (!check || layer.items[i - 1].b != b.a || layer.items[i - 1].z != b.z)
            {
                self.check_path(layer, &mut path);
                path.clear();
            }
            if !check {
                continue;
            }
            let length = (b.b[0] - b.a[0]).hypot(b.b[1] - b.a[1]);
            let steps = (length / self.p.segment_step_mm.min(0.5)).ceil().max(1.) as usize;
            samples = samples
                .saturating_add(steps)
                .saturating_add(usize::from(path.is_empty()));
            if samples > self.p.max_index_entries {
                return Err("Wall sample budget exceeded".to_owned());
            }
            for step in usize::from(!path.is_empty())..=steps {
                let t = step as f64 / steps as f64;
                let xy = if step == steps {
                    b.b
                } else {
                    std::array::from_fn(|k| b.a[k] + t * (b.b[k] - b.a[k]))
                };
                path.push(Sample {
                    xy,
                    index: i,
                    bearing: self.bearing(b, xy)?,
                });
            }
        }
        self.check_path(layer, &mut path);
        Ok(())
    }

    fn check_path(&mut self, layer: &Index, path: &mut Vec<Sample>) {
        // A seam can split a straight span. QIDI also deliberately leaves a
        // small gap, so test endpoint bead overlap, not coordinate equality.
        if path.len() > 2
            && let Some(first) = path.first()
            && let Some(last) = path.last()
            && point_distance2(first.xy, last.xy, last.xy)
                <= self
                    .contact_radius(&layer.items[first.index], &layer.items[last.index])
                    .powi(2)
            && let Some(i) = path.iter().position(|p| p.bearing)
        {
            path.rotate_left(i);
            path.push(path[0]);
        }
        let mut start = 0;
        for end in 0..=path.len() {
            if end < path.len() && !path[end].bearing {
                continue;
            }
            if start < end {
                let left = start.checked_sub(1).map(|i| path[i].xy);
                let right = path.get(end).map(|p| p.xy);
                let a = left.or(right).unwrap_or(path[start].xy);
                let b = right.unwrap_or(a);
                // At an open end the two bearings coincide. A whole path
                // without a single bearing is measured from its start.
                let mut peak = 0.0;
                let mut tip = path[start];
                for p in &path[start..end] {
                    let d = point_distance2(p.xy, a, b);
                    if d > peak {
                        peak = d;
                        tip = *p;
                    }
                }
                let bead = &layer.items[tip.index];
                let reach = peak.sqrt();
                let limit = self.p.max_wall_departure_widths * 2. * bead.r;
                self.max_wall_departure = self.max_wall_departure.max(reach);
                if reach > limit {
                    self.wall_findings += 1;
                    if self.findings.len() < self.p.max_findings {
                        let mut bounds = [tip.xy[0], tip.xy[1], tip.xy[0], tip.xy[1]];
                        let mut first = bead.line;
                        let mut last = bead.line;
                        for p in &path[start..end] {
                            let seg = &layer.items[p.index];
                            first = first.min(seg.line);
                            last = last.max(seg.line);
                            for k in 0..2 {
                                bounds[k] = bounds[k].min(p.xy[k] - seg.r);
                                bounds[k + 2] = bounds[k + 2].max(p.xy[k] + seg.r);
                            }
                        }
                        self.findings
                            .push(json!({"kind":"unsupported_wall","layer":bead.layer,
                            "z_mm":round5(bead.z),"first_line":first,"last_line":last,
                            "tip_line":bead.line,"tip_xy_mm":tip.xy.map(round5),
                            "roles":[bead.role],"xy_bounds_mm":bounds.map(round5),
                            "departure_mm":round5(reach),"limit_mm":round5(limit)}));
                    }
                }
            }
            start = end + 1;
        }
    }
}
