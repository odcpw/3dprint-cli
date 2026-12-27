use super::clearance::{Scene, deposited};
use super::*;
use crate::native_foundation as f;
use std::collections::{BTreeMap, BTreeSet};

impl ScheduleProfile {
    pub(crate) fn validate(&self) -> p::Result<()> {
        self.envelope.validate()?;
        if self
            .nozzle_tip_contact_component
            .as_ref()
            .is_some_and(|id| {
                !self
                    .envelope
                    .components
                    .iter()
                    .any(|c| &c.id == id && c.kind == ComponentKind::Nozzle)
            })
        {
            return Err(p::error(
                "invalid_designed_contact",
                "Designed tip contact must identify an actual nozzle component",
            ));
        }
        let m = &self.motion;
        let r = &m.retraction;
        if ![
            m.deposition_feed_mm_s,
            m.travel_feed_mm_s,
            m.minimum_deposition_feed_mm_s,
            m.acceleration_mm_s2,
            m.max_volumetric_mm3_s,
            r.retract_feed_mm_s,
            r.recover_feed_mm_s,
        ]
        .into_iter()
        .all(positive)
            || m.path_feed_overrides_mm_s.values().any(|v| !positive(*v))
            || !m
                .max_axis_feed_mm_s
                .into_iter()
                .chain(m.max_axis_acceleration_mm_s2)
                .all(positive)
            || ![
                m.square_corner_velocity_mm_s,
                m.minimum_layer_time_s,
                r.minimum_xy_travel_mm,
                r.length_mm,
                m.max_width_change_without_stop_mm,
                self.travel_crossing_cost_s,
                self.designed_tip_contact_max_z_mm,
            ]
            .into_iter()
            .all(nonnegative)
            || !m.minimum_cruise_ratio.is_finite()
            || !(0. ..1.).contains(&m.minimum_cruise_ratio)
            || !m.duration_uncertainty_fraction.is_finite()
            || !(0. ..1.).contains(&m.duration_uncertainty_fraction)
            || m.minimum_deposition_feed_mm_s > m.deposition_feed_mm_s
            || !self.envelope.nozzle_reach.contains(self.initial_position)
            || !self.envelope.nozzle_reach.contains(self.cooling_park)
            || self.max_attempts == 0
            || self.max_attempts > 64
            || self.lift_heights_mm.iter().any(|x| !positive(*x))
            || self
                .avoidance_xy_mm
                .iter()
                .flatten()
                .any(|x| !x.is_finite())
            || self
                .protected_surfaces
                .iter()
                .any(|o| !o.bounds.valid() || !o.uncertainty_mm.into_iter().all(nonnegative))
        {
            return Err(p::error(
                "invalid_schedule_policy",
                "Finite bounded process, route, retraction, timing and search policy required",
            ));
        }
        Ok(())
    }
}
fn base_event() -> d::Event {
    d::Event {
        id: String::new(),
        source_line: None,
        raw_command: None,
        kind: d::EventKind::Motion,
        timing: d::Timing::Motion { duration_s: None },
        tool: Some(0),
        object_id: None,
        donor_object: None,
        donor_role: None,
        extrusion_role: d::ExtrusionRole::Auxiliary,
        layer: 0,
        stratum: None,
        material_id: None,
        profile: d::LocalProfile::default(),
        feed_mm_s: None,
        volumes: d::Volumes::default(),
        spans: vec![],
        geometry_status: d::GeometryStatus::NotApplicable,
        execution_uncertain: false,
        diagnostics: vec![],
    }
}
pub(super) fn control(command: &str, kind: d::EventKind, timing: d::Timing) -> d::Event {
    let mut e = base_event();
    e.raw_command = Some(command.into());
    e.kind = kind;
    e.timing = timing;
    e.volumes = d::Volumes {
        desired_mm3: Some(0.),
        commanded_mm3: Some(0.),
        deposited_command_mm3: Some(0.),
        simulated_delivered_mm3: None,
    };
    e
}
fn barrier() -> d::Event {
    control(
        "M400",
        d::EventKind::Wait {
            condition: "planner_queue_empty".into(),
        },
        d::Timing::Barrier {
            reason: "queue drain before bounded process boundary".into(),
            duration_s: Some(0.),
        },
    )
}
fn extruder(delta: f64, feed: f64) -> d::Event {
    let mut e = base_event();
    e.kind = d::EventKind::Extruder {
        filament_delta_mm: Some(delta),
        recovered_mm: Some(delta.max(0.)),
    };
    e.raw_command = Some(format!("G1 E{delta:.9} F{:.6}", feed * 60.));
    e.feed_mm_s = Some(feed);
    e.volumes.desired_mm3 = Some(0.);
    e.volumes.deposited_command_mm3 = Some(0.);
    e
}
pub(crate) fn command_feed(
    m: &MotionPolicy,
    a: d::PointMm,
    z: d::PointMm,
    desired: f64,
) -> p::Result<f64> {
    let length = distance(a, z);
    if !positive(length) {
        return Err(p::error(
            "zero_length_motion",
            "Native schedule does not admit zero-length deposition segments",
        ));
    }
    let mut cap = desired;
    let emitted = |p: d::PointMm| d::PointMm(p.0.map(|v| format!("{v:.6}").parse().unwrap()));
    let rounded = (emitted(a), emitted(z));
    if !positive(distance(rounded.0, rounded.1)) {
        return Err(p::error(
            "motion_resolution",
            "A native segment disappears at emitted XYZ resolution",
        ));
    }
    // Both the immutable nominal route and the actual six-decimal emitted
    // route obey the axis caps. This is a bound, never formatter slack.
    for (a, z) in [(a, z), rounded] {
        let length = distance(a, z);
        for k in 0..3 {
            let v = (z.0[k] - a.0[k]).abs() / length;
            if v > 0. {
                cap = cap.min(m.max_axis_feed_mm_s[k] / v);
            }
        }
    }
    let mut feed = emitted_feed(cap)?;
    for _ in 0..4 {
        let parsed_feed = format!("{:.6}", feed * 60.).parse::<f64>().unwrap() / 60.;
        let valid = [(a, z), rounded].into_iter().all(|(a, z)| {
            let length = distance(a, z);
            (0..3).all(|k| {
                feed.max(parsed_feed) * (z.0[k] - a.0[k]).abs() / length <= m.max_axis_feed_mm_s[k]
            })
        });
        if valid && positive(feed) {
            return Ok(feed);
        }
        feed = emitted_feed(feed - 1. / 60_000_000.)?;
    }
    Err(p::error(
        "motion_limit",
        "No positive emitted feed satisfies actual rounded axis limits",
    ))
}
pub(crate) fn emitted_feed(cap: f64) -> p::Result<f64> {
    crate::lowering::quantized_feed_mm_s(cap).map_err(|e| p::error(&e.code, e.message))
}
struct Builder<'a> {
    profile: &'a ScheduleProfile,
    scene: Scene,
    events: Vec<d::Event>,
    origins: Vec<EventOrigin>,
    clearance: Vec<CheckedMotion>,
    position: d::PointMm,
    travel_mm: f64,
    crossings: usize,
    layer: usize,
    retracted_mm: f64,
}
impl<'a> Builder<'a> {
    fn push(
        &mut self,
        mut e: d::Event,
        id: &str,
        span: Option<usize>,
        l: &d::Limits,
        b: &mut p::WorkBudget,
    ) -> p::Result<()> {
        if self.events.len() >= l.max_events {
            return Err(p::error(
                "resource_budget",
                "Scheduled action budget exhausted",
            ));
        }
        // Admit the ID/origin construction and Vec slack before allocating.
        b.charge(id.len() as u64 + 128, 1)?;
        e.id = format!("fs07-{:08}", self.events.len());
        e.layer = self.layer;
        let origin = EventOrigin {
            path_id: id.into(),
            span_index: span,
        };
        // The escaping bound must include the FINAL event identity/layer and
        // the complete origin, not just its one-times string length.
        b.metadata(&e)?;
        b.metadata(&origin)?;
        self.events.push(e);
        self.origins.push(origin);
        Ok(())
    }
    fn travel(
        &mut self,
        route: &[d::PointMm],
        id: &str,
        new_layer: bool,
        cooling: bool,
        target: Option<&d::NativePath>,
        l: &d::Limits,
        b: &mut p::WorkBudget,
    ) -> p::Result<()> {
        let policy = self.profile;
        let r = &policy.motion.retraction;
        let xy: f64 = route
            .windows(2)
            .map(|w| (w[1].0[0] - w[0].0[0]).hypot(w[1].0[1] - w[0].0[1]))
            .sum();
        if cooling && r.length_mm == 0. {
            return Err(p::error(
                "cooling_retraction",
                "A cooling dwell requires a declared positive held retraction",
            ));
        }
        let retract = self.retracted_mm == 0.
            && r.length_mm > 0.
            && (cooling
                || (route.len() > 1
                    && (xy >= r.minimum_xy_travel_mm || (new_layer && r.on_layer_change))));
        if retract {
            self.push(extruder(-r.length_mm, r.retract_feed_mm_s), id, None, l, b)?;
            self.retracted_mm = r.length_mm;
        }
        for w in route.windows(2) {
            let mut e = base_event();
            e.geometry_status = d::GeometryStatus::Known;
            e.feed_mm_s = Some(command_feed(
                &self.profile.motion,
                w[0],
                w[1],
                self.profile.motion.travel_feed_mm_s,
            )?);
            e.volumes = d::Volumes {
                desired_mm3: Some(0.),
                commanded_mm3: Some(0.),
                deposited_command_mm3: Some(0.),
                simulated_delivered_mm3: None,
            };
            e.spans.push(d::MotionSpan {
                start: w[0],
                end: w[1],
                volumes: e.volumes.clone(),
                memberships: vec![],
            });
            let witnesses = self
                .scene
                .check_native(w[0], w[1], self.profile, target, true, b)?;
            if witnesses.iter().any(|w| !w.clear) {
                return Err(p::error(
                    "clearance_collision",
                    format!("Travel to {id} intersects occupied/protected/machine geometry"),
                ));
            }
            b.charge(256, 1)?;
            let motion = CheckedMotion {
                event_id: format!("fs07-{:08}", self.events.len()),
                start: w[0],
                end: w[1],
                witnesses,
            };
            b.metadata(&motion)?;
            self.clearance.push(motion);
            self.travel_mm += distance(w[0], w[1]);
            self.crossings += crossings(w[0], w[1], &self.scene, self.profile, b)?;
            self.push(e, id, None, l, b)?;
            self.position = w[1];
        }
        Ok(())
    }
    fn recover(&mut self, id: &str, l: &d::Limits, b: &mut p::WorkBudget) -> p::Result<()> {
        if self.retracted_mm > 0. {
            self.push(
                extruder(
                    self.retracted_mm,
                    self.profile.motion.retraction.recover_feed_mm_s,
                ),
                id,
                None,
                l,
                b,
            )?;
            self.retracted_mm = 0.;
        }
        Ok(())
    }
}
fn crossings(
    a: d::PointMm,
    z: d::PointMm,
    scene: &Scene,
    profile: &ScheduleProfile,
    b: &mut p::WorkBudget,
) -> p::Result<usize> {
    scene.crossing_count(a, z, &profile.envelope, b)
}
fn route(
    a: d::PointMm,
    z: d::PointMm,
    scene: &Scene,
    profile: &ScheduleProfile,
    target: Option<&d::NativePath>,
    b: &mut p::WorkBudget,
) -> p::Result<Option<(Vec<d::PointMm>, f64)>> {
    b.temporary(|b| {
        b.charge(128, 1)?;
        let result = route_inner(a, z, scene, profile, target, b)?;
        let retained = result.as_ref().map_or(0, |(route, _)| {
            route.capacity() as u64 * std::mem::size_of::<d::PointMm>() as u64
        });
        Ok((result, retained))
    })
}
fn route_inner(
    a: d::PointMm,
    z: d::PointMm,
    scene: &Scene,
    profile: &ScheduleProfile,
    target: Option<&d::NativePath>,
    b: &mut p::WorkBudget,
) -> p::Result<Option<(Vec<d::PointMm>, f64)>> {
    if a == z {
        let clear = scene.clear_native(a, z, profile, target, true, b)?;
        return Ok(clear.then(|| (vec![a], 0.)));
    }
    let n = 2usize
        .checked_add(profile.lift_heights_mm.len())
        .and_then(|n| n.checked_mul(profile.avoidance_xy_mm.len() + 1))
        .ok_or_else(|| p::error("resource_budget", "Route bound overflow"))?;
    b.charge(n as u64 * 512, 1)?;
    let mut alternatives = vec![vec![a, z]];
    for xy in &profile.avoidance_xy_mm {
        alternatives.push(vec![a, d::PointMm([xy[0], xy[1], a.0[2].max(z.0[2])]), z]);
    }
    for lift in &profile.lift_heights_mm {
        let h = a.0[2].max(z.0[2]) + lift;
        let up = d::PointMm([a.0[0], a.0[1], h]);
        let down = d::PointMm([z.0[0], z.0[1], h]);
        alternatives.push(vec![a, up, down, z]);
        for xy in &profile.avoidance_xy_mm {
            alternatives.push(vec![a, up, d::PointMm([xy[0], xy[1], h]), down, z]);
        }
    }
    let mut best: Option<(Vec<d::PointMm>, f64)> = None;
    for mut r in alternatives {
        r.dedup();
        let mut score = 0.;
        let mut clear = true;
        for w in r.windows(2) {
            if !profile.envelope.nozzle_reach.contains(w[0])
                || !profile.envelope.nozzle_reach.contains(w[1])
            {
                clear = false;
                break;
            }
            if !scene.clear_native(w[0], w[1], profile, target, true, b)? {
                clear = false;
                break;
            }
            score += distance(w[0], w[1])
                / command_feed(&profile.motion, w[0], w[1], profile.motion.travel_feed_mm_s)?
                + crossings(w[0], w[1], scene, profile, b)? as f64 * profile.travel_crossing_cost_s;
        }
        if clear && best.as_ref().is_none_or(|(_, v)| score < *v) {
            best = Some((r, score));
        }
    }
    Ok(best)
}
fn finish_layer(
    build: &mut Builder<'_>,
    start: usize,
    z: f64,
    id: &str,
    minimum_time_required: bool,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<LayerTiming> {
    build.push(barrier(), id, None, l, b)?;
    let mut timed =
        super::timing::time_event_bounds(&build.events[start..], &build.profile.motion, b)?;
    let uncertainty = build.profile.motion.duration_uncertainty_fraction;
    if minimum_time_required
        && timed.cooling_lower_s(uncertainty) < build.profile.motion.minimum_layer_time_s
    {
        let Some((r, _)) = route(
            build.position,
            build.profile.cooling_park,
            &build.scene,
            build.profile,
            None,
            b,
        )?
        else {
            return Err(p::error(
                "cooling_park_unreachable",
                "Minimum layer time needs a completely checked safe wait position",
            ));
        };
        build.travel(&r, id, false, true, None, l, b)?;
        build.push(barrier(), id, None, l, b)?;
        timed = super::timing::time_event_bounds(&build.events[start..], &build.profile.motion, b)?;
    }
    let lower = timed.cooling_lower_s(uncertainty);
    let (millis, seconds) = if minimum_time_required {
        super::timing::cooling_wait(build.profile.motion.minimum_layer_time_s, lower)?
    } else {
        (0., 0.)
    };
    if seconds > 0. {
        build.push(
            control(
                &format!("G4 P{millis:.0}"),
                d::EventKind::Wait {
                    condition: "minimum layer cooling interval".into(),
                },
                d::Timing::Dwell { seconds },
            ),
            id,
            None,
            l,
            b,
        )?;
    }
    let timing = LayerTiming {
        top_z_mm: z,
        minimum_time_required,
        nominal_motion_s: timed.nominal_s,
        modeled_lower_bound_s: lower,
        wait_s: seconds,
    };
    b.metadata(&timing)?;
    b.charge(16, 0)?; // one array separator in the common 16x typed bound
    Ok(timing)
}
fn prerequisites(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    b: &mut p::WorkBudget,
) -> p::Result<BTreeMap<String, BTreeSet<String>>> {
    b.charge(
        plan.paths.len() as u64 * 512 + foundation.dependencies.len() as u64 * 512,
        1,
    )?;
    let mut deps: BTreeMap<_, BTreeSet<_>> = plan
        .paths
        .keys()
        .map(|id| (id.clone(), BTreeSet::new()))
        .collect();
    for e in plan.dependencies.iter().chain(&foundation.dependencies) {
        if !plan.paths.contains_key(&e.before) || !plan.paths.contains_key(&e.after) {
            return Err(p::error(
                "invalid_dependency",
                "Foundation edge refers to absent geometry",
            ));
        }
        deps.get_mut(&e.after).unwrap().insert(e.before.clone());
    }
    Ok(deps)
}
// Ready-path references and all rejected routes die within this selection.
// The chosen native path is borrowed; only the chosen route's actual capacity
// escapes. Work, predicate failures and cancellation are never refunded.
fn select_path<'a>(
    plan: &'a d::DepositionPlan,
    deps: &BTreeMap<String, BTreeSet<String>>,
    done: &BTreeSet<String>,
    z: f64,
    position: d::PointMm,
    scene: &Scene,
    profile: &ScheduleProfile,
    attempt: usize,
    b: &mut p::WorkBudget,
) -> p::Result<(&'a d::NativePath, Vec<d::PointMm>)> {
    b.temporary(|b| {
        b.charge(plan.paths.len() as u64 * 8, plan.paths.len() as u64)?;
        let ready: Vec<_> = plan
            .paths
            .values()
            .filter(|p| !done.contains(&p.id) && deps[&p.id].iter().all(|d| done.contains(d)))
            .collect();
        let mut selected: Option<(&d::NativePath, Vec<d::PointMm>, f64)> = None;
        for path in ready.into_iter().filter(|p| p.stratum.top_z_mm == z) {
            if let Some((r, cost)) = route(position, path.points[0], scene, profile, Some(path), b)?
            {
                // Check all deposition spans, including already deposited prefix
                // in the same path when it is actually appended below.
                let mut clear = true;
                for span in path.points.windows(2) {
                    if !scene.clear_native(span[0], span[1], profile, Some(path), false, b)? {
                        clear = false;
                        break;
                    }
                }
                if !clear {
                    continue;
                }
                let score = if attempt % 3 == 0 {
                    cost
                } else if attempt % 3 == 1 {
                    0.
                } else {
                    distance(profile.cooling_park, path.points[0])
                };
                if selected
                    .as_ref()
                    .is_none_or(|(old, _, v)| score.total_cmp(v).then(path.id.cmp(&old.id)).is_lt())
                {
                    selected = Some((path, r, score));
                }
            }
        }
        let Some((path, r, _)) = selected else {
            return Err(p::error(
                "no_feasible_path",
                "Every ready path is blocked by full-head, occupied, protected or machine geometry",
            ));
        };
        let retained = r.capacity() as u64 * std::mem::size_of::<d::PointMm>() as u64;
        Ok(((path, r), retained))
    })
}
fn attempt(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    profile: &ScheduleProfile,
    attempt: usize,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<NativeSchedule> {
    // Search workspace dies inside attempt_body before whole-stream timing.
    // This outer scope drops only later construction scratch before the final
    // canonical hash; every escaped candidate field remains reserved.
    let mut result = b.temporary(|b| {
        let candidate = attempt_body(plan, foundation, profile, attempt, l, b)?;
        let retained = retained_bytes(&candidate, b)?;
        // This is a measurement of the already allocated result, not another
        // clone. All construction allocations have been reserved above. The
        // temporary boundary checks retained <= charged before refunding only
        // the dead workspace, then retains the complete output bound. Charging
        // it here again would count a second candidate which does not exist.
        Ok((candidate, retained))
    })?;
    // attempt_body times completed events after dropping the collision scene
    // and before allocating the separate immutable intent/foundation copies.
    // The outer lifetime retains count * 16 typed metadata. The inner count
    // saw an empty sha256; reserve the 64-byte digest's typed expansion before
    // it is added. hash() separately reserves its actual String/scratch. Keep
    // this after attempt_body's scene/dependency workspace has been released.
    b.charge(64 * 16, 0)?;
    result.sha256 = hash(&result, b)?;
    Ok(result)
}
#[derive(Debug, Serialize)]
struct ConstructedPaths {
    events: Vec<d::Event>,
    origins: Vec<EventOrigin>,
    clearance: Vec<CheckedMotion>,
    layers: Vec<LayerTiming>,
    order: Vec<String>,
    travel_mm: f64,
    crossings: usize,
}
fn construct_paths(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    profile: &ScheduleProfile,
    attempt: usize,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<ConstructedPaths> {
    b.temporary(|b| {
        let paths = construct_paths_inner(plan, foundation, profile, attempt, l, b)?;
        let retained = retained_bytes(&paths, b)?;
        Ok((paths, retained))
    })
}
fn construct_paths_inner(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    profile: &ScheduleProfile,
    attempt: usize,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<ConstructedPaths> {
    b.charge(plan.paths.len() as u64 * 1024, 1)?;
    // Fixed keys, vector delimiters and final scalars for ConstructedPaths.
    b.charge(256 * 16, 0)?;
    let deps = prerequisites(plan, foundation, b)?;
    let mut build = Builder {
        profile,
        scene: super::startup::scene(profile, l, b)?,
        events: vec![],
        origins: vec![],
        clearance: vec![],
        position: profile.initial_position,
        travel_mm: 0.,
        crossings: 0,
        layer: 0,
        retracted_mm: 0.,
    };
    let accel = super::timing::acceleration(&profile.motion);
    build.push(
        control(
            &format!("M204 S{accel:.6}"),
            d::EventKind::State {
                command: "M204".into(),
                parameters: BTreeMap::from([("S".into(), accel)]),
                raw_arguments: format!("S{accel:.6}"),
            },
            d::Timing::OrderedState,
        ),
        "",
        None,
        l,
        b,
    )?;
    let mut order = Vec::new();
    let mut done = BTreeSet::new();
    let mut layers = Vec::new();
    let mut layer_z = None;
    let mut layer_start = build.events.len();
    let mut last_id = String::new();
    let mut last_width: Option<f64> = None;
    let mut fans = BTreeMap::new();
    while done.len() < plan.paths.len() {
        // Find the next stratum without retaining a ready-list allocation
        // across finish_layer. Selection below scans in the same map order.
        b.charge(0, plan.paths.len() as u64)?;
        let z = plan
            .paths
            .values()
            .filter(|p| !done.contains(&p.id) && deps[&p.id].iter().all(|d| done.contains(d)))
            .map(|p| p.stratum.top_z_mm)
            .min_by(f64::total_cmp)
            .ok_or_else(|| {
                p::error(
                    "dependency_cycle",
                    "No remaining path has satisfied prerequisites",
                )
            })?;
        if layer_z.is_some_and(|old| z < old) {
            return Err(p::error(
                "descending_dependency",
                "Layerwise schedule cannot satisfy descending dependencies",
            ));
        }
        if layer_z != Some(z) {
            if let Some(old) = layer_z {
                layers.push(finish_layer(
                    &mut build,
                    layer_start,
                    old,
                    &last_id,
                    true,
                    l,
                    b,
                )?);
            }
            layer_z = Some(z);
            build.layer += 1;
            layer_start = build.events.len();
            if let Some(operating) = &profile.operating_policy {
                for (channel, fraction) in operating.fans.for_layer(build.layer) {
                    if fans.insert(channel, fraction) != Some(fraction) {
                        build.push(
                            control(
                                &format!("M106 P{channel} S{:.9}", fraction * 255.),
                                d::EventKind::Fan { channel, fraction },
                                d::Timing::OrderedState,
                            ),
                            "",
                            None,
                            l,
                            b,
                        )?;
                    }
                }
            }
        }
        let (path, r) = select_path(
            plan,
            &deps,
            &done,
            z,
            build.position,
            &build.scene,
            profile,
            attempt,
            b,
        )?;
        let first_in_layer = last_id.is_empty() || plan.paths[&last_id].stratum.top_z_mm != z;
        build.travel(&r, &path.id, first_in_layer, false, Some(path), l, b)?;
        build.recover(&path.id, l, b)?;
        if last_width.is_some_and(|w| {
            (w - path.bead.width_mm).abs() > profile.motion.max_width_change_without_stop_mm
        }) {
            build.push(barrier(), &path.id, None, l, b)?;
        }
        // Existing native event constructor is private; derive it from the
        // validated common SchedulePlan ONCE at completion, then use identical
        // span/profile metadata here by this non-mutating source projection.
        let area = d::bead_area(&path.bead).map_err(|e| p::error(&e.code, e.message))?;
        let requested = profile
            .motion
            .path_feed_overrides_mm_s
            .get(&path.id)
            .copied()
            .unwrap_or(profile.motion.deposition_feed_mm_s);
        let cap = requested.min(profile.motion.max_volumetric_mm3_s / area);
        for (index, points) in path.points.windows(2).enumerate() {
            let speed = if profile.operating_policy.is_some() {
                // Source producer has quantized once and bounded every span.
                // Check without replacing an already timed command value.
                if emitted_feed(requested)? != requested
                    || command_feed(&profile.motion, points[0], points[1], cap)? != requested
                {
                    return Err(p::error(
                        "native_process_feed",
                        "Resolved command feed is absent, off-grid or no longer fits its span limits",
                    ));
                }
                requested
            } else {
                command_feed(&profile.motion, points[0], points[1], cap)?
            };
            if speed < profile.motion.minimum_deposition_feed_mm_s {
                return Err(p::error(
                    "process_feed_conflict",
                    "Volumetric/axis cap is below permitted minimum deposition feed",
                ));
            }
            let witnesses =
                build
                    .scene
                    .check_native(points[0], points[1], profile, Some(path), false, b)?;
            if witnesses.iter().any(|w| !w.clear) {
                return Err(p::error(
                    "deposition_collision",
                    format!("Path {} collides with prior deposited prefix", path.id),
                ));
            }
            let annotation = |value_mm, kind, key: &str| d::DimensionAnnotation {
                value_mm,
                kind,
                source_line: 0,
                source_key: key.into(),
            };
            let mut e = base_event();
            e.object_id = Some(path.object_id.clone());
            e.material_id = Some(path.material_id.clone());
            e.tool = Some(path.tool);
            e.extrusion_role = path.role.clone();
            e.stratum = Some(path.stratum.clone());
            e.geometry_status = d::GeometryStatus::Known;
            e.feed_mm_s = Some(speed);
            e.profile = d::LocalProfile {
                width: Some(annotation(
                    path.bead.width_mm,
                    d::DimensionKind::DesiredWidth,
                    "native_desired_width",
                )),
                extrusion_height: Some(annotation(
                    path.bead.height_mm,
                    d::DimensionKind::DesiredExtrusionHeight,
                    "native_desired_height",
                )),
                stratum_height: Some(annotation(
                    path.stratum.height_mm,
                    d::DimensionKind::PlannedStratumHeight,
                    "native_stratum_height",
                )),
            };
            e.volumes.desired_mm3 = Some(distance(points[0], points[1]) * area);
            e.spans = vec![d::MotionSpan {
                start: points[0],
                end: points[1],
                volumes: e.volumes.clone(),
                memberships: path.memberships[index].clone(),
            }];
            b.charge(256, 1)?;
            let motion = CheckedMotion {
                event_id: format!("fs07-{:08}", build.events.len()),
                start: points[0],
                end: points[1],
                witnesses,
            };
            b.metadata(&motion)?;
            build.clearance.push(motion);
            build.push(e, &path.id, Some(index), l, b)?;
            build.scene.deposit(
                deposited(path, index, profile.envelope.deposited_uncertainty_mm),
                path,
                points[1],
                &profile.envelope,
                b,
            )?;
            build.position = points[1];
        }
        b.charge(path.id.len() as u64 * 3 + 128, 1)?;
        // The order survives the search scope until ScheduledPlan is built.
        b.metadata(&path.id)?;
        order.push(path.id.clone());
        done.insert(path.id.clone());
        last_id = path.id.clone();
        last_width = Some(path.bead.width_mm);
    }
    if let Some(z) = layer_z {
        layers.push(finish_layer(
            &mut build,
            layer_start,
            z,
            &last_id,
            false,
            l,
            b,
        )?);
    }
    // Moving only these fields destroys the occupied scene, dependency/search
    // maps and fan state before construct_paths releases their reservations.
    Ok(ConstructedPaths {
        events: build.events,
        origins: build.origins,
        clearance: build.clearance,
        layers,
        order,
        travel_mm: build.travel_mm,
        crossings: build.crossings,
    })
}
fn attempt_body(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    profile: &ScheduleProfile,
    attempt: usize,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<NativeSchedule> {
    // Collision search no longer needs its occupied geometry or dependency
    // maps. Retain the actual output fields, then admit the distinct immutable
    // intent clone and final schedule without overlapping dead search storage.
    let build = construct_paths(plan, foundation, profile, attempt, l, b)?;
    // Time the same complete ordered events with the same FS09 adapter and
    // unchanged reservations. Its cloned events/prepared/timed stream overlap
    // only the search outputs, never the later immutable source/report clones.
    let nominal_duration_s = time_events(&build.events, &profile.motion, b)?;
    b.metadata(plan)?;
    b.metadata(foundation)?;
    b.metadata(profile)?;
    let schedule = d::ScheduledPlan::from_native(plan, &build.order, l)
        .map_err(|e| p::error(&e.code, e.message))?;
    // metadata(plan) admits the constructor's intent clone. Its distinct
    // per-path Event products also escape and need their own retained bound.
    b.metadata(&schedule.events)?;
    b.metadata(&(&schedule.schema, &schedule.sha256, &schedule.scope))?;
    // ScheduledPlan keys and the native-source enum wrapper occupy <128 JSON
    // bytes, independently of the separately counted intent/events/strings.
    b.charge(16 * 128, 0)?;
    let mut unresolved = vec![
        "Declared unqualified full-head/static-machine geometry only; no measured Q2 or startup/end-macro clearance qualification.".into(),
        // Both current envelope variants are nominal software inputs, with no
        // verified material-deformation allowance. This independent hard fact
        // must survive a future qualified head envelope; model disclosure alone
        // cannot establish that curl/warp/flow stays inside the supplied bounds.
        "deposited_geometry_uncertainty_unqualified: caller-declared material allowance has no physically qualified provenance; controlled nominal scheduling remains available, physical clearance remains unresolved".into(),
    ];
    let scope_disclosures = vec![
        ScopeDisclosure::NominalMotionAndCooling {
            model: "Shared FS09 one-pending motion timing and declared duration uncertainty; nominal timing/cooling does not establish calibrated thermal or pressure history".into(),
            duration_uncertainty_fraction: profile.motion.duration_uncertainty_fraction,
        },
        ScopeDisclosure::NominalDepositedGeometry {
            model: "Outward bead boxes with explicit caller-declared allowance; zero is nominal geometry, not measured curl/warp/flow".into(),
            declared_uncertainty_mm: profile.envelope.deposited_uncertainty_mm,
        },
    ];
    if let Some(startup) = &profile.startup_occupancy {
        unresolved.extend(startup.unresolved.iter().cloned());
    } else {
        unresolved.push(
            "startup_occupied_geometry_unknown: no bound startup source; algorithm-only scene"
                .into(),
        );
    }
    if let Qualification::Unverified { reasons } = &profile.envelope.qualification {
        unresolved.extend(reasons.iter().map(|r| format!("unverified_envelope:{r}")));
    }
    for r in &foundation.model_roots {
        if matches!(r.root, f::ModelRoot::PendingContactProcess { .. }) {
            unresolved.push(format!("contact_process_pending:{}", r.path_id));
        }
    }
    // Admit fixed header strings before constructing them. The remaining
    // top-level keys/schema/scalars use <512 JSON bytes (finite f64 <=24 bytes,
    // usize <=20); variable-length fields are counted separately below/above.
    b.charge(16 * 512, 0)?;
    let implementation_sha256 = implementation_sha256();
    let candidate_sha256 = plan.manufacturing.candidate_sha256().to_owned();
    b.metadata(&(&unresolved, &scope_disclosures))?;
    b.metadata(&(&implementation_sha256, &candidate_sha256))?;
    let result = NativeSchedule {
        schema: "3dp/native-schedule/1".into(),
        sha256: String::new(),
        implementation_sha256,
        candidate_sha256,
        schedule,
        foundation: foundation.clone(),
        profile: profile.clone(),
        events: build.events,
        origins: build.origins,
        clearance: build.clearance,
        layers: build.layers,
        // The existing fixed header/scalar reservation covers this finite f64.
        nominal_duration_s,
        travel_mm: build.travel_mm,
        travel_crossings: build.crossings,
        search_attempt: attempt,
        scope_disclosures,
        unresolved,
    };
    Ok(result)
}
fn admission(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    profile: &ScheduleProfile,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    profile.validate()?;
    if profile
        .motion
        .path_feed_overrides_mm_s
        .keys()
        .any(|id| !plan.paths.contains_key(id))
    {
        return Err(p::error(
            "unknown_process_path",
            "Per-path feed override names missing immutable deposition",
        ));
    }
    if profile.envelope.machine_profile_sha256
        != plan
            .manufacturing
            .profiles()
            .map_err(|e| p::error(&e.code, e.message))?
            .machine
            .profile
            .sha256
    {
        return Err(p::error(
            "machine_identity",
            "Envelope is not bound to this immutable machine input",
        ));
    }
    if let Some(startup) = &profile.startup_occupancy {
        startup.validate(l, b)?;
    }
    f::verify(foundation, plan, l, b)?;
    if let Some(bridge) = &profile.bridge_process {
        bridge.verify_for_schedule(plan, foundation, profile, l, b)?;
    } else if foundation
        .model_roots
        .iter()
        .any(|r| matches!(r.root, f::ModelRoot::PendingBridgeProcess { .. }))
    {
        return Err(p::error(
            "bridge_process_pending",
            "Anchored circular geometry and its descendants require a distinct resolved bridge process",
        ));
    }
    if foundation
        .model_roots
        .iter()
        .any(|r| matches!(r.root, f::ModelRoot::Unsupported { .. }))
        || foundation
            .pins
            .iter()
            .any(|r| matches!(r.root, f::PinRoot::Unsupported { .. }))
    {
        return Err(p::error(
            "unsupported_foundation",
            "Unsupported model/pin deposition cannot become a complete feasible schedule",
        ));
    }
    for path in plan.paths.values() {
        if profile.nozzle_tip_contact_component.is_some()
            && profile.designed_tip_contact_max_z_mm > path.bead.height_mm
        {
            return Err(p::error(
                "invalid_designed_contact",
                "Declared total Z contact allowance exceeds an involved bead height",
            ));
        }
        let known = foundation.model_roots.iter().any(|r| r.path_id == path.id)
            || foundation.pins.iter().any(|r| r.path_id == path.id)
            // Foundation verification replays this exact admitted generation.
            || (plan.auxiliary.is_some()
                && path.role == d::ExtrusionRole::Auxiliary
                && plan.objects.iter().any(|o|
                    o.id == path.object_id && o.role == d::ObjectRole::Auxiliary));
        if !known || path.tool != 0 {
            return Err(p::error(
                "unsupported_path",
                "Every path needs actual foundation proof and supported T0 state",
            ));
        }
    }
    Ok(())
}
fn stop_error(e: &p::PlanarError) -> bool {
    matches!(
        e.code.as_str(),
        "resource_budget" | "cancelled" | "budget_exceeded"
    )
}
/// Deterministic bounded greedy alternatives. A failed/incomplete alternative
/// never replaces a fully checked complete incumbent. Original candidate hashes
/// survive even a stop before admission; no partial schedule is called feasible.
pub fn schedule(
    plan: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    profile: &ScheduleProfile,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<ScheduleOutcome> {
    let mut out = ScheduleOutcome {
        candidate_sha256: plan.manufacturing.candidate_sha256().into(),
        deposition_sha256: plan.sha256.clone(),
        best: None,
        stop: StopReason::DeclaredAlternativesComplete,
        diagnostics: vec![],
    };
    if let Err(e) = admission(plan, foundation, profile, l, b) {
        if stop_error(&e) {
            out.stop = StopReason::Budget;
            out.diagnostics.push(e.to_string());
            return Ok(out);
        }
        return Err(e);
    }
    if let Qualification::Unverified { reasons } = &profile.envelope.qualification {
        // A useful software candidate retains its true unverified scope. It is
        // never relabelled Controlled merely to enter scheduling/lowering.
        out.diagnostics.extend(reasons.iter().cloned());
    }
    // Exact reservation of the sole live incumbent. A candidate's tuple carries
    // the reservation returned by its successful temporary scope; never derive
    // a later refund from a changed/partially dropped value.
    let mut incumbent_bytes = 0;
    for i in 0..profile.max_attempts.min(3) {
        match b.temporary(|b| {
            let candidate = attempt(plan, foundation, profile, i, l, b)?;
            let retained = retained_bytes(&candidate, b)?;
            // attempt already reserves its escaping typed result before the
            // dead scene is released and before hashing. Do not reserve twice.
            Ok(((candidate, retained), retained))
        }) {
            Ok((candidate, candidate_bytes)) => {
                let score = |s: &NativeSchedule| {
                    s.nominal_duration_s
                        + s.travel_crossings as f64 * profile.travel_crossing_cost_s
                };
                if out.best.as_ref().is_none_or(|best| {
                    score(&candidate)
                        .total_cmp(&score(best))
                        .then(candidate.sha256.cmp(&best.sha256))
                        .is_lt()
                }) {
                    // Both complete candidates have fitted simultaneously.
                    // Replace moves the new result; destroy the old heap before
                    // releasing ONLY its recorded retained reservation.
                    if let Some(old) = out.best.replace(candidate) {
                        b.discard_retained(old, incumbent_bytes)?;
                    }
                    incumbent_bytes = candidate_bytes;
                } else {
                    b.discard_retained(candidate, candidate_bytes)?;
                }
            }
            Err(e) if stop_error(&e) => {
                out.stop = StopReason::Budget;
                out.diagnostics.push(e.to_string());
                return Ok(out);
            }
            Err(e) => out.diagnostics.push(format!("attempt {i}: {e}")),
        }
    }
    if profile.max_attempts < 3 {
        out.stop = StopReason::Budget;
        out.diagnostics.push(
            "Deterministic attempt allowance exhausted; complete incumbent retained if present"
                .into(),
        );
    } else if out.best.is_none() {
        out.stop = StopReason::Infeasible;
    } else if matches!(
        profile.envelope.qualification,
        Qualification::Unverified { .. }
    ) {
        out.stop = StopReason::Unqualified;
    }
    Ok(out)
}
/// Semantic replay, not acceptance of a rehashed arbitrary event stream.
pub fn verify(s: &NativeSchedule, l: &d::Limits, b: &mut p::WorkBudget) -> p::Result<()> {
    let d::ScheduleSource::Native { intent } = &s.schedule.source else {
        return Err(p::error(
            "not_native",
            "Native schedule requires native intent",
        ));
    };
    // Replay produces no retained output. Its scene, expected schedule and
    // validation temporaries are dropped before the caller continues lowering.
    // Work, input consumption, time and cancellation remain charged.
    b.temporary(|b| {
        admission(intent, &s.foundation, &s.profile, l, b).map_err(|mut e| { e.message = format!("Native schedule replay admission: {}", e.message); e })?;
        if s.search_attempt >= s.profile.max_attempts.min(3) {
            return Err(p::error(
                "schedule_scope",
                "Only a bounded declared fixed-axis attempt can be reopened",
            ));
        }
        let expected = attempt(intent, &s.foundation, &s.profile, s.search_attempt, l, b).map_err(|mut e| { e.message = format!("Native schedule replay construction: {}", e.message); e })?;
        if expected != *s {
            return Err(p::error(
                "schedule_mismatch",
                "Reopened native geometry, motion, dependencies, policy, clearance or timing changed",
            ));
        }
        Ok(((), 0))
    })
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;

    // The retained schedule is only an input to the route/clearance predicates
    // here. Its old hashes are not accepted as current source/foundation proof;
    // the integration target reopens the complete actual bridge source.
    fn retained_geometry() -> (d::DepositionPlan, ScheduleProfile) {
        #[derive(serde::Deserialize)]
        struct Geometry {
            schedule: NativeSource,
            profile: ScheduleProfile,
        }
        #[derive(serde::Deserialize)]
        struct NativeSource {
            source: d::ScheduleSource,
        }
        let saved: Geometry = serde_json::from_str(include_str!(
            "../../../tests/fixtures/fslicer_canonical/full50-native-schedule.json"
        ))
        .unwrap();
        let d::ScheduleSource::Native { intent } = saved.schedule.source else {
            panic!("retained fixture must have native geometry")
        };
        (*intent, saved.profile)
    }
    fn work() -> p::WorkBudget {
        p::WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 64 * 1024 * 1024,
            wall_time_seconds: 60,
            max_input_bytes: 1024 * 1024,
            max_candidates: 1,
        })
        .unwrap()
    }
    #[test]
    fn completed_path_search_constructs_every_path_and_honours_cancellation() {
        // Use archived geometry/dependencies only: this private allocation test
        // does not accept the saved hashes as current manufacturing proof.
        #[derive(serde::Deserialize)]
        struct Inputs {
            foundation: f::FoundationReport,
        }
        let Inputs { foundation } = serde_json::from_str(include_str!(
            "../../../tests/fixtures/fslicer_canonical/full50-native-schedule.json"
        ))
        .unwrap();
        let (plan, profile) = retained_geometry();
        let limits = d::Limits::default();
        let mut b = work();
        let paths = construct_paths(&plan, &foundation, &profile, 0, &limits, &mut b).unwrap();
        assert_eq!(paths.order.len(), plan.paths.len());
        assert_eq!(paths.events.len(), paths.origins.len());
        assert!(!paths.clearance.is_empty());
        assert!(!paths.layers.is_empty());
        drop(paths);

        let mut cancelled = work();
        cancelled.cancel();
        assert_eq!(
            construct_paths(&plan, &foundation, &profile, 0, &limits, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        // Cancellation stays sticky.
        assert_eq!(cancelled.charge(0, 0).unwrap_err().code, "cancelled");
    }
    #[test]
    fn repeated_selection_picks_the_first_clear_path_in_id_order() {
        let (plan, profile) = retained_geometry();
        let deps = plan
            .paths
            .keys()
            .map(|id| (id.clone(), BTreeSet::new()))
            .collect();
        let done = BTreeSet::new();
        let z = plan
            .paths
            .values()
            .map(|p| p.stratum.top_z_mm)
            .min_by(f64::total_cmp)
            .unwrap();
        let expected = plan
            .paths
            .values()
            .filter(|p| p.stratum.top_z_mm == z)
            .min_by_key(|p| &p.id)
            .unwrap();
        let mut b = work();
        let scene = Scene::new(&profile.envelope, &mut b).unwrap();
        for _ in 0..128 {
            // Attempt 1 selects the first fully clear path in original ID order.
            let (path, route) = select_path(
                &plan,
                &deps,
                &done,
                z,
                profile.initial_position,
                &scene,
                &profile,
                1,
                &mut b,
            )
            .unwrap();
            assert_eq!(path, expected);
            assert_eq!(route.first(), Some(&profile.initial_position));
            assert_eq!(route.last(), path.points.first());
            for points in route.windows(2) {
                assert!(
                    scene
                        .clear_native(points[0], points[1], &profile, Some(path), true, &mut b)
                        .unwrap()
                );
            }
            assert!(!route.is_empty());
        }
    }
    #[test]
    fn blocked_selection_and_cancellation_are_typed_refusals() {
        let (plan, mut profile) = retained_geometry();
        let deps = plan
            .paths
            .keys()
            .map(|id| (id.clone(), BTreeSet::new()))
            .collect();
        let done = BTreeSet::new();
        let z = plan
            .paths
            .values()
            .map(|p| p.stratum.top_z_mm)
            .min_by(f64::total_cmp)
            .unwrap();
        profile.envelope.static_obstacles.push(Obstacle {
            id: "blocked-route".into(),
            bounds: profile.envelope.nozzle_reach.clone(),
            uncertainty_mm: [0.; 3],
        });
        let mut b = work();
        let scene = Scene::new(&profile.envelope, &mut b).unwrap();
        let e = select_path(
            &plan,
            &deps,
            &done,
            z,
            profile.initial_position,
            &scene,
            &profile,
            0,
            &mut b,
        )
        .unwrap_err();
        assert_eq!(e.code, "no_feasible_path");
        b.cancel();
        assert_eq!(
            select_path(
                &plan,
                &deps,
                &done,
                z,
                profile.initial_position,
                &scene,
                &profile,
                0,
                &mut b
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
    }
}
