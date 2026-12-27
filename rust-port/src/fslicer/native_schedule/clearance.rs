use super::*;
use std::collections::{BTreeMap, BTreeSet};

// Error-free TwoSum supplies directed bounds for addition/subtraction of
// finite binary64 inputs. Exact shared-plane additions (including +0) keep
// equality; rounded cancellation is never promoted to a separating plane.
#[derive(Clone, Copy)]
struct Interval {
    lo: f64,
    hi: f64,
}
fn add(a: f64, b: f64) -> Interval {
    let s = a + b;
    let bv = s - a;
    let error = (a - (s - bv)) + (b - bv);
    Interval {
        lo: if error < 0. { s.next_down() } else { s },
        hi: if error > 0. { s.next_up() } else { s },
    }
}
fn sub(a: f64, b: f64) -> Interval {
    add(a, -b)
}
fn divide(n: Interval, d: Interval) -> Interval {
    if d.lo <= 0. && d.hi >= 0. {
        return Interval {
            lo: f64::NEG_INFINITY,
            hi: f64::INFINITY,
        };
    }
    let values = [n.lo / d.lo, n.lo / d.hi, n.hi / d.lo, n.hi / d.hi];
    Interval {
        lo: values.into_iter().fold(f64::INFINITY, f64::min).next_down(),
        hi: values
            .into_iter()
            .fold(f64::NEG_INFINITY, f64::max)
            .next_up(),
    }
}
impl BoxMm {
    pub(crate) fn valid(&self) -> bool {
        (0..3).all(|i| {
            self.min[i].is_finite()
                && self.max[i].is_finite()
                && self.min[i] < self.max[i]
                && self.min[i].abs().max(self.max[i].abs()) <= 1e6
        })
    }
    fn expanded(&self, v: [f64; 3]) -> Self {
        Self {
            min: std::array::from_fn(|i| sub(self.min[i], v[i]).lo),
            max: std::array::from_fn(|i| add(self.max[i], v[i]).hi),
        }
    }
    fn translated(&self, p: [f64; 3]) -> Self {
        Self {
            min: std::array::from_fn(|i| add(self.min[i], p[i]).lo),
            max: std::array::from_fn(|i| add(self.max[i], p[i]).hi),
        }
    }
    pub(crate) fn contains(&self, p: d::PointMm) -> bool {
        (0..3).all(|i| p.0[i].is_finite() && p.0[i] >= self.min[i] && p.0[i] <= self.max[i])
    }
}
fn obstacle_valid(o: &Obstacle) -> bool {
    !o.id.is_empty() && o.bounds.valid() && o.uncertainty_mm.iter().all(|x| nonnegative(*x))
}
impl Envelope {
    pub(crate) fn validate(&self) -> p::Result<()> {
        if self.machine_profile_sha256.len() != 64
            || !self.nozzle_reach.valid()
            || !positive(self.raster_cell_mm)
            || self.max_raster_cells == 0
            || !self
                .deposited_uncertainty_mm
                .iter()
                .all(|v| nonnegative(*v))
            || !nonnegative(self.clearance_margin_mm)
            || self.components.len() < 4
        {
            return Err(p::error(
                "invalid_envelope",
                "Complete finite fixed-axis envelope and bounded raster required",
            ));
        }
        let mut ids = BTreeSet::new();
        for kind in [
            ComponentKind::Nozzle,
            ComponentKind::Heater,
            ComponentKind::Shroud,
            ComponentKind::Gantry,
        ] {
            if !self.components.iter().any(|c| c.kind == kind) {
                return Err(p::error(
                    "missing_component",
                    format!("Envelope lacks {kind:?}"),
                ));
            }
        }
        for c in &self.components {
            if c.id.is_empty()
                || !ids.insert(&c.id)
                || !c.local_bounds.valid()
                || c.source.is_empty()
                || !c.uncertainty_mm.iter().all(|x| nonnegative(*x))
                || !c
                    .frame
                    .translation_mm
                    .iter()
                    .all(|x| x.is_finite() && x.abs() <= 1e6)
                || c.frame.rotation.iter().flatten().any(|x| !x.is_finite())
            {
                return Err(p::error(
                    "invalid_component",
                    "Head components require unique identities, explicit finite frames, dimensions and uncertainty",
                ));
            }
            // Admit signed-permutation rotations exactly. Arbitrary rotation
            // requires an interval transform implementation, not loose epsilons.
            for i in 0..3 {
                if (0..3)
                    .filter(|j| c.frame.rotation[i][*j].abs() == 1.)
                    .count()
                    != 1
                    || (0..3)
                        .filter(|j| c.frame.rotation[*j][i].abs() == 1.)
                        .count()
                        != 1
                    || c.frame.rotation[i]
                        .iter()
                        .any(|x| ![-1., 0., 1.].contains(x))
                {
                    return Err(p::error(
                        "unsupported_frame",
                        "Only fixed signed-permutation frames are bounded here",
                    ));
                }
            }
            let r = c.frame.rotation;
            let determinant = r[0][0] * (r[1][1] * r[2][2] - r[1][2] * r[2][1])
                - r[0][1] * (r[1][0] * r[2][2] - r[1][2] * r[2][0])
                + r[0][2] * (r[1][0] * r[2][1] - r[1][1] * r[2][0]);
            if determinant != 1.
                || (c.kind != ComponentKind::Gantry && c.frame.follows_nozzle_axis != [true; 3])
            {
                return Err(p::error(
                    "unsupported_frame",
                    "Rigid proper head rotation and explicit gantry-axis tracking required",
                ));
            }
        }
        if self
            .static_obstacles
            .iter()
            .chain(&self.initial_occupied)
            .any(|o| !obstacle_valid(o))
        {
            return Err(p::error(
                "invalid_obstacle",
                "Static/initial occupied geometry must be finite plate-frame volumes",
            ));
        }
        match &self.qualification {
            Qualification::Controlled { description } if description.is_empty() => Err(p::error(
                "invalid_envelope",
                "Controlled dimensions need an explicit synthetic description",
            )),
            Qualification::Unverified { reasons } if reasons.is_empty() => Err(p::error(
                "invalid_envelope",
                "Unverified dimensions need their missing-evidence reasons",
            )),
            _ => Ok(()),
        }
    }
}
fn rigid_box(c: &HeadComponent) -> BoxMm {
    let mut min = c.frame.translation_mm;
    let mut max = min;
    for i in 0..3 {
        for j in 0..3 {
            let r = c.frame.rotation[i][j];
            min[i] = add(
                min[i],
                (r * c.local_bounds.min[j]).min(r * c.local_bounds.max[j]),
            )
            .lo;
            max[i] = add(
                max[i],
                (r * c.local_bounds.min[j]).max(r * c.local_bounds.max[j]),
            )
            .hi;
        }
    }
    BoxMm { min, max }
}
fn local_box(c: &HeadComponent, margin: f64) -> BoxMm {
    rigid_box(c).expanded(c.uncertainty_mm.map(|v| add(v, margin).hi))
}
fn offset(c: &HeadComponent, p: d::PointMm) -> [f64; 3] {
    std::array::from_fn(|i| {
        if c.frame.follows_nozzle_axis[i] {
            p.0[i]
        } else {
            0.
        }
    })
}
/// Continuous translation sweep of an axis-aligned closed OUTER box against an
/// occupied outer box. Any positive-volume intersection blocks. Exact surface
/// tangency alone is not penetration; declared uncertainty expands before this
/// call. This permits a zero-uncertainty nozzle's flat tip on the printed plane.
/// Unsupported rotations are rejected at envelope admission, never sampled.
pub fn swept_box_intersects(
    local: &BoxMm,
    start: [f64; 3],
    end: [f64; 3],
    obstacle: &BoxMm,
) -> bool {
    if !local.valid()
        || !obstacle.valid()
        || start
            .iter()
            .chain(&end)
            .any(|v| !v.is_finite() || v.abs() > 1e6)
    {
        return true;
    }
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    for i in 0..3 {
        // Outward interval separation also proves exact shared-plane tangency
        // without relying on rounded Minkowski subtraction.
        let whole_min = add(local.min[i], start[i].min(end[i])).lo;
        let whole_max = add(local.max[i], start[i].max(end[i])).hi;
        if whole_min >= obstacle.max[i] || whole_max <= obstacle.min[i] {
            return false;
        }
        let lower = sub(obstacle.min[i], local.max[i]);
        let upper = sub(obstacle.max[i], local.min[i]);
        if start[i] == end[i] {
            if start[i] <= lower.lo || start[i] >= upper.hi {
                return false;
            }
        } else {
            let delta = sub(end[i], start[i]);
            let lower_start = Interval {
                lo: sub(lower.lo, start[i]).lo,
                hi: sub(lower.hi, start[i]).hi,
            };
            let upper_start = Interval {
                lo: sub(upper.lo, start[i]).lo,
                hi: sub(upper.hi, start[i]).hi,
            };
            let a = divide(lower_start, delta);
            let z = divide(upper_start, delta);
            lo = lo.max(a.lo.min(z.lo));
            hi = hi.min(a.hi.max(z.hi));
            // Ambiguous adjacent rounded entry/exit intervals remain blocked.
            if lo > hi {
                return false;
            }
        }
    }
    true
}
#[derive(Default)]
struct Cell {
    bottom: f64,
    top: f64,
    indices: BTreeMap<u64, Vec<usize>>,
}
#[derive(Default)]
pub(crate) struct Scene {
    pub occupied: Vec<Obstacle>,
    cells: BTreeMap<(i64, i64), Cell>,
    raster_complete: bool,
    // Only actual native deposition gets designed-contact provenance. Supplied
    // obstacles, startup material and foreign objects never acquire it by ID.
    native: BTreeMap<usize, (String, f64)>,
    last_deposited_end: Option<(String, f64, d::PointMm)>,
}
fn height_key(value: f64) -> u64 {
    let bits = (if value == 0. { 0. } else { value }).to_bits();
    if bits >> 63 == 0 {
        bits ^ (1 << 63)
    } else {
        !bits
    }
}
fn cells(bounds: &BoxMm, step: f64) -> Option<(i64, i64, i64, i64, u64)> {
    let x0 = (bounds.min[0] / step).next_down().floor();
    let x1 = (bounds.max[0] / step).next_up().ceil();
    let y0 = (bounds.min[1] / step).next_down().floor();
    let y1 = (bounds.max[1] / step).next_up().ceil();
    if [x0, x1, y0, y1]
        .iter()
        .any(|x| !x.is_finite() || x.abs() > 1e9)
    {
        return None;
    }
    let (x0, x1, y0, y1) = (x0 as i64, x1 as i64, y0 as i64, y1 as i64);
    let n = (x1 - x0 + 1).checked_mul(y1 - y0 + 1)? as u64;
    Some((x0, x1, y0, y1, n))
}
impl Scene {
    pub(crate) fn new(e: &Envelope, b: &mut p::WorkBudget) -> p::Result<Self> {
        let mut s = Self {
            raster_complete: true,
            ..Self::default()
        };
        for o in &e.initial_occupied {
            s.insert(o.clone(), e, b)?;
        }
        Ok(s)
    }
    pub(crate) fn insert(
        &mut self,
        o: Obstacle,
        e: &Envelope,
        b: &mut p::WorkBudget,
    ) -> p::Result<()> {
        b.metadata(&o)?;
        if self.raster_complete {
            let bx = o
                .bounds
                .expanded(o.uncertainty_mm.map(|v| add(v, e.clearance_margin_mm).hi));
            if let Some((x0, x1, y0, y1, n)) = cells(&bx, e.raster_cell_mm) {
                if n <= e.max_raster_cells as u64 {
                    b.charge(n * 256, n)?;
                    for x in x0..=x1 {
                        for y in y0..=y1 {
                            if self.cells.len() >= e.max_raster_cells
                                && !self.cells.contains_key(&(x, y))
                            {
                                self.raster_complete = false;
                                break;
                            }
                            let cell = self.cells.entry((x, y)).or_insert_with(|| Cell {
                                bottom: bx.min[2],
                                top: bx.max[2],
                                indices: BTreeMap::new(),
                            });
                            cell.bottom = cell.bottom.min(bx.min[2]);
                            cell.top = cell.top.max(bx.max[2]);
                            cell.indices
                                .entry(height_key(bx.max[2]))
                                .or_default()
                                .push(self.occupied.len());
                        }
                    }
                } else {
                    self.raster_complete = false;
                }
            } else {
                self.raster_complete = false;
            }
        }
        self.occupied.push(o);
        Ok(())
    }
    pub(crate) fn deposit(
        &mut self,
        o: Obstacle,
        path: &d::NativePath,
        end: d::PointMm,
        e: &Envelope,
        b: &mut p::WorkBudget,
    ) -> p::Result<()> {
        let occupied = o
            .bounds
            .expanded(o.uncertainty_mm.map(|v| add(v, e.clearance_margin_mm).hi));
        for fixed in &e.static_obstacles {
            b.charge(0, 1)?;
            if swept_box_intersects(
                &occupied,
                [0.; 3],
                [0.; 3],
                &fixed.bounds.expanded(
                    fixed
                        .uncertainty_mm
                        .map(|v| add(v, e.clearance_margin_mm).hi),
                ),
            ) {
                return Err(p::error(
                    "deposition_static_collision",
                    format!(
                        "Deposited material {} intersects static machine {}",
                        o.id, fixed.id
                    ),
                ));
            }
        }
        let index = self.occupied.len();
        self.insert(o, e, b)?;
        b.charge(path.object_id.len() as u64 * 2 + 192, 1)?;
        self.native
            .insert(index, (path.object_id.clone(), path.stratum.top_z_mm));
        self.last_deposited_end = Some((path.object_id.clone(), path.stratum.top_z_mm, end));
        Ok(())
    }
    fn fast_clear(&self, swept: &BoxMm, e: &Envelope, b: &mut p::WorkBudget) -> p::Result<bool> {
        if !self.raster_complete {
            return Ok(false);
        }
        let Some((x0, x1, y0, y1, n)) = cells(swept, e.raster_cell_mm) else {
            return Ok(false);
        };
        if n > e.max_raster_cells as u64 {
            return Ok(false);
        }
        b.charge(0, n)?;
        for x in x0..=x1 {
            for y in y0..=y1 {
                if self
                    .cells
                    .get(&(x, y))
                    .is_some_and(|cell| cell.top > swept.min[2] && cell.bottom < swept.max[2])
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    // Candidate IDs come from the same outward index as the height fast path.
    // An overlarge/disabled raster falls back to full occupied geometry; never
    // truncate candidate lists to fit a budget.
    fn candidates(
        &self,
        swept: &BoxMm,
        e: &Envelope,
        b: &mut p::WorkBudget,
    ) -> p::Result<BTreeSet<usize>> {
        if self.raster_complete {
            if let Some((x0, x1, y0, y1, n)) = cells(swept, e.raster_cell_mm) {
                if n <= e.max_raster_cells as u64 {
                    b.charge(0, n)?;
                    let mut out = BTreeSet::new();
                    for x in x0..=x1 {
                        for y in y0..=y1 {
                            if let Some(cell) = self.cells.get(&(x, y)) {
                                if cell.top > swept.min[2] && cell.bottom < swept.max[2] {
                                    use std::ops::Bound::{Excluded, Unbounded};
                                    for (_, indices) in cell
                                        .indices
                                        .range((Excluded(height_key(swept.min[2])), Unbounded))
                                    {
                                        b.charge(indices.len() as u64 * 48, indices.len() as u64)?;
                                        for &index in indices {
                                            let obstacle = &self.occupied[index];
                                            let bottom = sub(
                                                obstacle.bounds.min[2],
                                                add(
                                                    obstacle.uncertainty_mm[2],
                                                    e.clearance_margin_mm,
                                                )
                                                .hi,
                                            )
                                            .lo;
                                            if bottom < swept.max[2] {
                                                out.insert(index);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return Ok(out);
                }
            }
        }
        b.charge(self.occupied.len() as u64 * 48, self.occupied.len() as u64)?;
        Ok((0..self.occupied.len()).collect())
    }
    pub(crate) fn crossing_count(
        &self,
        a: d::PointMm,
        z: d::PointMm,
        e: &Envelope,
        b: &mut p::WorkBudget,
    ) -> p::Result<usize> {
        let bounds = BoxMm {
            min: [
                a.0[0].min(z.0[0]),
                a.0[1].min(z.0[1]),
                a.0[2].min(z.0[2]).next_down(),
            ],
            max: [
                a.0[0].max(z.0[0]),
                a.0[1].max(z.0[1]),
                a.0[2].max(z.0[2]).next_up(),
            ],
        };
        b.temporary(|b| {
            let candidates = self.candidates(&bounds, e, b)?;
            let mut count = 0;
            for i in candidates {
                let o = &self.occupied[i];
                b.charge(0, 1)?;
                if bounds.min[0] <= o.bounds.max[0]
                    && bounds.max[0] >= o.bounds.min[0]
                    && bounds.min[1] <= o.bounds.max[1]
                    && bounds.max[1] >= o.bounds.min[1]
                {
                    count += 1;
                }
            }
            Ok((count, 0))
        })
    }
    pub(crate) fn clear_native(
        &self,
        start: d::PointMm,
        end: d::PointMm,
        profile: &ScheduleProfile,
        target: Option<&d::NativePath>,
        travel: bool,
        b: &mut p::WorkBudget,
    ) -> p::Result<bool> {
        b.temporary(|b| {
            let checked = self.check_native(start, end, profile, target, travel, b)?;
            Ok((checked.iter().all(|w| w.clear), 0))
        })
    }
    pub(crate) fn check_native(
        &self,
        start: d::PointMm,
        end: d::PointMm,
        profile: &ScheduleProfile,
        target: Option<&d::NativePath>,
        travel: bool,
        b: &mut p::WorkBudget,
    ) -> p::Result<Vec<ClearanceWitness>> {
        self.check_inner(
            start,
            end,
            &profile.envelope,
            &profile.protected_surfaces,
            travel,
            profile.nozzle_tip_contact_component.as_deref(),
            profile.designed_tip_contact_max_z_mm,
            target,
            b,
        )
    }
    pub(crate) fn check(
        &self,
        start: d::PointMm,
        end: d::PointMm,
        e: &Envelope,
        protected: &[Obstacle],
        travel: bool,
        b: &mut p::WorkBudget,
    ) -> p::Result<Vec<ClearanceWitness>> {
        self.check_inner(start, end, e, protected, travel, None, 0., None, b)
    }
    fn check_inner(
        &self,
        start: d::PointMm,
        end: d::PointMm,
        e: &Envelope,
        protected: &[Obstacle],
        travel: bool,
        contact_component: Option<&str>,
        max_contact_z_mm: f64,
        target: Option<&d::NativePath>,
        b: &mut p::WorkBudget,
    ) -> p::Result<Vec<ClearanceWitness>> {
        if !e.nozzle_reach.contains(start) || !e.nozzle_reach.contains(end) {
            return Err(p::error(
                "nozzle_reach",
                "A complete motion leaves the convex nozzle reach domain",
            ));
        }
        b.charge(e.components.len() as u64 * 512, 1)?;
        let mut result = Vec::new();
        for c in &e.components {
            b.metadata(&c.id)?;
            b.metadata(&e.qualification)?;
            let bx = local_box(c, e.clearance_margin_mm);
            let a = offset(c, start);
            let z = offset(c, end);
            let at = bx.translated(a);
            let to = bx.translated(z);
            let swept = BoxMm {
                min: std::array::from_fn(|i| at.min[i].min(to.min[i])),
                max: std::array::from_fn(|i| at.max[i].max(to.max[i])),
            };
            let mut collided = None;
            for o in
                e.static_obstacles
                    .iter()
                    .chain(if travel { protected.iter() } else { [].iter() })
            {
                b.charge(0, 1)?;
                if swept_box_intersects(
                    &bx,
                    a,
                    z,
                    &o.bounds
                        .expanded(o.uncertainty_mm.map(|v| add(v, e.clearance_margin_mm).hi)),
                ) {
                    b.charge(o.id.len() as u64, 0)?;
                    collided = Some(o.id.clone());
                    break;
                }
            }
            let mut method = "continuous_minkowski_box_sweep";
            if collided.is_none() {
                if self.fast_clear(&swept, e, b)? {
                    method = "outward_complete_height_raster";
                } else {
                    collided = b.temporary(|b| {
                        let mut hit = None;
                        for index in self.candidates(&swept, e, b)? {
                            let o = &self.occupied[index];
                            b.charge(0, 1)?;
                            let mut head = bx.clone();
                            let mut occupied = o.bounds.expanded(
                                o.uncertainty_mm.map(|v| add(v, e.clearance_margin_mm).hi),
                            );
                            if contact_component == Some(c.id.as_str())
                                && c.kind == ComponentKind::Nozzle
                            {
                                if let Some((object, top)) = self.native.get(&index) {
                                    let rigid = rigid_box(c);
                                    let on_plane =
                                        rigid.min[2] == 0. && start.0[2].min(end.0[2]) == *top;
                                    let vertical = start.0[0] == end.0[0] && start.0[1] == end.0[1];
                                    let intended = target.is_some_and(|path| {
                                        path.object_id == *object
                                            && path.stratum.top_z_mm == *top
                                            && ((!travel && start.0[2] == *top && end.0[2] == *top)
                                                || (travel && vertical && end == path.points[0]))
                                    }) || (travel
                                        && vertical
                                        && self.last_deposited_end.as_ref().is_some_and(
                                            |(id, z, p)| {
                                                id == object
                                                    && z == top
                                                    && *p == start
                                                    && end.0[2] >= *top
                                            },
                                        ));
                                    // Exact nominal tip-plane tangency only.
                                    // X/Y uncertainty, lower material faces, all
                                    // other beads and every other head part stay
                                    // fully expanded. No nominal penetration is
                                    // erased and no caller obstacle can opt in.
                                    if on_plane && intended {
                                        method =
                                            "bounded_designed_nozzle_tip_contact_current_stratum";
                                        // Spend ONE total Z allowance on the
                                        // two opposing expanded contact faces.
                                        // Outward subtraction retains all
                                        // uncertainty above that allowance,
                                        // including nozzle-side interference.
                                        let head_cost = (-head.min[2]).max(0.);
                                        let remaining = if head_cost <= max_contact_z_mm {
                                            head.min[2] = 0.;
                                            sub(max_contact_z_mm, head_cost).lo.max(0.)
                                        } else {
                                            head.min[2] = add(head.min[2], max_contact_z_mm).lo;
                                            0.
                                        };
                                        let material_cost =
                                            sub(occupied.max[2], o.bounds.max[2]).hi;
                                        if material_cost <= remaining {
                                            occupied.max[2] = o.bounds.max[2];
                                        } else {
                                            occupied.max[2] = sub(occupied.max[2], remaining).hi;
                                        }
                                    }
                                }
                            }
                            if swept_box_intersects(&head, a, z, &occupied) {
                                b.charge(o.id.len() as u64, 0)?;
                                hit = Some(o.id.clone());
                                break;
                            }
                        }
                        let retained = hit.as_ref().map_or(0, |id| id.capacity() as u64);
                        Ok((hit, retained))
                    })?;
                }
            }
            result.push(ClearanceWitness {
                qualification: e.qualification.clone(),
                component: c.id.clone(),
                clear: collided.is_none(),
                obstacle: collided,
                method: method.into(),
            });
        }
        Ok(result)
    }
}
/// Public algorithm comparison boundary; all input geometry is checked. Q2
/// qualification is deliberately not established by this standalone predicate.
pub fn check_motion(
    envelope: &Envelope,
    prior: &[Obstacle],
    protected: &[Obstacle],
    start: d::PointMm,
    end: d::PointMm,
    travel: bool,
    b: &mut p::WorkBudget,
) -> p::Result<Vec<ClearanceWitness>> {
    envelope.validate()?;
    if prior.iter().chain(protected).any(|o| !obstacle_valid(o)) {
        return Err(p::error(
            "invalid_obstacle",
            "Invalid occupied/protected box",
        ));
    }
    let mut scene = Scene::new(envelope, b)?;
    for o in prior {
        scene.insert(o.clone(), envelope, b)?;
    }
    scene.check(start, end, envelope, protected, travel, b)
}
pub(super) fn span_box(a: d::PointMm, z: d::PointMm, width: f64, height: f64) -> BoxMm {
    let r = width / 2.;
    BoxMm {
        min: [
            sub(a.0[0].min(z.0[0]), r).lo,
            sub(a.0[1].min(z.0[1]), r).lo,
            sub(a.0[2].min(z.0[2]), height).lo,
        ],
        max: [
            add(a.0[0].max(z.0[0]), r).hi,
            add(a.0[1].max(z.0[1]), r).hi,
            a.0[2].max(z.0[2]),
        ],
    }
}
pub(crate) fn deposited(path: &d::NativePath, span: usize, uncertainty: [f64; 3]) -> Obstacle {
    Obstacle {
        id: format!("{}/span/{span}", path.id),
        bounds: span_box(
            path.points[span],
            path.points[span + 1],
            path.bead.width_mm,
            path.bead.height_mm,
        ),
        uncertainty_mm: uncertainty,
    }
}
