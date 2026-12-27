use super::*;
use crate::{fill, native_foundation as f, native_schedule as scheduling, walls};

use std::collections::{BTreeMap, BTreeSet};

/// An exact adjacent source product is the only source of a carried axis. The
/// caller separately checks that the source-derived contact recipe names this
/// model object above its contact plane.
#[derive(Clone, Copy)]
struct ContactAxisCandidate<'a> {
    object_id: &'a str,
    slab: &'a p::LayerSlab,
    kind: fill::FillKind,
    axis: fill::Axis,
    has_general_solid: bool,
}

/// A narrow solid row is endcap-dominated only when its actual two-point
/// centreline is strictly shorter than its own bead width. A long, absent, or
/// non-adjacent prior product leaves the ordinary alternating axis intact.
fn contact_short_row_axis<'a>(
    previous: ContactAxisCandidate<'_>,
    object_id: &str,
    slab: &p::LayerSlab,
    mut rows: impl std::iter::ExactSizeIterator<Item = (&'a [d::PointMm], f64)>,
) -> Option<fill::Axis> {
    if previous.object_id != object_id
        || previous.slab.top != slab.bottom
        || previous.slab.index.checked_add(1) != Some(slab.index)
        || !matches!(
            previous.kind,
            fill::FillKind::Bottom | fill::FillKind::InternalSolid
        )
        || !previous.has_general_solid
        || rows.len() == 0
    {
        return None;
    }
    rows.all(|(points, width)| {
        let [a, z] = points else {
            return false;
        };
        (z.0[0] - a.0[0]).hypot(z.0[1] - a.0[1]) < width
    })
    .then_some(previous.axis)
}

/// On a pin-contact island whose previous solid ownership rows are shorter
/// than their own bead width, alternating the row axis can leave the next
/// layer's short rows without actual material directly below them. Carry the
/// preceding *generated* axis in that narrow case. The previous product is
/// source-bound, and the ordinary complete quality/foundation/process checks
/// still decide whether the new paths are usable.
fn carried_contact_solid_axis(
    fills: &[fill::FillResult],
    object_id: &str,
    slab: &p::LayerSlab,
) -> Option<fill::Axis> {
    let previous = fills.iter().rev().find(|f| {
        f.object_id == object_id
            && f.slab.top == slab.bottom
            && f.slab.index.checked_add(1) == Some(slab.index)
            && matches!(
                f.kind,
                fill::FillKind::Bottom | fill::FillKind::InternalSolid
            )
    })?;
    let rows = previous.paths.get(previous.boundary_path_count..)?;
    contact_short_row_axis(
        ContactAxisCandidate {
            object_id: &previous.object_id,
            slab: &previous.slab,
            kind: previous.kind,
            axis: previous.policy.axis,
            has_general_solid: previous.general_solid.is_some(),
        },
        object_id,
        slab,
        rows.iter()
            .map(|row| (row.points.as_slice(), row.bead.width_mm)),
    )
}

#[cfg(test)]
mod contact_axis_tests {
    use super::*;

    fn choose(
        candidate: ContactAxisCandidate<'_>,
        target: &p::LayerSlab,
        points: &[d::PointMm],
    ) -> Option<fill::Axis> {
        contact_short_row_axis(candidate, "model", target, std::iter::once((points, 0.42)))
    }

    fn slab(index: u32, bottom: i64, top: i64) -> p::LayerSlab {
        p::LayerSlab {
            index,
            bottom,
            section: (bottom + top) / 2,
            top,
            requested_bottom_mm: bottom as f64 * 1e-5,
            requested_top_mm: top as f64 * 1e-5,
            final_sliver: false,
            source_top_mm: None,
            top_quantization_delta_mm: 0.,
        }
    }

    #[test]
    fn pinned_contact_axis_requires_short_general_rows_on_the_adjacent_slab() {
        let previous_slab = slab(7, 100, 200);
        let current_slab = slab(8, 200, 300);
        let previous = ContactAxisCandidate {
            object_id: "model",
            slab: &previous_slab,
            kind: fill::FillKind::InternalSolid,
            axis: fill::Axis::X,
            has_general_solid: true,
        };
        let short = [d::PointMm([0., 0., 0.]), d::PointMm([0.2, 0., 0.])];
        let long = [d::PointMm([0., 0., 0.]), d::PointMm([0.42, 0., 0.])];
        assert_eq!(choose(previous, &current_slab, &short), Some(fill::Axis::X));
        assert_eq!(choose(previous, &current_slab, &long), None);
        assert_eq!(
            choose(
                ContactAxisCandidate {
                    has_general_solid: false,
                    ..previous
                },
                &current_slab,
                &short
            ),
            None
        );
        assert_eq!(choose(previous, &slab(9, 200, 300), &short), None);
        assert_eq!(choose(previous, &slab(8, 201, 301), &short), None);
    }
}

fn retain_layer_gates(sections: &p::SectionedPlan, gates: &mut Vec<Gate>) {
    let q = p::Quantizer::new(&sections.accuracy)
        .expect("Section producer already validated its exact accuracy policy");
    // FS04's declared snapping authority also bounds each shorter object's
    // occupied/source-top comparison. A route must not substitute the quantum
    // for an explicitly accepted source-boundary tolerance.
    let accepted_top_delta_mm = if sections
        .layer_policy
        .as_ref()
        .is_some_and(|profile| profile.references.snap_within_accuracy)
    {
        sections.accuracy.max_boundary_error_mm
    } else {
        sections.accuracy.quantum_mm
    };
    for source in &sections.source_extents {
        let last = sections
            .objects
            .iter()
            .find(|stack| {
                stack
                    .first()
                    .is_some_and(|s| s.object.id == source.object_id)
            })
            .and_then(|stack| stack.iter().rev().find(|s| !s.polygons.regions.is_empty()));
        let Some(last) = last else {
            gates.push(Gate::new(
                "layers",
                "final_layer_adjusted",
                format!(
                    "{} source {} exact top {} mm has no occupied output stratum.",
                    source.object_id, source.source_sha256, source.top_mm
                ),
            ));
            continue;
        };
        let top = q.mm(last.slab.top);
        let delta = top - source.top_mm;
        // Only the object reaching the common final stratum inherits its final
        // handling action. A shorter pin keeps its own exact source top.
        let action = last.slab.source_top_mm.and(sections.final_layer_action);
        let height = q.mm(last.slab.top - last.slab.bottom);
        let constraints_violated = sections.layer_policy.as_ref().is_some_and(|profile| {
            height < profile.minimum_height_mm
                || height > profile.maximum_height_mm
                || (action == Some(p::FinalLayerAction::MergedPrevious)
                    && profile.references.thin_final_layer != m::ThinFinalLayer::MergePrevious)
        });
        // A declared merge or bounded remainder preserves useful geometry when
        // its source top and profile constraints remain satisfied. The recipe
        // stays in sections.json; it does not invent a dimensional deviation.
        // Use the same declared bound for the common final stratum and shorter
        // objects, whose last occupied top may otherwise move by a whole layer.
        if constraints_violated || delta.abs() > accepted_top_delta_mm {
            gates.push(Gate::new("layers", "final_layer_adjusted", format!(
                "{} source {} exact top {} mm; layer {} printed top {top} mm; delta {delta} mm; accepted_top_delta={accepted_top_delta_mm} mm; action {action:?}; final_sliver={}; height={} mm; slab top_quantization_delta={} mm; constraints_violated={constraints_violated}. Actual final-layer dimensional/profile deviation remains unresolved.",
                source.object_id, source.source_sha256, source.top_mm, last.slab.index,
                last.slab.final_sliver, q.mm(last.slab.top - last.slab.bottom),
                last.slab.top_quantization_delta_mm)));
        }
    }
}

fn retain_unclassified_fill_gates(
    fills: &[fill::FillResult],
    partitions: Option<&[Option<fill::ContactPathPartition>]>,
    ownership: Option<(&str, &d::PlateBindings)>,
    foundation: &f::FoundationReport,
    gates: &mut Vec<Gate>,
    budget: &mut p::WorkBudget,
) -> Result<()> {
    if partitions.is_some_and(|parts| parts.len() != fills.len()) {
        return Err(fail(
            "fill_binding",
            "Fill and contact partition inventories differ",
            5,
        ));
    }
    let pending = fills.iter().enumerate().flat_map(|(index, product)| {
        let paths = partitions
            .and_then(|parts| parts[index].as_ref())
            .map_or(product.paths.as_slice(), |p| p.paths.as_slice());
        product
            .issues
            .iter()
            .filter(|i| i.code == "foundation_unclassified")
            .flat_map(move |issue| paths.iter().map(move |path| (path, issue.message.as_str())))
    });
    retain_unclassified_generated_paths(pending, ownership, foundation, gates, budget)
}

