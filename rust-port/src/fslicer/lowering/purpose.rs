//! Purpose lookup after ExecutionPlan validation/replay. Geometry and chronology
//! come from native intent; this lookup never interprets a generated path name.
use super::*;
use crate::deposition::{ExtrusionRole, NativePurposeAttribution, ObjectRole, ScheduleSource};

/// Inspect a validated execution's generator binding. Callers accepting public
/// plan values must validate the complete plan before treating this as evidence.
pub fn native_purpose<'a>(
    plan: &'a ExecutionPlan,
    origin: &CommandOrigin,
) -> Option<&'a NativePurposeAttribution> {
    if origin.phase != Phase::Deposition {
        return None;
    }
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        return None;
    };
    intent
        .purposes
        .as_ref()?
        .paths
        .get(origin.native_path.as_ref()?)
}
pub(super) fn feature(
    plan: &ExecutionPlan,
    origin: &CommandOrigin,
    event: &crate::deposition::Event,
) -> Option<&'static str> {
    let purpose = native_purpose(plan, origin);
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        return None;
    };
    if intent.objects.iter().any(|o| {
        Some(&o.id) == event.object_id.as_ref()
            && matches!(
                o.role,
                ObjectRole::SacrificialPin | ObjectRole::GeneratedSupport
            )
    }) {
        return Some("Support");
    }
    match event.extrusion_role {
        ExtrusionRole::Model => Some(
            purpose
                .and_then(|p| p.purpose.engine_role())
                .unwrap_or("Unknown"),
        ),
        ExtrusionRole::Support => Some("Support"),
        ExtrusionRole::SupportInterface => Some("Support interface"),
        ExtrusionRole::Bridge => Some("Bridge"),
        ExtrusionRole::Auxiliary => Some("Custom"),
        ExtrusionRole::Unknown => Some("Unknown"),
    }
}
