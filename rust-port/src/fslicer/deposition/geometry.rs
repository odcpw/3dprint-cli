use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn distance(a: PointMm, b: PointMm) -> f64 {
    ((a.0[0] - b.0[0]).powi(2) + (a.0[1] - b.0[1]).powi(2) + (a.0[2] - b.0[2]).powi(2)).sqrt()
}
pub(super) fn valid_point(p: PointMm) -> bool {
    p.0.into_iter().all(finite)
}
fn bounds_valid(b: &BoundsMm) -> bool {
    valid_point(b.min) && valid_point(b.max) && (0..3).all(|i| b.min.0[i] <= b.max.0[i])
}
/// Closed-box line clipping; intervals of zero length do not establish coverage.
fn clip(a: PointMm, b: PointMm, bounds: &BoundsMm) -> Option<(f64, f64)> {
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    for axis in 0..3 {
        let delta = b.0[axis] - a.0[axis];
        if delta == 0.0 {
            if a.0[axis] < bounds.min.0[axis] || a.0[axis] > bounds.max.0[axis] {
                return None;
            }
        } else {
            let x = (bounds.min.0[axis] - a.0[axis]) / delta;
            let y = (bounds.max.0[axis] - a.0[axis]) / delta;
            lo = lo.max(x.min(y));
            hi = hi.min(x.max(y));
            if hi < lo {
                return None;
            }
        }
    }
    (hi > lo).then_some((lo, hi))
}
fn fraction_equal(a: f64, b: f64) -> bool {
    (a - b).abs() <= 32.0 * f64::EPSILON
}