fn retain_unclassified_generated_paths<'a>(
    pending: impl Iterator<Item = (&'a d::NativePath, &'a str)>,
    ownership: Option<(&str, &d::PlateBindings)>,
    foundation: &f::FoundationReport,
    gates: &mut Vec<Gate>,
    budget: &mut p::WorkBudget,
) -> Result<()> {
    // Both routes bind the witness to actual generated geometry. The plate
    // route scopes that producer path using the SAME mapping as intent merge;
    // hashing the merged intent would compare a witness only with itself.
    let retained_gates = budget.temporary(|b| {
        b.charge(
            (foundation.models.len() as u64 + foundation.pins.len() as u64).saturating_mul(1024),
            1,
        )?;
        let mut classified = BTreeMap::new();
        for witness in &foundation.models {
            let supported = if ownership.is_some() {
                matches!(
                    witness.classification,
                    f::FoundationClass::BedFounded | f::FoundationClass::SelfSupported { .. }
                )
            } else {
                !matches!(
                    witness.classification,
                    f::FoundationClass::Unsupported { .. }
                )
            };
            classified.insert(
                witness.path_id.as_str(),
                (witness.path_sha256.as_str(), supported),
            );
        }
        for witness in &foundation.pins {
            classified.insert(
                witness.path_id.as_str(),
                (
                    witness.path_sha256.as_str(),
                    ownership.is_none() && !matches!(witness.root, f::PinRoot::Unsupported { .. }),
                ),
            );
        }
        let mut retained = 0u64;
        let mut result = Vec::new();
        for (path, message) in pending {
            let gate = b.temporary(|b| {
                let mapped;
                let generated = if let Some((instance, ids)) = ownership {
                    mapped = ids
                        .scope_generated_path(instance, path, b)
                        .map_err(|e| p::error(&e.code, e.message))?;
                    &mapped
                } else {
                    path
                };
                let digest = m::canonical_hash_bounded(generated, b)?;
                if classified
                    .get(generated.id.as_str())
                    .is_some_and(|(sha, supported)| *supported && *sha == digest)
                {
                    return Ok((None, 0));
                }
                let reserved = (generated.id.len() as u64)
                    .checked_add(message.len() as u64)
                    .and_then(|n| n.checked_mul(2))
                    .and_then(|n| n.checked_add(1024))
                    .ok_or_else(|| p::error("resource_budget", "Fill gate reservation overflow"))?;
                b.charge(reserved, 1)?;
                let gate = Gate::new(
                    "fill",
                    "foundation_unclassified",
                    format!("{}: {message}", generated.id),
                );
                Ok((Some((gate, reserved)), reserved))
            })?;
            if let Some((gate, reserved)) = gate {
                retained = retained
                    .checked_add(reserved)
                    .ok_or_else(|| p::error("resource_budget", "Fill gate retention overflow"))?;
                result.push(gate);
            }
        }
        // On error, pending gates die inside the arena. They cannot escape
        // through a partially mutated caller Vec after their charge is released.
        Ok((result, retained))
    })?;
    gates.extend(retained_gates);
    Ok(())
}

/// Request one explicit source-bound bridge birth. This is a generation
/// request, never a trusted foundation or eligibility declaration. The target
/// lies inside the exact source section; accepted rows can replace only their
/// locally backed share of the generated birth-layer wall.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeBridgeRequest {
    pub object_id: String,
    pub layer_index: u32,
    pub target: p::PolygonSet,
    pub policy: fill::BridgePolicy,
}

/// Complete composition products, including failed qualification gates. This
/// state means all native stages ran; it is separate from selection eligibility.
#[derive(Serialize)]
pub struct PreparedNative {
    pub sections: p::SectionedPlan,
    pub walls: walls::WallPlan,
    pub surfaces: Vec<fill::SurfaceLayers>,
    pub fills: Vec<fill::FillResult>,
    pub quality: Vec<quality::LayerAcceptance>,
    pub contact_partitions: Vec<Option<fill::ContactPathPartition>>,
    pub contact_provenance: Vec<l::FillProvenance>,
    pub wall_contact_partitions: Vec<Option<fill::ContactPathPartition>>,
    pub wall_contact_provenance: Vec<l::WallProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<fill::AuxiliaryResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge: Option<fill::BridgeResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_wall_partition: Option<fill::BridgeWallPartition>,
    pub intent: d::DepositionPlan,
    pub foundation: f::FoundationReport,
    pub scheduled: scheduling::ScheduleOutcome,
    pub execution: l::ExecutionPlan,
    pub output: l::LoweredOutput,
    pub audit: l::AuditReport,
    pub gates: Vec<Gate>,
}

