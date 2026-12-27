//! Occupied startup material comes from the retained machine's actual prefix.
//! Filament E volume is not a width/height measurement. Missing dimensions stay
//! unknown and block clearance qualification while retaining a useful candidate.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupOccupancy {
    pub machine_snapshot_sha256: String,
    pub reference_sha256: String,
    pub positive_events: Vec<d::Event>,
    pub obstacles: Vec<Obstacle>,
    pub unresolved: Vec<String>,
}

pub fn startup_occupancy(
    machine: &crate::lowering::MachineProfile,
    limits: &d::Limits,
) -> p::Result<StartupOccupancy> {
    machine
        .validate(limits)
        .map_err(|e| p::error(&e.code, e.message))?;
    let text = machine
        .startup()
        .into_iter()
        .map(|(_, raw)| raw)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let imported = d::import_reader(
        text.as_bytes(),
        &d::ImportOptions {
            dialect: d::Dialect::Qidi,
            filament_diameter_mm: BTreeMap::from([(0, machine.filament_diameter_mm())]),
            limits: limits.clone(),
            ..Default::default()
        },
    )
    .map_err(|e| p::error(&e.code, e.message))?;
    Ok(from_events(
        &machine.snapshot_sha256,
        &machine.reference_sha256,
        &imported.events,
    ))
}

pub(super) fn from_events(
    machine_snapshot_sha256: &str,
    reference_sha256: &str,
    events: &[d::Event],
) -> StartupOccupancy {
    let mut result = StartupOccupancy {
        machine_snapshot_sha256: machine_snapshot_sha256.into(),
        reference_sha256: reference_sha256.into(),
        positive_events: vec![],
        obstacles: vec![],
        unresolved: vec![],
    };
    for event in events {
        // Conservatively include every positive commanded extrusion, including
        // recovery/prime with an unknown shape; never infer that it is harmless.
        if !event.volumes.commanded_mm3.is_some_and(|v| v > 0.) {
            continue;
        }
        let index = result.positive_events.len();
        result.positive_events.push(event.clone());
        let width = event
            .profile
            .width
            .as_ref()
            .map(|v| v.value_mm)
            .filter(|v| positive(*v));
        let height = event
            .profile
            .extrusion_height
            .as_ref()
            .map(|v| v.value_mm)
            .filter(|v| positive(*v));
        let (Some(width), Some(height)) = (width, height) else {
            result.unresolved.push(format!("startup_occupied_geometry_unknown:event/{index}: positive extrusion has no explicit bead width/height; no width inferred from E volume or nozzle diameter"));
            continue;
        };
        if event.spans.is_empty() || event.geometry_status != d::GeometryStatus::Known {
            result.unresolved.push(format!("startup_occupied_geometry_unknown:event/{index}: positive extrusion trajectory unavailable"));
            continue;
        }
        for (span_index, span) in event.spans.iter().enumerate() {
            result.obstacles.push(Obstacle {
                id: format!("startup/positive/{index}/span/{span_index}"),
                bounds: super::clearance::span_box(span.start, span.end, width, height),
                uncertainty_mm: [0.; 3],
            });
        }
    }
    result.unresolved.push("startup_material_scope: explicit prefix extrusion only; macro deposition and physical prime shape remain unqualified".into());
    result
}

impl StartupOccupancy {
    /// Check derived geometry/reasons before planning. Exact source identity is
    /// independently rederived from ExecutionPlan.machine at the FS03 boundary.
    pub(super) fn validate(&self, limits: &d::Limits, budget: &mut p::WorkBudget) -> p::Result<()> {
        budget.temporary(|budget| {
            budget.metadata(self)?;
            let hash = |value: &str| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
            let spans = self.positive_events.iter().try_fold(0_usize, |n,e| n.checked_add(e.spans.len()));
            if !hash(&self.machine_snapshot_sha256) || !hash(&self.reference_sha256)
                || self.positive_events.len() > limits.max_events
                || spans.is_none_or(|n| n > limits.max_spans)
            {
                return Err(p::error("invalid_startup_binding", "Startup identity or event bounds are invalid"));
            }
            let expected = from_events(&self.machine_snapshot_sha256,&self.reference_sha256,&self.positive_events);
            if expected != *self {
                return Err(p::error("startup_binding_mismatch", "Startup occupancy/reasons do not match their retained positive extrusion events"));
            }
            Ok(((),0))
        })
    }
}

pub(super) fn scene(
    profile: &ScheduleProfile,
    limits: &d::Limits,
    budget: &mut p::WorkBudget,
) -> p::Result<super::clearance::Scene> {
    let mut scene = super::clearance::Scene::new(&profile.envelope, budget)?;
    if let Some(startup) = &profile.startup_occupancy {
        startup.validate(limits, budget)?;
        for mut obstacle in startup.obstacles.iter().cloned() {
            obstacle.uncertainty_mm = profile.envelope.deposited_uncertainty_mm;
            scene.insert(obstacle, &profile.envelope, budget)?;
        }
    }
    Ok(scene)
}