pub(super) fn objects_valid(objects: &[ObjectIdentity]) -> Result<(), DepositionFailure> {
    let mut ids = BTreeSet::new();
    let mut instances = BTreeSet::new();
    for o in objects {
        if o.id.is_empty()
            || o.instance_id.is_empty()
            || !is_hash(&o.geometry_sha256)
            || !ids.insert(&o.id)
            || !instances.insert(&o.instance_id)
        {
            return Err(fail(
                "invalid_identity",
                "Object and instance identities must be unique and geometry SHA-256 bound.",
            ));
        }
    }
    Ok(())
}
fn features_valid(
    features: &FeatureSet,
    objects: &[ObjectIdentity],
    l: &Limits,
) -> Result<(), DepositionFailure> {
    super::limits(l)?;
    objects_valid(objects)?;
    if features.features.len() > l.max_features {
        return Err(fail("budget_exceeded", "Feature budget exceeded."));
    }
    let mut ids = BTreeSet::new();
    for f in &features.features {
        let object = objects
            .iter()
            .find(|o| o.id == f.object_id)
            .ok_or_else(|| {
                fail(
                    "lost_mapping",
                    format!("Feature {} has unknown object.", f.id),
                )
            })?;
        if f.id.is_empty()
            || !ids.insert(&f.id)
            || f.geometry_sha256 != object.geometry_sha256
            || !bounds_valid(&f.bounds)
        {
            return Err(fail(
                "lost_mapping",
                format!(
                    "Feature {} has duplicate identity, stale geometry or invalid plate bounds.",
                    f.id
                ),
            ));
        }
        match &f.rule {
            CoverageRule::Model { minimum_path_mm }
            | CoverageRule::SacrificialContact {
                minimum_path_mm, ..
            }
            | CoverageRule::SacrificialContacts {
                minimum_path_mm, ..
            } if !finite(*minimum_path_mm) || *minimum_path_mm < 0.0 => {
                return Err(fail(
                    "invalid_coverage",
                    "Required coverage must be positive and finite.",
                ));
            }
            CoverageRule::Empty { forbidden_roles } if forbidden_roles.is_empty() => {
                return Err(fail(
                    "invalid_coverage",
                    "An empty-region constraint must name forbidden object roles.",
                ));
            }
            _ => {}
        }
        if matches!(
            &f.rule,
            CoverageRule::SacrificialContact { .. } | CoverageRule::SacrificialContacts { .. }
        ) {
            if !matches!(
                object.role,
                ObjectRole::SacrificialPin | ObjectRole::GeneratedSupport
            ) {
                return Err(fail(
                    "contact_mismatch",
                    format!(
                        "Contact {} is not owned by a declared sacrificial object.",
                        f.id
                    ),
                ));
            }
            let check = |model_object_id: &str, model_feature_id: &str| {
                if objects
                    .iter()
                    .any(|o| o.id == model_object_id && o.role == ObjectRole::FinishedModel)
                    && features
                        .features
                        .iter()
                        .any(|g| g.id == model_feature_id && g.object_id == model_object_id)
                {
                    Ok(())
                } else {
                    Err(fail(
                        "contact_mismatch",
                        format!(
                            "Contact {} lacks its declared finished-model feature association.",
                            f.id
                        ),
                    ))
                }
            };
            match &f.rule {
                CoverageRule::SacrificialContact {
                    model_object_id,
                    model_feature_id,
                    ..
                } => {
                    check(model_object_id, model_feature_id)?;
                }
                CoverageRule::SacrificialContacts { associations, .. } => {
                    if associations.len() < 2 || associations.len() > l.max_features {
                        return Err(fail(
                            "invalid_coverage",
                            "Multiple contacts require a bounded association list.",
                        ));
                    }
                    let mut seen = BTreeSet::new();
                    for association in associations {
                        if !seen
                            .insert((&association.model_object_id, &association.model_feature_id))
                        {
                            return Err(fail(
                                "contact_mismatch",
                                "Duplicate model contact association on one selector.",
                            ));
                        }
                        check(&association.model_object_id, &association.model_feature_id)?;
                    }
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(())
}
fn expected(span: &MotionSpan, event: &Event, features: &FeatureSet) -> Vec<FeatureMembership> {
    features
        .features
        .iter()
        .filter(|f| Some(&f.object_id) == event.object_id.as_ref())
        .filter_map(|f| {
            clip(span.start, span.end, &f.bounds).map(|(a, b)| FeatureMembership {
                feature_id: f.id.clone(),
                start_fraction: a,
                end_fraction: b,
            })
        })
        .collect()
}
fn work_bound(
    events: &[Event],
    features: &FeatureSet,
    l: &Limits,
) -> Result<(), DepositionFailure> {
    let spans = events
        .iter()
        .try_fold(0usize, |n, e| n.checked_add(e.spans.len()))
        .ok_or_else(|| fail("budget_exceeded", "Span count overflow."))?;
    if events.len() > l.max_events
        || spans > l.max_spans
        || spans
            .checked_mul(features.features.len())
            .is_none_or(|n| n > l.max_memberships.saturating_mul(16))
    {
        return Err(fail(
            "budget_exceeded",
            "Feature/geometry intersection work exceeds the bounded membership budget.",
        ));
    }
    Ok(())
}

/// Apply independently supplied plate-frame selectors. This creates nominal
/// geometric memberships, not design intent recovered from donor role comments.
pub fn attribute_events(
    events: &mut [Event],
    objects: &[ObjectIdentity],
    features: &FeatureSet,
    l: &Limits,
) -> Result<CoverageReport, DepositionFailure> {
    features_valid(features, objects, l)?;
    work_bound(events, features, l)?;
    let mut count = 0;
    for event in events.iter_mut() {
        for index in 0..event.spans.len() {
            let map = expected(&event.spans[index], event, features);
            count += map.len();
            if count > l.max_memberships {
                return Err(fail(
                    "budget_exceeded",
                    "Feature membership budget exceeded.",
                ));
            }
            event.spans[index].memberships = map;
        }
    }
    validate_feature_mapping(events, objects, features, l)
}

/// Independent geometric audit: recompute intersections from selectors and path
/// coordinates, never from claimed span labels or aggregate volume. Empty-region
/// checks use a conservative swept rectangular envelope and explicitly report an
/// unknown result when local extrusion height/width is absent. QIDI slab height
/// is deliberately not substituted for extrusion height.
pub fn validate_feature_mapping(
    events: &[Event],
    objects: &[ObjectIdentity],
    features: &FeatureSet,
    l: &Limits,
) -> Result<CoverageReport, DepositionFailure> {
    features_valid(features, objects, l)?;
    work_bound(events, features, l)?;
    let mut covered: BTreeMap<String, f64> = features
        .features
        .iter()
        .map(|f| (f.id.clone(), 0.0))
        .collect();
    let mut unresolved = BTreeSet::new();
    let mut count = 0usize;
    for event in events {
        let object = event
            .object_id
            .as_ref()
            .and_then(|id| objects.iter().find(|o| o.id == *id));
        if event.object_id.is_some() && object.is_none() {
            return Err(fail("lost_mapping", "Event cites an unknown object."));
        }
        if !features.features.is_empty() && event.execution_uncertain {
            unresolved.insert(format!(
                "{}: nominal coverage remains conditional on unresolved execution effects",
                event.id
            ));
        }
        if !features.features.is_empty()
            && matches!(event.kind, EventKind::Extruder { .. })
            && event.volumes.deposited_command_mm3.is_none()
            && event.volumes.commanded_mm3.is_none_or(|v| v > 0.0)
        {
            unresolved.insert(format!(
                "{}: stationary/unknown extrusion has no bounded deposition geometry",
                event.id
            ));
        }
        if !features.features.is_empty()
            && event.spans.is_empty()
            && event.volumes.deposited_command_mm3.is_some_and(|v| v > 0.0)
        {
            unresolved.insert(format!(
                "{}: positive extrusion has no located geometry",
                event.id
            ));
        }
        for span in &event.spans {
            if !valid_point(span.start)
                || !valid_point(span.end)
                || !positive(distance(span.start, span.end))
            {
                return Err(fail(
                    "invalid_geometry",
                    format!("{} has nonfinite or zero-length span geometry.", event.id),
                ));
            }
            count += span.memberships.len();
            if count > l.max_memberships {
                return Err(fail(
                    "budget_exceeded",
                    "Feature membership budget exceeded.",
                ));
            }
            let expected = expected(span, event, features);
            if expected.len() != span.memberships.len() {
                return Err(fail(
                    "lost_mapping",
                    format!("{} has missing/extra subspan memberships.", event.id),
                ));
            }
            for actual in &span.memberships {
                if !finite(actual.start_fraction)
                    || !finite(actual.end_fraction)
                    || !expected.iter().any(|e| {
                        e.feature_id == actual.feature_id
                            && fraction_equal(e.start_fraction, actual.start_fraction)
                            && fraction_equal(e.end_fraction, actual.end_fraction)
                    })
                    || span
                        .memberships
                        .iter()
                        .filter(|m| m.feature_id == actual.feature_id)
                        .count()
                        != 1
                {
                    return Err(fail(
                        "geometry_mapping_mismatch",
                        format!(
                            "{}: feature {} does not occupy its claimed subspan.",
                            event.id, actual.feature_id
                        ),
                    ));
                }
            }
            let depositing = span
                .volumes
                .desired_mm3
                .or(span.volumes.deposited_command_mm3);
            if depositing.is_none() && !features.features.is_empty() {
                unresolved.insert(format!("{}: deposition amount unknown", event.id));
            }
            if !depositing.is_some_and(|v| v > 0.0) {
                continue;
            }
            for f in &features.features {
                if let CoverageRule::Empty { forbidden_roles } = &f.rule {
                    let Some(object) = object else {
                        unresolved.insert(format!(
                            "{}: unbound object may affect empty region {}",
                            event.id, f.id
                        ));
                        continue;
                    };
                    if !forbidden_roles.contains(&object.role) {
                        continue;
                    }
                    let (Some(width), Some(height)) =
                        (&event.profile.width, &event.profile.extrusion_height)
                    else {
                        unresolved.insert(format!(
                            "{}: local bead profile unknown for empty region {}",
                            event.id, f.id
                        ));
                        continue;
                    };
                    // A path swept by half-width laterally and from nozzle Z down
                    // through height overlaps the box iff its centreline intersects
                    // this expanded box. This is a conservative software envelope.
                    let mut expanded = f.bounds.clone();
                    for axis in 0..2 {
                        expanded.min.0[axis] -= width.value_mm / 2.0;
                        expanded.max.0[axis] += width.value_mm / 2.0;
                    }
                    expanded.max.0[2] += height.value_mm;
                    if clip(span.start, span.end, &expanded).is_some() {
                        return Err(fail(
                            "opening_obstructed",
                            format!(
                                "{} sweeps forbidden material through empty region {}.",
                                event.id, f.id
                            ),
                        ));
                    }
                } else if let Some(member) = span.memberships.iter().find(|m| m.feature_id == f.id)
                {
                    let model = object.is_some_and(|o| o.role == ObjectRole::FinishedModel)
                        && matches!(
                            event.extrusion_role,
                            ExtrusionRole::Model | ExtrusionRole::Bridge
                        );
                    let support = object.is_some_and(|o| {
                        matches!(
                            o.role,
                            ObjectRole::SacrificialPin | ObjectRole::GeneratedSupport
                        )
                    });
                    let allowed = match &f.rule {
                        CoverageRule::Region => true,
                        CoverageRule::Model { .. } => model,
                        CoverageRule::SacrificialContact { .. }
                        | CoverageRule::SacrificialContacts { .. } => support,
                        _ => false,
                    };
                    if allowed {
                        *covered.get_mut(&f.id).unwrap() += distance(span.start, span.end)
                            * (member.end_fraction - member.start_fraction);
                    }
                }
            }
        }
    }
    for f in &features.features {
        if let CoverageRule::Model { minimum_path_mm }
        | CoverageRule::SacrificialContact {
            minimum_path_mm, ..
        }
        | CoverageRule::SacrificialContacts {
            minimum_path_mm, ..
        } = &f.rule
        {
            if covered[&f.id] <= 0.0
                || covered[&f.id] + 64.0 * f64::EPSILON * *minimum_path_mm < *minimum_path_mm
            {
                return Err(fail(
                    "required_coverage_missing",
                    format!(
                        "Feature {} needs {minimum_path_mm} mm of role-appropriate path; found {}.",
                        f.id, covered[&f.id]
                    ),
                ));
            }
        }
    }
    Ok(CoverageReport {
        checked_features: features.features.len(),
        covered_path_mm: covered,
        unresolved: unresolved.into_iter().collect(),
    })
}