/// Stage writer preserves useful geometry when a later stage fails. Callers may
/// use a bounded in-memory writer; production writes each stage once to attempt.
pub fn compose(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedNative> {
    compose_replay(frozen, policy, machine, budget, None, retain)
}

/// Compose one original frozen source with an explicitly requested first-slab
/// skirt or brim. The existing FS06 producer and FS02 replay admit the actual
/// auxiliary paths before foundation, scheduling and command lowering.
/// Compose one complete original source with an explicit anchored bridge
/// birth. All prior anchors come from generated, rooted, earlier-slab material;
/// ordinary fill is regenerated on the exact remaining target before quality,
/// purpose, foundation, timing and emitted-command replay.
pub fn compose_with_bridge(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    bridge: &NativeBridgeRequest,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedNative> {
    compose_replay_with_additions(
        frozen,
        policy,
        None,
        Some(bridge),
        machine,
        budget,
        None,
        retain,
    )
}

pub fn compose_with_auxiliary(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    auxiliary: &fill::AuxiliaryPolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedNative> {
    compose_replay_with_additions(
        frozen,
        policy,
        Some(auxiliary),
        None,
        machine,
        budget,
        None,
        retain,
    )
}

pub(super) fn compose_replay(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    archived_schedule: Option<&scheduling::ScheduleOutcome>,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedNative> {
    compose_replay_with_additions(
        frozen,
        policy,
        None,
        None,
        machine,
        budget,
        archived_schedule,
        retain,
    )
}

/// Cold replay of the exact archived bridge request and pinned schedule.
/// The ordinary source/quality/purpose/process path remains the same composer.
pub(super) fn compose_bridge_replay(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    bridge: &NativeBridgeRequest,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    archived_schedule: Option<&scheduling::ScheduleOutcome>,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedNative> {
    compose_replay_with_additions(
        frozen,
        policy,
        None,
        Some(bridge),
        machine,
        budget,
        archived_schedule,
        retain,
    )
}

fn compose_replay_with_additions(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    auxiliary_policy: Option<&fill::AuxiliaryPolicy>,
    bridge_request: Option<&NativeBridgeRequest>,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    archived_schedule: Option<&scheduling::ScheduleOutcome>,
    mut retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedNative> {
    policy.validate()?;
    budget.checkpoint()?;
    let limits = &policy.limits;
    machine.validate(limits)?;
    macro_rules! save {
        ($name:expr, $value:expr) => {
            retain_stage($name, $value, budget, &mut retain)?
        };
    }
    let GeneratedNative {
        source_sections,
        walls,
        surfaces,
        fills,
        quality,
        contact_partitions,
        wall_contact_partitions,
        recipes,
        bridge,
        bridge_recipe,
        bridge_wall_partition,
        intent,
        mut gates,
    } = generate_native_with_bridge(frozen, policy, bridge_request, budget, &mut retain)?;
    let (intent, auxiliary) = if let Some(auxiliary_policy) = auxiliary_policy {
        let generated =
            fill::generate_auxiliary(frozen, &intent, auxiliary_policy, limits, budget)?;
        save!("auxiliary.json", &generated);
        let merged = d::DepositionPlan::new_with_auxiliary(&intent, &generated, limits, budget)?;
        save!("auxiliary-intent.json", &merged);
        (merged, Some(generated))
    } else {
        (intent, None)
    };
    let models = intent
        .paths
        .iter()
        .filter(|(_, path)| {
            matches!(
                path.role,
                d::ExtrusionRole::Model | d::ExtrusionRole::Bridge
            )
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let bridge_recipes: Vec<_> = bridge_recipe.into_iter().collect();
    let foundation = f::classify_with_bridges(
        &intent,
        &models,
        &policy.accuracy,
        &bridge_recipes,
        limits,
        budget,
    )?;
    save!("foundation.json", &foundation);
    retain_unclassified_fill_gates(
        &fills,
        Some(&contact_partitions),
        None,
        &foundation,
        &mut gates,
        budget,
    )?;
    let mut contact = BTreeSet::new();
    let mut covered_contact = BTreeSet::new();
    for witness in &foundation.models {
        match &witness.classification {
            f::FoundationClass::BedFounded | f::FoundationClass::SelfSupported { .. } => {}
            f::FoundationClass::ContactFoundedPendingProcess { coverage, contacts } => {
                if coverage.status == f::CoverageStatus::Covered
                    && !contacts.is_empty()
                    && witness.gap_obstruction.is_none()
                {
                    budget.charge(128, 1)?;
                    covered_contact.insert(witness.path_id.as_str());
                }
                contact.insert(witness.path_id.clone());
            }
            f::FoundationClass::PriorFoundationPendingContactProcess { .. } => gates.push(
                Gate::new("foundation", "contact_descendant_process", &witness.path_id),
            ),
            f::FoundationClass::AnchoredBridgePendingProcess { .. }
            | f::FoundationClass::SupportedJunctionPendingProcess { .. }
            | f::FoundationClass::PriorFoundationPendingBridgeProcess { .. } => {
                if bridge.is_none() {
                    gates.push(Gate::new(
                        "foundation",
                        "bridge_process_pending",
                        &witness.path_id,
                    ));
                }
            }
            f::FoundationClass::Unsupported { code, .. } => {
                gates.push(Gate::new("foundation", code, &witness.path_id))
            }
        }
    }
    for pin in &foundation.pins {
        if let f::PinRoot::Unsupported { code, .. } = &pin.root {
            gates.push(Gate::new("foundation", code, &pin.path_id));
        }
    }
    let mut contact_provenance = Vec::new();
    let mut selected = Vec::new();
    let mut wall_contact_provenance = Vec::new();
    let mut selected_walls = Vec::new();
    for (wall, partition) in walls.layers.iter().zip(&wall_contact_partitions) {
        let Some(partition) = partition else { continue };
        let selected_bytes = partition.paths.iter().try_fold(0u64, |n, path| {
            n.checked_add(std::mem::size_of::<String>() as u64 + path.id.len() as u64)
                .ok_or_else(|| fail("resource_budget", "Wall contact selection overflow", 1))
        })?;
        budget.charge(selected_bytes, partition.paths.len() as u64)?;
        let ids = partition
            .paths
            .iter()
            .filter(|path| {
                covered_contact.contains(path.id.as_str())
                    && path.points.len() == 2
                    && partition.pieces.iter().any(|piece| {
                        piece.path_id == path.id
                            && !piece.source_box_capsule_features.is_empty()
                            && piece
                                .source_box_capsule_features
                                .iter()
                                .all(|id| piece.complete_contact_features.contains(id))
                    })
            })
            .map(|path| path.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            continue;
        }
        budget.checkpoint()?;
        let proof = l::bind_contact_wall_product(
            frozen,
            &l::WallGeneration {
                object_id: wall.object_id.clone(),
                layer_index: wall.slab.index,
                section_policy: source_sections.sections().section_policy,
                wall_policy: policy.walls(),
            },
            wall,
            partition,
            budget,
        )?;
        selected_walls.extend(ids);
        wall_contact_provenance.push(proof);
    }
    for (index, product) in fills.iter().enumerate() {
        let actual_paths = contact_partitions[index]
            .as_ref()
            .map_or(product.paths.as_slice(), |p| p.paths.as_slice());
        let ids = actual_paths
            .iter()
            .filter(|path| covered_contact.contains(path.id.as_str()) && path.points.len() == 2)
            .map(|path| path.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            continue;
        }
        budget.checkpoint()?;
        let Some(recipe) = &recipes[index] else {
            continue;
        };
        // Bind the already-held real product; FS03 independently replays it
        // under its admitted budget. Do not start a fresh per-layer budget here.
        let proof = l::bind_contact_fill_product(
            frozen,
            recipe,
            product,
            contact_partitions[index].as_ref(),
            budget,
        )?;
        selected.extend(ids);
        contact_provenance.push(proof);
    }
    for id in &contact {
        if !selected.contains(id) && !selected_walls.contains(id) {
            gates.push(Gate::new("contact", "contact_process_unbound", id));
        }
    }
    save!("contact-provenance.json", &contact_provenance);
    save!("wall-contact-provenance.json", &wall_contact_provenance);
    let NativeExecution {
        foundation,
        intent,
        scheduled,
        execution,
        output,
        audit,
        gates,
    } = finish_native(
        intent,
        foundation,
        &selected,
        &contact_provenance,
        &selected_walls,
        &wall_contact_provenance,
        policy,
        machine,
        budget,
        archived_schedule,
        gates,
        &mut retain,
    )?;
    Ok(PreparedNative {
        sections: source_sections.into_sections(),
        walls,
        surfaces,
        fills,
        quality,
        contact_partitions,
        contact_provenance,
        wall_contact_partitions,
        wall_contact_provenance,
        auxiliary,
        bridge,
        bridge_wall_partition,
        intent,
        foundation,
        scheduled,
        execution,
        output,
        audit,
        gates,
    })
}

#[derive(Serialize)]
pub struct NativeExecution {
    pub intent: d::DepositionPlan,
    pub foundation: f::FoundationReport,
    pub scheduled: scheduling::ScheduleOutcome,
    pub execution: l::ExecutionPlan,
    pub output: l::LoweredOutput,
    pub audit: l::AuditReport,
    pub gates: Vec<Gate>,
}
fn finish_native(
    intent: d::DepositionPlan,
    foundation: f::FoundationReport,
    selected: &[String],
    contact_provenance: &[l::FillProvenance],
    selected_walls: &[String],
    wall_contact_provenance: &[l::WallProvenance],
    policy: &NativePolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    archived_schedule: Option<&scheduling::ScheduleOutcome>,
    mut gates: Vec<Gate>,
    mut retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<NativeExecution> {
    let limits = &policy.limits;
    macro_rules! save {
        ($name:expr,$value:expr) => {
            retain_stage($name, $value, budget, &mut retain)?
        };
    }
    let mut derived_process = policy.process.clone();
    if !foundation.bridge_foundations.is_empty() {
        // The policy forbids a caller-supplied process binding. Resolve from
        // the full actual intent and independently replayed bridge foundation
        // before FS07 computes timing, then retain the normal FS03 audit.
        derived_process.bridge_process = Some(l::resolve_bridge_process(
            &intent,
            &foundation,
            machine,
            limits,
            budget,
        )?);
    }
    let (mut process, scheduler) = l::resolve_schedule_process_with_walls(
        &intent,
        &foundation,
        &selected,
        &contact_provenance,
        selected_walls,
        wall_contact_provenance,
        machine,
        &derived_process,
        &policy.scheduler,
        limits,
    )?;
    save!("resolved-schedule-profile.json", &scheduler);
    // FS07 uses the original intent plus actual derived foundation edges.
    // Neither wall traversal order nor a lexicographic path sort is a scheduler.
    let scheduled = if let Some(saved) = archived_schedule {
        let selected = saved.best.as_ref().ok_or_else(|| {
            fail(
                "native_schedule_incomplete",
                "Archived outcome has no complete selected schedule",
                1,
            )
        })?;
        let d::ScheduleSource::Native { intent: bound } = &selected.schedule.source else {
            return Err(fail(
                "not_native_intent",
                "Archived scheduler source is not native",
                5,
            ));
        };
        if **bound != intent
            || selected.foundation != foundation
            || selected.profile != scheduler
            || saved.candidate_sha256 != intent.manufacturing.candidate_sha256()
            || saved.deposition_sha256 != intent.sha256
        {
            return Err(fail(
                "schedule_binding",
                "Archived complete best differs from regenerated geometry/foundation/profile",
                5,
            ));
        }
        // Verify the complete selected attempt, not whether a fresh timed search
        // happens to explore the same number of alternatives before its budget.
        scheduling::verify(selected, limits, budget)?;
        saved.clone()
    } else {
        scheduling::schedule(&intent, &foundation, &scheduler, limits, budget)?
    };
    save!("schedule.json", &scheduled);
    let best = scheduled.best.as_ref().ok_or_else(|| {
        fail(
            "native_schedule_incomplete",
            format!(
                "FS07 produced no complete checked schedule: {:?}: {:?}",
                scheduled.stop, scheduled.diagnostics
            ),
            1,
        )
    })?;
    for reason in &best.unresolved {
        gates.push(Gate::new("schedule", "unqualified_schedule", reason));
    }
    process.native_schedule = Some(Box::new(best.clone()));
    if !selected.is_empty() || !selected_walls.is_empty() {
        process.contact_process = Some(l::resolve_contact_process_with_walls(
            &best.schedule,
            &foundation,
            &selected,
            &contact_provenance,
            selected_walls,
            wall_contact_provenance,
            machine,
            limits,
        )?);
    }
    let fresh = l::prepare_for_native_compose(&best.schedule, machine, &process, limits)?;
    save!("execution.json", fresh.plan());
    let output = fresh.emit()?;
    save!("lowered-output.json", &output);
    let (execution, audit) = fresh.audit(&output)?;
    for reason in &audit.unresolved {
        gates.push(Gate::new("lowering", "unresolved_execution", reason));
    }
    let machine_scope = &audit.machine_comparison["bounded_machine_scope"];
    if machine_scope["state"] != "checked_selected_fields" {
        gates.push(Gate::new(
            "comparison",
            "machine_consequential_unverified",
            format!(
                "Exact-output Q2 machine comparison remains unverified: {}",
                machine_scope["issues"]
            ),
        ));
    }
    // These selected command checks are not full FS00 family qualification.
    // Retain every old reference difference and physical/firmware gate.
    gates.push(Gate::new("comparison", "comparative_bounds_unverified", if machine_scope["state"] == "checked_selected_fields" {
        "Selected exact-output Q2 machine fields are checked in audit.json; donor feed/reset and body-action differences, firmware effects, full FS00 family qualification, authored feature criteria, duration, material and planning-cost bounds remain unverified."
    } else {
        "Whole-source nominal XY geometry is evaluated in per-instance quality.json. Exact-output Q2 machine command comparison, full FS00 family qualification, authored feature criteria, duration, material and planning-cost bounds remain unverified."
    }));
    save!("audit.json", &audit);
    save!("gates.json", &gates);
    budget.checkpoint()?;

    Ok(NativeExecution {
        intent,
        foundation,
        scheduled,
        execution,
        output,
        audit,
        gates,
    })
}

pub(crate) struct GeneratedNative {
    pub(crate) source_sections: p::SourceSections,
    pub(crate) walls: walls::WallPlan,
    pub(crate) surfaces: Vec<fill::SurfaceLayers>,
    pub(crate) fills: Vec<fill::FillResult>,
    pub(crate) quality: Vec<quality::LayerAcceptance>,
    pub(crate) contact_partitions: Vec<Option<fill::ContactPathPartition>>,
    pub(crate) wall_contact_partitions: Vec<Option<fill::ContactPathPartition>>,
    pub(crate) recipes: Vec<Option<l::FillGeneration>>,
    pub(crate) bridge: Option<fill::BridgeResult>,
    pub(crate) bridge_recipe: Option<fill::BridgeFoundation>,
    pub(crate) bridge_wall_partition: Option<fill::BridgeWallPartition>,
    pub(crate) intent: d::DepositionPlan,
    pub(crate) gates: Vec<Gate>,
}
pub(crate) fn generate_native(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    budget: &mut p::WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<GeneratedNative> {
    generate_native_with_bridge(frozen, policy, None, budget, retain)
}

fn generate_native_with_bridge(
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    bridge_request: Option<&NativeBridgeRequest>,
    budget: &mut p::WorkBudget,
    mut retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<GeneratedNative> {
    policy.validate()?;
    budget.checkpoint()?;
    // Retain the original complete FS01 check even inside a plate sweep.
    // Its child ceiling and parser arena draw from that sweep's one aggregate
    // allowance. Sectioning below independently rechecks before retention.
    if m::validation_reads::is_active() {
        let mut original_failure = None;
        let checked = m::validation_reads::with_budget(
            frozen.request().declaration().resources.max_input_bytes,
            budget,
            |b| {
                m::validation_reads::source_stage(frozen, b, || {
                    frozen.verify().map_err(|error| {
                        original_failure = Some(error);
                        p::error("native_validation", "Original FS01 verification failed")
                    })
                })
            },
        );
        if let Err(error) = checked {
            if matches!(error.code.as_str(), "resource_budget" | "cancelled") {
                return Err(error.into());
            }
            return Err(match original_failure {
                Some(original) => original.into(),
                None => error.into(),
            });
        }
    } else {
        frozen.verify()?;
    }
    let limits = &policy.limits;
    macro_rules! save {
        ($name:expr,$value:expr) => {
            retain_stage($name, $value, budget, &mut retain)?
        };
    }
    let mut gates = Vec::new();
    for issue in frozen.request().unresolved() {
        gates.push(Gate::new(
            "request",
            "unresolved_feature",
            format!("{issue:?}"),
        ));
    }
    let source_sections = p::section_plan_source_with_policy(
        frozen,
        &policy.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        budget,
    )?;
    let sections = source_sections.sections();
    if bridge_request.is_some() && sections.objects.len() != 1 {
        return Err(fail(
            "bridge_scope",
            "Explicit bridge composition requires one complete original model object",
            2,
        ));
    }
    save!("sections.json", &sections);
    retain_layer_gates(&sections, &mut gates);
    let wall_policy = policy.walls();
    let walls = walls::generate_walls(frozen, &sections, &wall_policy, limits, budget)?;
    save!("walls.json", &walls);
    for issue in &walls.unresolved {
        gates.push(Gate::new(
            "walls",
            &issue.code,
            format!(
                "{} layer {}: {}",
                issue.object_id, issue.layer, issue.message
            ),
        ));
    }
    // This second source check remains necessary: a stage-retention callback
    // can edit disk bytes after sectioning. Keep that check inside the same
    // aggregate allowance when an orientation sweep owns it.
    let (_, features) = if m::validation_reads::is_active() || bridge_request.is_some() {
        d::manufacturing_bindings_with_budget(frozen, limits, budget)?
    } else {
        d::manufacturing_bindings(frozen, limits)?
    };
    let section_index: BTreeMap<_, _> = sections
        .objects
        .iter()
        .flatten()
        .map(|section| ((section.object.id.as_str(), section.slab.index), section))
        .collect();
    let wall_index: BTreeMap<_, _> = walls
        .layers
        .iter()
        .map(|wall| ((wall.object_id.as_str(), wall.slab.index), wall))
        .collect();
    let mut surfaces = Vec::new();
    for (index, object) in sections.objects.iter().enumerate() {
        let inputs = object
            .iter()
            .map(|section| {
                wall_index
                    .get(&(section.object.id.as_str(), section.slab.index))
                    .map(|wall| fill::LayerInput {
                        section,
                        walls: wall,
                    })
                    .ok_or_else(|| fail("section_binding", "Missing full object layer", 5))
            })
            .collect::<Result<Vec<_>>>()?;
        let shell_policy = fill::ShellPolicy {
            top_thickness_mm: policy.top_thickness_mm,
            bottom_thickness_mm: policy.bottom_thickness_mm,
            accuracy: policy.accuracy.clone(),
        };
        let product = if sections.final_layer_action == Some(p::FinalLayerAction::SnappedToBoundary)
        {
            fill::classify_surfaces_from_source(&inputs, &shell_policy, &source_sections, budget)?
        } else {
            fill::classify_surfaces(&inputs, &shell_policy, budget)?
        };
        save!(&format!("surfaces-{index:06}.json"), &product);
        surfaces.push(product);
    }
    let mut paths = BTreeMap::new();
    let mut dependencies = Vec::new();
    let mut fills: Vec<fill::FillResult> = Vec::new();
    let quality_bounds = quality::QualityBounds::frozen(budget)?;
    let layer_count = sections.objects.iter().try_fold(0usize, |n, object| {
        n.checked_add(object.len())
            .ok_or_else(|| fail("resource_budget", "Layer acceptance count overflow", 1))
    })?;
    let quality_bytes = layer_count
        .checked_mul(std::mem::size_of::<quality::LayerAcceptance>())
        .ok_or_else(|| fail("resource_budget", "Layer acceptance allocation overflow", 1))?;
    budget.charge(quality_bytes as u64, 0)?;
    let mut quality = Vec::with_capacity(layer_count);
    // Each source slab emits at most the four existing fill domains below.
    // Precharge the new retained partition vector before allocating it.
    let partition_capacity = sections.objects.iter().try_fold(0usize, |n, object| {
        object
            .len()
            .checked_mul(4)
            .and_then(|count| n.checked_add(count))
            .ok_or_else(|| fail("resource_budget", "Contact partition count overflow", 1))
    })?;
    let partition_bytes = partition_capacity
        .checked_mul(std::mem::size_of::<Option<fill::ContactPathPartition>>())
        .ok_or_else(|| {
            fail(
                "resource_budget",
                "Contact partition allocation overflow",
                1,
            )
        })?;
    budget.charge(partition_bytes as u64, 0)?;
    let mut contact_partitions = Vec::with_capacity(partition_capacity);
    let wall_partition_bytes = walls
        .layers
        .len()
        .checked_mul(std::mem::size_of::<Option<fill::ContactPathPartition>>())
        .ok_or_else(|| fail("resource_budget", "Wall contact inventory overflow", 1))?;
    budget.charge(wall_partition_bytes as u64, 0)?;
    let mut wall_contact_partitions = Vec::with_capacity(walls.layers.len());
    let mut recipes = Vec::new();
    let mut bridge = None;
    let mut bridge_recipe = None;
    let mut bridge_wall_partition = None;
    for (object, surface) in sections.objects.iter().zip(&surfaces) {
        for domains in &surface.layers {
            budget.checkpoint()?;
            let id = object
                .first()
                .ok_or_else(|| fail("section_binding", "Empty object", 1))?
                .object
                .id
                .as_str();
            let wall = wall_index[&(id, domains.slab.index)];
            let section = section_index[&(id, domains.slab.index)];
            let selected_bridge = bridge_request.filter(|request| {
                request.object_id == id && request.layer_index == wall.slab.index
            });
            if let Some(request) = selected_bridge {
                if bridge.is_some() {
                    return Err(fail(
                        "bridge_scope",
                        "Only one source bridge layer is supported",
                        1,
                    ));
                }
                if request.policy.accuracy != policy.accuracy
                    || request.policy.nozzle_diameter_mm != policy.nozzle_diameter_mm
                {
                    return Err(fail(
                        "bridge_policy",
                        "Bridge and complete native source use different accuracy/nozzle",
                        2,
                    ));
                }
                // Snapshot only earlier generated deposition. No current wall,
                // birth-domain fill, raw mesh or synthetic anchor enters this
                // independent rooted foundation proof.
                budget.metadata(&(&paths, &dependencies))?;
                let prior_paths = paths.clone();
                let prior_edges = dependencies.clone();
                // The public compose_with_bridge entry has no enclosing
                // aggregate read scope. This constructor creates one with the
                // original source ceiling and charges this caller's budget;
                // an orientation/plate caller instead nests within its scope.
                let prior = d::DepositionPlan::new_with_budget(
                    frozen,
                    prior_paths,
                    prior_edges,
                    limits,
                    budget,
                )?;
                save!("bridge-prior-intent.json", &prior);
                let prior_models = prior.paths.keys().cloned().collect::<Vec<_>>();
                let prior_foundation =
                    f::classify(&prior, &prior_models, &policy.accuracy, limits, budget)?;
                save!("bridge-prior-foundation.json", &prior_foundation);
                let generated = fill::generate_bridges(
                    &prior,
                    &prior_foundation,
                    id,
                    wall.slab.index,
                    &request.target,
                    &request.policy,
                    limits,
                    budget,
                )?;
                save!("bridge.json", &generated);
                if generated.paths.is_empty() {
                    // A short locally rooted row cannot hide a missing
                    // indispensable rooted anchor elsewhere on *every*
                    // attempted axis. Preserve the complete attempts and
                    // their deterministic order in bridge.json; only choose
                    // the strongest common reason for this empty product.
                    let missing_on_every_axis = !generated.attempts.is_empty()
                        && generated.attempts.iter().all(|attempt| {
                            attempt.accepted_rows == 0
                                && attempt
                                    .unsupported
                                    .iter()
                                    .any(|row| row.code == "missing_rooted_anchor")
                        });
                    let code = if missing_on_every_axis {
                        "missing_rooted_anchor"
                    } else {
                        generated
                            .attempts
                            .iter()
                            .flat_map(|attempt| &attempt.unsupported)
                            .map(|row| row.code)
                            .next()
                            .unwrap_or("bridge_unfilled")
                    };
                    return Err(fail(
                        code,
                        "No actual rooted circular bridge row spans the requested birth target",
                        1,
                    ));
                }
                let recipe = fill::BridgeFoundation::new(
                    &prior,
                    &prior_foundation,
                    &generated,
                    limits,
                    budget,
                )?;
                bridge_recipe = Some(recipe);
                bridge = Some(generated);
            }
            if walls
                .layers
                .get(wall_contact_partitions.len())
                .is_none_or(|expected| {
                    expected.object_id != wall.object_id || expected.slab != wall.slab
                })
            {
                return Err(fail(
                    "wall_binding",
                    "Wall and source-surface layer order differs",
                    5,
                ));
            }
            let wall_partition = fill::partition_contact_wall_paths(
                &source_sections,
                frozen,
                wall,
                &policy.accuracy,
                &features,
                budget,
            )?;
            if selected_bridge.is_some() && wall_partition.is_some() {
                return Err(fail(
                    "bridge_contact_scope",
                    "One wall cannot carry two material partitions",
                    1,
                ));
            }
            if selected_bridge.is_some() {
                let generated = bridge.as_ref().expect("bridge just generated");
                let partition = fill::partition_bridge_wall_paths(
                    wall,
                    section,
                    &generated.target,
                    &generated.paths,
                    &generated.sha256,
                    &features,
                    &policy.accuracy,
                    budget,
                )?;
                save!("bridge-wall-partition.json", &partition);
                budget.metadata(&partition.dependencies)?;
                dependencies.extend(partition.dependencies.clone());
                budget.metadata(&partition.paths)?;
                for path in &partition.paths {
                    if paths.insert(path.id.clone(), path.clone()).is_some() {
                        return Err(fail("path_collision", &path.id, 5));
                    }
                }
                bridge_wall_partition = Some(partition);
            } else if let Some(partition) = &wall_partition {
                save!(
                    &format!(
                        "wall-contact-partition-{:06}.json",
                        wall_contact_partitions.len()
                    ),
                    partition
                );
                budget.metadata(&partition.dependencies)?;
                dependencies.extend(partition.dependencies.clone());
                budget.metadata(&partition.paths)?;
                for path in &partition.paths {
                    if paths.insert(path.id.clone(), path.clone()).is_some() {
                        return Err(fail("path_collision", &path.id, 5));
                    }
                }
            } else {
                for (id, path) in &wall.paths {
                    if paths.insert(id.clone(), path.clone()).is_some() {
                        return Err(fail("path_collision", id, 5));
                    }
                }
                dependencies.extend(wall.dependencies.clone());
            }
            wall_contact_partitions.push(wall_partition);
            let mut fill_policy = policy.fill(wall.slab.index);
            // A slab with no actual wall has no wall to overlap. Its effective
            // maximum reach is zero, while the caller's whole-source policy
            // and the fill producer's classic-spacing cap remain unchanged.
            // The resulting FillResult/recipe retain this stricter slab value.
            if wall.paths.is_empty() {
                fill_policy.wall_overlap_mm = 0.;
            }
            let interior_kind = if policy.solid {
                fill::FillKind::InternalSolid
            } else {
                fill::FillKind::Sparse {
                    fraction: policy.sparse_fraction,
                }
            };
            // Only source-declared contact slicing considers this alternative.
            // It is a producer choice, never a foundation or eligibility grant.
            let carried_axis = if let Some(recipe) = &sections.contact_layer_recipe {
                budget.charge(0, recipe.contacts.len() as u64)?;
                recipe
                    .contacts
                    .iter()
                    .any(|contact| {
                        contact.model_object_id == wall.object_id
                            && contact.model_bottom_tick < wall.slab.bottom
                    })
                    .then(|| carried_contact_solid_axis(&fills, &wall.object_id, &wall.slab))
                    .flatten()
            } else {
                None
            };
            // All of the requested bridge area must replace existing fill
            // ownership, not add material to a source/wall gap. A perimeter
            // path on this slab was refused above. Ordinary products below are
            // generated anew on each exact remaining domain.
            if let Some(generated) = bridge.as_ref().filter(|_| selected_bridge.is_some()) {
                let outside = generated
                    .target
                    .boolean(
                        &section.polygons,
                        p::BooleanOp::Difference,
                        &policy.accuracy,
                        budget,
                    )
                    .map_err(|mut error| {
                        error.message = format!(
                            "bridge source-target recheck, object {id}, layer {}: {}",
                            wall.slab.index, error.message
                        );
                        error
                    })?
                    .polygons;
                if !outside.regions.is_empty() {
                    return Err(fail(
                        "bridge_target_unowned",
                        "Bridge target leaves its exact source section",
                        1,
                    ));
                }
            }
            let first_fill_index = fills.len();
            for (target, kind, proof_kind) in [
                (&domains.top, fill::FillKind::Top, None),
                (
                    &domains.bottom,
                    fill::FillKind::Bottom,
                    Some(l::ContactFillKind::Bottom),
                ),
                (
                    &domains.internal_solid,
                    fill::FillKind::InternalSolid,
                    Some(l::ContactFillKind::InternalSolid),
                ),
                (
                    &domains.sparse,
                    interior_kind,
                    if policy.solid {
                        Some(l::ContactFillKind::InternalSolid)
                    } else {
                        None
                    },
                ),
            ] {
                let remaining = if selected_bridge.is_some() {
                    Some(
                        target
                            .boolean(
                                &bridge.as_ref().expect("bridge just generated").target,
                                p::BooleanOp::Difference,
                                &policy.accuracy,
                                budget,
                            )
                            .map_err(|mut error| {
                                error.message = format!(
                                    "bridge birth {kind:?} target subtraction, object {id}, layer {}: {}",
                                    wall.slab.index, error.message
                                );
                                error
                            })?
                            .polygons,
                    )
                } else {
                    None
                };
                let target = remaining.as_ref().unwrap_or(target);
                if target.regions.is_empty() {
                    continue;
                }
                // The bridge cut can split one original surface role into
                // disconnected ownership regions. Preserve every region,
                // including a corner with no printable bead, and let the
                // unchanged producer prove each against the same source wall.
                // This avoids a second offset of their combined allowance;
                // it does not turn bridge material into fill/wall backing.
                let components = if selected_bridge.is_some() && target.regions.len() > 1 {
                    let count = target.regions.len();
                    let bytes = count
                        .checked_mul(std::mem::size_of::<p::PolygonSet>())
                        .ok_or_else(|| {
                            fail(
                                "resource_budget",
                                "Bridge fill component inventory overflow",
                                1,
                            )
                        })?;
                    budget.charge(bytes as u64, count as u64)?;
                    let mut parts = Vec::with_capacity(count);
                    for region in 0..count {
                        parts.push(target.select_region(region, &policy.accuracy, budget)?);
                    }
                    Some(parts)
                } else {
                    None
                };
                let first_component_fill = fills.len();
                for component in 0..components.as_ref().map_or(1, Vec::len) {
                    let target = components
                        .as_ref()
                        .map_or(target, |parts| &parts[component]);
                    let mut domain_policy = fill_policy.clone();
                    if matches!(kind, fill::FillKind::InternalSolid) {
                        if let Some(axis) = carried_axis {
                            domain_policy.axis = axis;
                        }
                    }
                    let product = if matches!(kind, fill::FillKind::Top) {
                        if let Some(backing) = bridge
                            .as_ref()
                            .filter(|_| selected_bridge.is_some())
                            .and_then(fill::BridgeResult::junction_backing)
                        {
                            fill::fill_region_with_junction_backing(
                                fill::LayerInput {
                                    section,
                                    walls: wall,
                                },
                                target,
                                kind,
                                &features,
                                &domain_policy,
                                backing,
                                budget,
                            )
                        } else {
                            fill::fill_region_from_source(
                                &source_sections,
                                fill::LayerInput {
                                    section,
                                    walls: wall,
                                },
                                target,
                                kind,
                                &features,
                                &domain_policy,
                                budget,
                            )
                        }
                    } else if policy.prior_aligned_sparse
                        && matches!(kind, fill::FillKind::Sparse { .. })
                    {
                        budget.charge(0, fills.len() as u64)?;
                        let mut prior = fills.iter().filter(|previous| {
                            previous.object_id == wall.object_id
                                && previous.slab.top == wall.slab.bottom
                                && matches!(previous.kind, fill::FillKind::Sparse { .. })
                        });
                        let previous = prior.next();
                        if prior.next().is_some() || (previous.is_some() && components.is_some()) {
                            return Err(fail(
                                "sparse_prior_scope",
                                "Prior-aligned sparse fill needs one unsplit adjacent actual sparse product",
                                1,
                            ));
                        }
                        if let Some(previous) = previous {
                            fill::fill_prior_aligned_from_source(
                                &source_sections,
                                fill::LayerInput { section, walls: wall },
                                target, kind, &features, &domain_policy, previous, budget,
                            )
                            .map(|(product, _)| product)
                        } else {
                            fill::fill_region_from_source(
                                &source_sections,
                                fill::LayerInput { section, walls: wall },
                                target, kind, &features, &domain_policy, budget,
                            )
                        }
                    } else {
                        fill::fill_region_from_source(
                            &source_sections,
                            fill::LayerInput {
                                section,
                                walls: wall,
                            },
                            target,
                            kind,
                            &features,
                            &domain_policy,
                            budget,
                        )
                    }
                    .map_err(|mut error| {
                        if selected_bridge.is_some() {
                            error.message = format!(
                                "bridge birth {kind:?} fill generation, object {id}, layer {}: {}",
                                wall.slab.index, error.message
                            );
                        }
                        error
                    })?;
                    // Independent producer calls cannot double-deposit where two
                    // selected source regions touch through permitted wall reach.
                    // Refuse any positive-area footprint intersection before
                    // publishing a fill or creating its replay recipe.
                    if components.is_some() {
                        for previous in &fills[first_component_fill..] {
                            let overlap = previous
                                .coverage
                                .boolean(
                                    &product.coverage,
                                    p::BooleanOp::Intersection,
                                    &policy.accuracy,
                                    budget,
                                )?
                                .polygons;
                            if !overlap.regions.is_empty() {
                                return Err(fail(
                                    "bridge_fill_overlap",
                                    "Disconnected bridge-carved fill components double-deposit",
                                    1,
                                ));
                            }
                        }
                    }
                    let index = fills.len();
                    save!(&format!("fill-{index:06}.json"), &product);
                    for issue in &product.issues {
                        // These two obligations are reconciled against complete
                        // actual products below. Every original issue and strict
                        // residual remains unchanged in fill-N.json.
                        if !matches!(
                            issue.code.as_str(),
                            "foundation_unclassified" | "incomplete_solid"
                        ) {
                            gates.push(Gate::new("fill", &issue.code, &issue.message));
                        }
                    }
                    let partition = fill::partition_contact_paths(
                        &source_sections,
                        frozen,
                        &product,
                        &features,
                        budget,
                    )?;
                    if let Some(partition) = &partition {
                        save!(&format!("contact-partition-{index:06}.json"), partition);
                        budget.metadata(&partition.dependencies)?;
                        dependencies.extend(partition.dependencies.clone());
                    }
                    let actual_paths = partition
                        .as_ref()
                        .map_or(product.paths.as_slice(), |p| p.paths.as_slice());
                    budget.metadata(&actual_paths)?;
                    for path in actual_paths {
                        if paths.insert(path.id.clone(), path.clone()).is_some() {
                            return Err(fail("path_collision", &path.id, 5));
                        }
                    }
                    recipes.push(
                        proof_kind
                            .map(|kind| {
                                let mut recipe = l::FillGeneration::new(
                                    wall.object_id.clone(),
                                    wall.slab.index,
                                    target.clone(),
                                    kind,
                                    &wall_policy,
                                    &domain_policy,
                                )?;
                                recipe.section_policy = sections.section_policy;
                                if partition.is_some() {
                                    recipe.fill_path_policy =
                                        fill::FillPathPolicy::DeclaredContacts;
                                }
                                Ok::<_, l::LoweringFailure>(recipe)
                            })
                            .transpose()?,
                    );
                    fills.push(product);
                    contact_partitions.push(partition);
                }
            }
            if selected_bridge.is_some() {
                let generated = bridge.as_ref().expect("bridge just generated");
                budget.metadata(&generated.paths)?;
                for path in &generated.paths {
                    if paths.insert(path.id.clone(), path.clone()).is_some() {
                        return Err(fail("path_collision", &path.id, 5));
                    }
                }
                // Junctions are independently rooted, bridge-owned paths.
                // They are not anchor rows and never enter the wall partition.
                budget.metadata(&generated.junction_paths)?;
                for path in &generated.junction_paths {
                    if paths.insert(path.id.clone(), path.clone()).is_some() {
                        return Err(fail("path_collision", &path.id, 5));
                    }
                }
                // The bridge recipe includes the already-retained prior report
                // edges. Add only new anchor-before-bridge prerequisites.
                for edge in &generated.dependencies {
                    budget.charge(0, dependencies.len() as u64 + 1)?;
                    if !dependencies.contains(edge) {
                        budget.metadata(edge)?;
                        dependencies.push(edge.clone());
                    }
                }
            }
            let layer_fills = &fills[first_fill_index..];
            let acceptance = budget.temporary(|b| {
                let row = quality::evaluate_layer_with_bridge(
                    section,
                    wall,
                    layer_fills,
                    bridge.as_ref().filter(|_| selected_bridge.is_some()),
                    bridge_wall_partition
                        .as_ref()
                        .filter(|_| selected_bridge.is_some()),
                    first_fill_index,
                    &wall_policy,
                    &quality_bounds,
                    b,
                )
                .map_err(|mut error| {
                    if selected_bridge.is_some() {
                        error.message = format!(
                            "bridge birth layer quality, object {id}, layer {}: {}",
                            wall.slab.index, error.message
                        );
                    }
                    error
                })?;
                // The budget reserves no bytes (planar::budget); there is no
                // ownership difference to account for the escaping report.
                Ok((row, 0))
            })?;
            quality.push(acceptance);
            let acceptance = quality
                .last()
                .expect("Just adopted the complete layer report");
            if !acceptance.accepted {
                budget.charge(2048 + id.len() as u64, 1)?;
                gates.push(Gate::new("geometry", "nominal_layer_quality", format!(
                    "{id} layer {} fails whole-source nominal geometry: {:?}; inspect quality.json and unchanged fill artifacts.",
                    wall.slab.index, acceptance.checks)));
                for (offset, product) in layer_fills.iter().enumerate() {
                    if !matches!(product.kind, fill::FillKind::Sparse { .. })
                        && !product.complete_nominal_solid
                    {
                        budget.charge(1024 + id.len() as u64, 1)?;
                        gates.push(Gate::new("fill", "incomplete_solid", format!(
                            "{id} layer {} retains unqualified solid residual; inspect fill-{:06}.json and quality.json.",
                            wall.slab.index, first_fill_index + offset)));
                    }
                }
            }
        }
    }
    if bridge_request.is_some() && bridge.is_none() {
        return Err(fail(
            "bridge_layer_absent",
            "Requested bridge object/slab is absent from complete source sections",
            2,
        ));
    }
    if wall_contact_partitions.len() != walls.layers.len() {
        return Err(fail(
            "wall_binding",
            "Wall and contact partition inventories differ",
            5,
        ));
    }
    save!("quality.json", &quality);
    if paths.is_empty() {
        return Err(fail(
            "empty_native_paths",
            "No native material paths survived.",
            1,
        ));
    }
    budget.metadata(&paths)?;
    let mut intent = if m::validation_reads::is_active() || bridge_request.is_some() {
        d::DepositionPlan::new_with_budget(frozen, paths, dependencies, limits, budget)?
    } else {
        d::DepositionPlan::new(frozen, paths, dependencies, limits)?
    };
    // The producers that generated each path declare its purpose: the wall
    // generator's offset level, the fill producer's kind, the bridge
    // producer's row/junction role. Each declaration carries the producer's
    // own path, the recipe the producer ran and the hash of the product the
    // path came from. The intent must carry every declared path unchanged and
    // every partition's traversal order; nothing is regenerated.
    let mut purpose_recipes = Vec::new();
    let mut declared = Vec::new();
    let wall_level = |wall: &walls::LayerWalls, original: &str| -> Result<u32> {
        wall.wall_levels.get(original).copied().ok_or_else(|| {
            fail(
                "purpose_generator",
                format!("Wall path {original} lacks its generating offset level."),
                5,
            )
        })
    };
    for (wall, partition) in walls.layers.iter().zip(&wall_contact_partitions) {
        if wall.paths.is_empty() {
            continue;
        }
        let recipe_index = purpose_recipes.len();
        let is_bridge_layer = bridge_request.is_some_and(|request| {
            request.object_id == wall.object_id && request.layer_index == wall.slab.index
        });
        let mut recipe = d::NativeGenerationRecipe::walls(
            wall.object_id.clone(),
            wall.slab.index,
            &wall_policy,
        );
        recipe.section_policy = sections.section_policy;
        if partition.is_some() {
            recipe.fill_path_policy = fill::FillPathPolicy::DeclaredContacts;
        }
        if is_bridge_layer {
            if partition.is_some() {
                return Err(fail(
                    "purpose_policy",
                    "Bridge layer wall has two partitions",
                    5,
                ));
            }
            let foundation = bridge_recipe.as_ref().expect("bridge foundation created");
            let selected = bridge_wall_partition
                .as_ref()
                .expect("bridge wall partition created");
            let generated = bridge.as_ref().expect("bridge just generated");
            require_bridge_partition_intent(wall, selected, generated, &intent, budget)?;
            recipe = d::NativeGenerationRecipe::bridge_walls(
                wall.object_id.clone(),
                wall.slab.index,
                &wall_policy,
                foundation,
            );
            recipe.section_policy = sections.section_policy;
            let result = m::canonical_hash_bounded(&(wall, selected), budget)?;
            for path in &selected.paths {
                let original = selected
                    .pieces
                    .iter()
                    .find(|piece| piece.retained_path_id.as_deref() == Some(path.id.as_str()))
                    .map_or(path.id.as_str(), |piece| piece.original_path_id.as_str());
                declared.push(d::DeclaredPurpose {
                    recipe: recipe_index,
                    path,
                    purpose: d::NativePathPurpose::Wall {
                        offset_index: wall_level(wall, original)?,
                    },
                    result_sha256: result.clone(),
                });
            }
            // Junctions are independently rooted bridge-owned paths; they
            // never become anchored rows.
            for (paths, purpose) in [
                (&generated.paths, d::NativePathPurpose::AnchoredBridge),
                (
                    &generated.junction_paths,
                    d::NativePathPurpose::SupportedJunction,
                ),
            ] {
                for path in paths {
                    declared.push(d::DeclaredPurpose {
                        recipe: recipe_index,
                        path,
                        purpose: purpose.clone(),
                        result_sha256: foundation.generation_sha256.clone(),
                    });
                }
            }
        } else if let Some(partition) = partition {
            fill::require_contact_partition_intent(partition, &intent, budget)?;
            let result = m::canonical_hash_bounded(&(wall, partition), budget)?;
            for path in &partition.paths {
                let original = partition
                    .pieces
                    .iter()
                    .find(|piece| piece.path_id == path.id)
                    .map_or(path.id.as_str(), |piece| piece.original_path_id.as_str());
                declared.push(d::DeclaredPurpose {
                    recipe: recipe_index,
                    path,
                    purpose: d::NativePathPurpose::Wall {
                        offset_index: wall_level(wall, original)?,
                    },
                    result_sha256: result.clone(),
                });
            }
        } else {
            let result = m::canonical_hash_bounded(wall, budget)?;
            for (id, path) in &wall.paths {
                declared.push(d::DeclaredPurpose {
                    recipe: recipe_index,
                    path,
                    purpose: d::NativePathPurpose::Wall {
                        offset_index: wall_level(wall, id)?,
                    },
                    result_sha256: result.clone(),
                });
            }
        }
        purpose_recipes.push(recipe);
    }
    for (index, product) in fills.iter().enumerate() {
        if !product.paths.is_empty() {
            budget.charge(0, sections.objects.len() as u64)?;
            let (object, surface) = sections
                .objects
                .iter()
                .zip(&surfaces)
                .find(|(object, _)| {
                    object
                        .first()
                        .is_some_and(|s| s.object.id == product.object_id)
                })
                .ok_or_else(|| {
                    fail(
                        "section_binding",
                        "Missing complete object exposure policy",
                        5,
                    )
                })?;
            budget.charge(0, object.len() as u64)?;
            let slot = object
                .iter()
                .position(|section| section.slab.index == product.slab.index)
                .ok_or_else(|| fail("section_binding", "Missing fill source slab", 5))?;
            let domains = surface
                .layers
                .get(slot)
                .filter(|domains| domains.slab == product.slab)
                .ok_or_else(|| fail("section_binding", "Fill/source exposure slab differs", 5))?;
            let adjacent = [
                slot.checked_sub(1)
                    .and_then(|i| object.get(i))
                    .map(|s| &s.polygons),
                slot.checked_add(1)
                    .and_then(|i| object.get(i))
                    .map(|s| &s.polygons),
            ];
            // Generation stays useful when an exposure-dependent role cannot
            // be established (for example exposed solid under zero shells).
            // Keep every path and its volume; withhold only its purpose recipe.
            // Replay remains strict if a caller supplies such a false recipe.
            match domains.require_fill_target(
                &product.target,
                product.kind,
                policy.solid,
                adjacent,
                &policy.accuracy,
                budget,
            ) {
                Ok(()) => {}
                Err(error) if error.code == "purpose_surface_mismatch" => continue,
                Err(error) => return Err(error.into()),
            }
            budget.metadata(&(
                &product.object_id,
                &product.target,
                &product.policy,
                &wall_policy,
                &surface.policy,
            ))?;
            let mut recipe = d::NativeGenerationRecipe::fill(
                product.object_id.clone(),
                product.slab.index,
                &wall_policy,
                product.target.clone(),
                product.kind,
                &product.policy,
                &surface.policy,
                policy.solid,
            );
            if matches!(product.kind, fill::FillKind::Sparse { .. }) {
                recipe = recipe.with_profile_sparse_lattice()?;
            }
            if let Some(choice) = &product.prior_aligned_sparse {
                recipe = recipe.with_prior_aligned_sparse(
                    choice,
                    &policy.fill(product.slab.index),
                )?;
            }
            if let Some(backing) = &product.junction_backing {
                recipe = recipe.with_junction_backing_generation(&backing.generation_sha256)?;
            }
            recipe.section_policy = sections.section_policy;
            if contact_partitions[index].is_some() {
                recipe.fill_path_policy = fill::FillPathPolicy::DeclaredContacts;
            }
            let recipe_index = purpose_recipes.len();
            let (actual_paths, result) = match &contact_partitions[index] {
                Some(partition) => {
                    fill::require_contact_partition_intent(partition, &intent, budget)?;
                    (
                        partition.paths.as_slice(),
                        m::canonical_hash_bounded(&(product, partition), budget)?,
                    )
                }
                None => (
                    product.paths.as_slice(),
                    m::canonical_hash_bounded(product, budget)?,
                ),
            };
            for path in actual_paths {
                declared.push(d::DeclaredPurpose {
                    recipe: recipe_index,
                    path,
                    purpose: d::NativePathPurpose::Fill { kind: product.kind },
                    result_sha256: result.clone(),
                });
            }
            purpose_recipes.push(recipe);
        }
    }
    if !purpose_recipes.is_empty() {
        intent = intent.with_purposes(&purpose_recipes, &declared, limits, budget)?;
    }
    save!("intent.json", &intent);

    Ok(GeneratedNative {
        source_sections,
        walls,
        surfaces,
        fills,
        quality,
        contact_partitions,
        wall_contact_partitions,
        recipes,
        bridge,
        bridge_recipe,
        bridge_wall_partition,
        intent,
        gates,
    })
}

#[cfg(test)]
#[path = "layer_gate_tests.rs"]
mod layer_gate_tests;

#[cfg(test)]
#[path = "fill_gate_tests.rs"]
mod fill_gate_tests;

#[derive(Serialize)]
pub struct PlateProducts {
    pub sections: p::SectionedPlan,
    pub walls: walls::WallPlan,
    pub surfaces: Vec<fill::SurfaceLayers>,
    pub fills: Vec<fill::FillResult>,
    pub quality: Vec<quality::LayerAcceptance>,
}
#[derive(Serialize)]
pub struct PreparedPlate {
    pub instances: BTreeMap<String, PlateProducts>,
    pub route: NativeExecution,
}
pub fn compose_plate(
    plate: &crate::native_plate::FrozenPlate,
    policy: &NativePolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedPlate> {
    compose_plate_replay(plate, policy, machine, budget, None, retain)
}

/// Structural checks of the bridge layer's wall partition and bridge product
/// against the intent they were assembled into: no original wall of the layer
/// and no bridge-owned wall fragment is still deposited, and every traversal
/// and anchor prerequisite the producers emitted is carried by the intent.
fn require_bridge_partition_intent(
    wall: &walls::LayerWalls,
    selected: &fill::BridgeWallPartition,
    generated: &fill::BridgeResult,
    intent: &d::DepositionPlan,
    budget: &mut p::WorkBudget,
) -> Result<()> {
    for id in wall.paths.keys() {
        budget.checkpoint()?;
        if intent.paths.contains_key(id) {
            return Err(fail(
                "purpose_path_mismatch",
                format!("Original bridge-owned wall {id} remains deposited"),
                5,
            ));
        }
    }
    for piece in &selected.pieces {
        if piece.retained_path_id.is_none() && intent.paths.contains_key(&piece.path_id) {
            return Err(fail(
                "purpose_path_mismatch",
                format!("Bridge-owned wall fragment {} remains deposited", piece.path_id),
                5,
            ));
        }
    }
    for edge in selected.dependencies.iter().chain(&generated.dependencies) {
        budget.checkpoint()?;
        if !intent.dependencies.contains(edge) {
            return Err(fail(
                "purpose_order",
                "A bridge wall traversal or anchor prerequisite is absent from the intent",
                5,
            ));
        }
    }
    Ok(())
}

pub(super) fn compose_plate_replay(
    plate: &crate::native_plate::FrozenPlate,
    policy: &NativePolicy,
    machine: &l::MachineProfile,
    budget: &mut p::WorkBudget,
    archived_schedule: Option<&scheduling::ScheduleOutcome>,
    mut retain: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<PreparedPlate> {
    crate::native_plate::verify_plate(plate, budget)?;
    plate.check_policy(policy)?;
    plate.ordinary_scope()?;
    policy.validate()?;
    machine.validate(&policy.limits)?;
    if policy.process.contact_process.is_some()
        || policy.process.bridge_process.is_some()
        || policy.scheduler.bridge_process.is_some()
    {
        return Err(fail(
            "unsupported_plate_scope",
            "Plate contact/bridge process binding requires scoped replay",
            2,
        ));
    }
    let mut instances = BTreeMap::new();
    let mut intents = BTreeMap::new();
    let mut gates = Vec::new();
    for instance in &plate.request().instances {
        let prefix = format!(
            "instance-{}",
            crate::evidence::digest_bytes(instance.id.as_bytes())
        );
        let generated = generate_native(
            plate.placed(&instance.id)?,
            policy,
            budget,
            |name, bytes| retain(&format!("{prefix}/{name}"), bytes),
        )?;
        if generated.contact_partitions.iter().any(Option::is_some)
            || generated
                .wall_contact_partitions
                .iter()
                .any(Option::is_some)
            || generated
                .intent
                .paths
                .values()
                .any(|p| p.role != d::ExtrusionRole::Model)
        {
            return Err(fail(
                "unsupported_plate_scope",
                format!(
                    "Instance {} generated contact/bridge/auxiliary paths",
                    instance.id
                ),
                2,
            ));
        }
        for mut gate in generated.gates {
            gate.message = format!("{}: {}", instance.id, gate.message);
            gates.push(gate);
        }
        intents.insert(instance.id.clone(), generated.intent);
        instances.insert(
            instance.id.clone(),
            PlateProducts {
                sections: generated.source_sections.into_sections(),
                walls: generated.walls,
                surfaces: generated.surfaces,
                fills: generated.fills,
                quality: generated.quality,
            },
        );
    }
    budget.metadata(plate)?;
    let intent = d::DepositionPlan::from_plate(plate.clone(), intents, &policy.limits, budget)?;
    retain_stage(
        "intent.json",
        &intent,
        budget,
        &mut retain,
    )?;
    let models: Vec<_> = intent.paths.keys().cloned().collect();
    let foundation = f::classify(&intent, &models, &policy.accuracy, &policy.limits, budget)?;
    retain_stage(
        "foundation.json",
        &foundation,
        budget,
        &mut retain,
    )?;
    let ownership = intent
        .plate_bindings
        .as_ref()
        .ok_or_else(|| fail("plate_identity", "Missing complete plate ownership", 5))?;
    for (id, products) in &instances {
        retain_unclassified_fill_gates(
            &products.fills,
            None,
            Some((id, ownership)),
            &foundation,
            &mut gates,
            budget,
        )?;
    }
    for w in &foundation.models {
        match &w.classification {
            f::FoundationClass::BedFounded | f::FoundationClass::SelfSupported { .. } => {}
            f::FoundationClass::Unsupported { code, .. } => {
                gates.push(Gate::new("foundation", code, &w.path_id))
            }
            _ => {
                return Err(fail(
                    "unsupported_plate_scope",
                    format!("{} requires contact/bridge process ancestry", w.path_id),
                    2,
                ));
            }
        }
    }
    let route = finish_native(
        intent,
        foundation,
        &[],
        &[],
        &[],
        &[],
        policy,
        machine,
        budget,
        archived_schedule,
        gates,
        &mut retain,
    )?;
    Ok(PreparedPlate { instances, route })
}
