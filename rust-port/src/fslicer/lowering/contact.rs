//! Fixed captured QIDI contact-bottom fill process. Geometry/rooting is supplied
//! by FS06 and re-derived; this does not qualify firmware, walls or physical fill.
use super::*;
use crate::{deposition as d, native_foundation as f, planar as p};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeProcessKind {
    /// Explicitly selected straight fill row; never inferred from object names.
    ContactBottomFill,
    ContactBottomWall,
    AnchoredBridge,
    SupportedJunction,
    BridgeDependent,
    Ordinary,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessAttribution {
    pub binding_sha256: String,
    pub path_id: String,
    pub kind: NativeProcessKind,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactBottomProcess {
    pub path_sha256: String,
    pub fill_result_sha256: String,
    /// Raw FillResult path geometry identity for Original; the complete
    /// ContactPathPartition hash for DeclaredContacts when a split exists.
    /// The latter includes every boundary/outside fragment, never just selection.
    pub path_geometry_sha256: String,
    pub requested_feed_mm_s: f64,
    pub volumetric_limit_mm3_s: f64,
    pub excluded_from_layer_slowdown: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactWallProcess {
    pub path_sha256: String,
    pub wall_result_sha256: String,
    pub partition_sha256: String,
    pub requested_feed_mm_s: f64,
    pub volumetric_limit_mm3_s: f64,
    pub excluded_from_layer_slowdown: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactProcessBinding {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub schedule_sha256: String,
    pub deposition_sha256: String,
    pub frozen_plan_sha256: String,
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub profile_sha256: BTreeMap<String, String>,
    pub effective_settings_sha256: String,
    pub machine_snapshot_sha256: String,
    pub reference_sha256: String,
    pub source_sha256: BTreeMap<String, String>,
    pub foundation: f::FoundationReport,
    pub selected_fill: BTreeMap<String, ContactBottomProcess>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub selected_walls: BTreeMap<String, ContactWallProcess>,
    pub material_process_sha256: String,
    pub fill_provenance: Vec<FillProvenance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wall_provenance: Vec<WallProvenance>,
    /// No additional first/top/sub-layer factor is invented by this scope.
    pub flow_scope: String,
}
impl ContactProcessBinding {
    pub fn content_hash(&self) -> Result<String, LoweringFailure> {
        let mut value =
            serde_json::to_value(self).map_err(|e| fail("invalid_document", e.to_string()))?;
        value.as_object_mut().unwrap().remove("sha256");
        hash(&value)
    }
    pub fn verify(
        &self,
        schedule: &d::ScheduledPlan,
        machine: &MachineProfile,
        l: &d::Limits,
    ) -> Result<(), LoweringFailure> {
        if self.sha256 != self.content_hash()? {
            return Err(fail("stale_hash", "Contact process binding changed."));
        }
        let actual = resolve_contact_process_with_walls(
            schedule,
            &self.foundation,
            &self.selected_fill.keys().cloned().collect::<Vec<_>>(),
            &self.fill_provenance,
            &self.selected_walls.keys().cloned().collect::<Vec<_>>(),
            &self.wall_provenance,
            machine,
            l,
        )?;
        if self != &actual {
            return Err(fail(
                "contact_process_mismatch",
                "Contact process differs from re-derived foundation, intent or fixed profile rules.",
            ));
        }
        Ok(())
    }
}

/// Selection is explicit native process intent, not recovered donor attribution.
/// This first branch accepts horizontal straight fill rows only; contour/wall
/// and anchored circular-bridge processes are not relabelled or inferred.
pub fn resolve_contact_process(
    schedule: &d::ScheduledPlan,
    foundation: &f::FoundationReport,
    selected_fill: &[String],
    provenance: &[FillProvenance],
    machine: &MachineProfile,
    l: &d::Limits,
) -> Result<ContactProcessBinding, LoweringFailure> {
    resolve_contact_process_with_walls(
        schedule,
        foundation,
        selected_fill,
        provenance,
        &[],
        &[],
        machine,
        l,
    )
}

/// Wall selection is separate from fill selection and is bound to a complete
/// regenerated FS05 layer plus every contact/outside material fragment.
pub fn resolve_contact_process_with_walls(
    schedule: &d::ScheduledPlan,
    foundation: &f::FoundationReport,
    selected_fill: &[String],
    provenance: &[FillProvenance],
    selected_walls: &[String],
    wall_provenance: &[WallProvenance],
    machine: &MachineProfile,
    l: &d::Limits,
) -> Result<ContactProcessBinding, LoweringFailure> {
    schedule.validate(l)?;
    machine.validate(l)?;
    let d::ScheduleSource::Native { intent } = &schedule.source else {
        return Err(fail(
            "not_native_intent",
            "Contact process requires native intent.",
        ));
    };
    let (selected, walls, material, profiles) = resolve_contact_basis_with_walls(
        intent,
        foundation,
        selected_fill,
        provenance,
        selected_walls,
        wall_provenance,
        machine,
        l,
    )?;
    let positions: BTreeMap<_, _> = schedule
        .events
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();
    for edge in &foundation.dependencies {
        if positions
            .get(edge.before.as_str())
            .zip(positions.get(edge.after.as_str()))
            .is_none_or(|(a, b)| a >= b)
        {
            return Err(fail(
                "foundation_order",
                "Schedule violates a re-derived pin-root/contact prerequisite.",
            ));
        }
    }
    let mut result = ContactProcessBinding {
        schema: if selected_walls.is_empty() {
            "3dp/contact-bottom-process/1"
        } else {
            "3dp/contact-bottom-process/2"
        }.into(), sha256: String::new(),
        implementation_sha256: implementation_sha256(), schedule_sha256: schedule.sha256.clone(),
        deposition_sha256: intent.sha256.clone(), frozen_plan_sha256: hash(&intent.manufacturing)?,
        request_sha256: intent.manufacturing.request_sha256().into(),
        candidate_sha256: intent.manufacturing.candidate_sha256().into(),
        profile_sha256: profiles, effective_settings_sha256: machine.reference_profile_sha256.clone(),
        machine_snapshot_sha256: machine.snapshot_sha256.clone(), reference_sha256: machine.reference_sha256.clone(),
        source_sha256: source_hashes(), foundation: foundation.clone(), selected_fill: selected,
        selected_walls: walls, material_process_sha256: material.sha256,
        fill_provenance: provenance.to_vec(), wall_provenance: wall_provenance.to_vec(),
        flow_scope: if selected_walls.is_empty() {
            "fixed captured print/initial/top factors 1; no additional sublayer factor inferred; ordinary native desired geometry retained; Bottom/InternalSolid are requested kinds, not independently classified surfaces; generation walls are recipe-bound and not yet reconciled with deposited FS08 wall paths; contact walls/internal thick bridges and donor-wide role parity pending"
        } else {
            "fixed captured print/initial/top factors 1; no additional sublayer factor inferred; selected straight generated fill or wall fragments retain desired geometry and exact source partition; full-object wall coverage, internal/thick bridges and donor-wide role parity pending"
        }.into(),
    };
    result.sha256 = result.content_hash()?;
    Ok(result)
}

/// Existing contact rules independent of deposition order. The public final
/// binding still checks every foundation edge and retains schedule_sha256.
pub(super) fn resolve_contact_basis(
    intent: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    selected_fill: &[String],
    provenance: &[FillProvenance],
    machine: &MachineProfile,
    l: &d::Limits,
) -> Result<
    (
        BTreeMap<String, ContactBottomProcess>,
        MaterialProcess,
        BTreeMap<String, String>,
    ),
    LoweringFailure,
> {
    let (fill, _, material, profiles) = resolve_contact_basis_with_walls(
        intent,
        foundation,
        selected_fill,
        provenance,
        &[],
        &[],
        machine,
        l,
    )?;
    Ok((fill, material, profiles))
}

pub(super) fn resolve_contact_basis_with_walls(
    intent: &d::DepositionPlan,
    foundation: &f::FoundationReport,
    selected_fill: &[String],
    provenance: &[FillProvenance],
    selected_walls: &[String],
    wall_provenance: &[WallProvenance],
    machine: &MachineProfile,
    l: &d::Limits,
) -> Result<
    (
        BTreeMap<String, ContactBottomProcess>,
        BTreeMap<String, ContactWallProcess>,
        MaterialProcess,
        BTreeMap<String, String>,
    ),
    LoweringFailure,
> {
    intent.validate(l)?;
    machine.validate(l)?;
    if selected_fill.len().saturating_add(selected_walls.len()) == 0
        || selected_fill.len().saturating_add(selected_walls.len()) > l.max_events
    {
        return Err(fail(
            "contact_selection",
            "Select a nonempty bounded set of contact fill/wall paths.",
        ));
    }
    if provenance.len().saturating_add(wall_provenance.len()) == 0
        || provenance.len().saturating_add(wall_provenance.len()) > l.max_events
    {
        return Err(fail(
            "fill_provenance",
            "A bounded real FS05/FS06 generation proof is required.",
        ));
    }
    let material = super::material::resolve(intent.manufacturing.single()?, machine, l)?
        .ok_or_else(|| {
            fail(
                "contact_profile",
                "Contact process requires the captured material binding.",
            )
        })?;
    let request = intent.manufacturing.single()?.request().declaration();
    let mut budget =
        p::WorkBudget::new(&request.resources).map_err(|e| fail(&e.code, e.message))?;
    budget
        .temporary(|b| {
            f::verify(foundation, intent, l, b)?;
            Ok(((), 0)) // the re-derived report is destroyed by verify
        })
        .map_err(|e| fail(&e.code, e.message))?;
    let profiles: BTreeMap<String, String> = BTreeMap::from([
        ("machine".into(), request.machine.profile.sha256.clone()),
        ("process".into(), request.process.profile.sha256.clone()),
        ("material".into(), request.material.profile.sha256.clone()),
    ]);
    let expected: BTreeMap<String, String> = BTreeMap::from([
        (
            "machine".into(),
            "ca0a7633d4c8a606e94f769751996d9c0e788ab4945124ba15a77bfec77f8f37".into(),
        ),
        (
            "process".into(),
            "6eb86dbfe027b1bfbb78f2227ad308748ced6850fcf3fb6f1fd69ab67a5fe7db".into(),
        ),
        (
            "material".into(),
            "5ffce880a0febc4c6628a848f7fd580a28f76727adeb302119607215e3c91bc9".into(),
        ),
    ]);
    if profiles != expected {
        return Err(fail(
            "contact_profile",
            "Contact process requires the exact captured three input profiles.",
        ));
    }
    // Reopen all profiles and their bound fan channels, rather than trusting a
    // declaration that merely repeats the captured identities.
    let _ = resolve_operating_policy(intent.manufacturing.single()?, machine, l)?;
    let effective = super::park::effective(l)?;
    let values = &effective["values"];
    let number = |pointer: &str| -> Result<f64, LoweringFailure> {
        values
            .pointer(pointer)
            .and_then(|v| {
                v.as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .or(v.as_f64())
            })
            .filter(|v| v.is_finite())
            .ok_or_else(|| {
                fail(
                    "contact_profile",
                    format!("Missing finite captured field {pointer}."),
                )
            })
    };
    for (pointer, value) in [
        ("/bridge_flow", 1.),
        ("/thick_bridges", 0.),
        ("/print_flow_ratio", 1.),
        ("/initial_layer_flow_ratio", 1.),
        ("/top_solid_infill_flow_ratio/0", 1.),
        ("/override_process_overhang_speed/0", 0.),
        ("/bridge_speed/0", 50.),
        ("/filament_adaptive_volumetric_speed/0", 0.),
        ("/filament_flow_ratio/0", 0.98),
        ("/filament_diameter/0", 1.75),
        ("/filament_max_volumetric_speed/0", 14.),
        ("/enable_overhang_bridge_fan/0", 1.),
        ("/overhang_fan_speed/0", 100.),
        ("/fan_min_speed/0", 100.),
        ("/fan_max_speed/0", 100.),
    ] {
        if number(pointer)? != value {
            return Err(fail(
                "contact_profile",
                format!("Unqualified captured branch {pointer}."),
            ));
        }
    }
    if machine.filament_diameter_mm() != number("/filament_diameter/0")? {
        return Err(fail(
            "contact_profile",
            "Machine filament conversion differs.",
        ));
    }
    if intent.paths.values().any(|p| {
        !matches!(
            p.role,
            d::ExtrusionRole::Model
                | d::ExtrusionRole::Support
                | d::ExtrusionRole::SupportInterface
        ) || !matches!(p.bead.cross_section, d::CrossSection::RoundedRectangle)
    }) {
        return Err(fail(
            "contact_process_scope",
            "This material/process branch supports ordinary rounded native deposition; circular/internal bridges and auxiliary branches remain pending.",
        ));
    }
    budget
        .metadata(foundation)
        .map_err(|e| fail(&e.code, e.message))?;
    let selected_count = selected_fill.len().saturating_add(selected_walls.len());
    budget
        .charge(
            (selected_count as u64).saturating_mul(512),
            selected_count as u64,
        )
        .map_err(|e| fail(&e.code, e.message))?;
    let generated = if provenance.is_empty() {
        Default::default()
    } else {
        super::fill_provenance::replay_proofs(intent, provenance, l, &mut budget)?
    };
    let generated_walls = if wall_provenance.is_empty() {
        Default::default()
    } else {
        super::fill_provenance::replay_wall_proofs(intent, wall_provenance, l, &mut budget)?
    };
    if selected_fill.iter().any(|id| selected_walls.contains(id)) {
        return Err(fail(
            "contact_selection",
            "A path cannot be selected as both fill and wall.",
        ));
    }
    let mut selected = BTreeMap::new();
    let mut walls = BTreeMap::new();
    for id in selected_fill.iter().chain(selected_walls) {
        let path = intent.paths.get(id).ok_or_else(|| {
            fail(
                "contact_selection",
                "Selected path absent from native intent.",
            )
        })?;
        let wall_selected = selected_walls.contains(id);
        let source = if wall_selected {
            generated_walls.get(id)
        } else {
            generated.get(id)
        }
        .ok_or_else(|| {
            fail(
                if wall_selected {
                    "wall_provenance"
                } else {
                    "fill_provenance"
                },
                "Selected path is absent from independently regenerated complete material.",
            )
        })?;
        if source.0 != hash(path)? {
            return Err(fail(
                "fill_provenance",
                "Selected native path differs from the independently regenerated source path.",
            ));
        }
        let witness = foundation
            .models
            .iter()
            .find(|m| m.path_id == *id)
            .ok_or_else(|| {
                fail(
                    "contact_selection",
                    "Selected path absent from foundation report.",
                )
            })?;
        if !matches!(&witness.classification, f::FoundationClass::ContactFoundedPendingProcess { coverage, contacts }
            if coverage.status == f::CoverageStatus::Covered && !contacts.is_empty())
            || witness.gap_obstruction.is_some()
        {
            return Err(fail(
                "contact_foundation",
                "Selected contact path lacks complete unobstructed rooted pin-tip evidence.",
            ));
        }
        if path.role != d::ExtrusionRole::Model
            || path.points.len() != 2
            || path.points[0].0[2] != path.points[1].0[2]
            || path.points[0] == path.points[1]
            || path.stratum.top_z_mm <= path.bead.height_mm
        {
            return Err(fail(
                "contact_process_scope",
                "Only explicitly selected noninitial straight contact-bottom fill or wall fragments are implemented.",
            ));
        }
        if wall_selected {
            if walls
                .insert(
                    id.clone(),
                    ContactWallProcess {
                        path_sha256: hash(path)?,
                        wall_result_sha256: source.1.clone(),
                        partition_sha256: source.2.clone(),
                        requested_feed_mm_s: number("/bridge_speed/0")?,
                        volumetric_limit_mm3_s: number("/filament_max_volumetric_speed/0")?,
                        excluded_from_layer_slowdown: true,
                    },
                )
                .is_some()
            {
                return Err(fail("contact_selection", "Duplicate selected wall path."));
            }
        } else if selected
            .insert(
                id.clone(),
                ContactBottomProcess {
                    path_sha256: hash(path)?,
                    fill_result_sha256: source.1.clone(),
                    path_geometry_sha256: source.2.clone(),
                    requested_feed_mm_s: number("/bridge_speed/0")?,
                    volumetric_limit_mm3_s: number("/filament_max_volumetric_speed/0")?,
                    excluded_from_layer_slowdown: true,
                },
            )
            .is_some()
        {
            return Err(fail("contact_selection", "Duplicate selected fill path."));
        }
    }
    if number("/bridge_speed/0")? > machine.max_feed_mm_s() {
        return Err(fail(
            "machine_limit",
            "Requested contact feed exceeds the bound machine maximum.",
        ));
    }
    Ok((selected, walls, material, profiles))
}

pub(super) fn source_hashes() -> BTreeMap<String, String> {
    [
        (
            "LayerRegion.cpp",
            "a60f0babdbfb24e500f8f47cf1119126ffa7e725d04162f402c14ab60e4a40a5",
        ),
        (
            "Flow.cpp",
            "04df4f9ed1cc2070b5c2735c9185cc068982d341d40fca141bab1e80b58ada3e",
        ),
        (
            "Flow.hpp",
            "7d04254667cb7454e1eb97a5c10f58126a3b7a9c41b60a2783cfaa67a33a270c",
        ),
        (
            "Extruder.cpp",
            "262a29bc5af83d3b0aa97b0849968aa8f561409e8fdd14ec379bf1bb262ba7ae",
        ),
        (
            "Extruder.hpp",
            "36ac2f8d52b74d3b44f122b88cdd3e9eb0bcf20581f3c6975c9343eb22c91355",
        ),
        (
            "GCode.cpp",
            "0aa5dfdebd296f40e31263db63dc7dd1ba12e7654610d4077d259116eb32de4d",
        ),
        (
            "GCode/GCodeEditor.cpp",
            "402af7a15e6f72bd14656c3d9c1a42acbee5b0a39c8fc090b2234e6ce11554d1",
        ),
        (
            "GCode/GCodeEditor.hpp",
            "0a6e278c101507e887a53cc9228bb93adb74bf0a8423cb5aea0ff624d432bd80",
        ),
        (
            "GCode/CoolingBuffer.cpp",
            "5b55b25cc5d925d821878b62026206ac364e2cdf7003974ee6f35fa2c8fe86b7",
        ),
    ]
    .into_iter()
    .map(|(p, h)| {
        (
            format!("QIDIStudio/c58fdc56629005395a672cb4e8713018a087df1b/{p}"),
            h.into(),
        )
    })
    .collect()
}

pub(super) fn attribution(
    options: &ProcessOptions,
    origin: &CommandOrigin,
) -> Option<ProcessAttribution> {
    if origin.phase != Phase::Deposition {
        return None;
    }
    let id = origin.native_path.as_ref()?;
    if let Some(attribution) = super::bridge::attribution(options, id) {
        return Some(attribution);
    }
    let binding = options.contact_process.as_ref()?;
    Some(ProcessAttribution {
        binding_sha256: binding.sha256.clone(),
        path_id: id.clone(),
        kind: if binding.selected_fill.contains_key(id) {
            NativeProcessKind::ContactBottomFill
        } else if binding.selected_walls.contains_key(id) {
            NativeProcessKind::ContactBottomWall
        } else {
            NativeProcessKind::Ordinary
        },
    })
}
pub(super) fn is_contact(options: &ProcessOptions, id: &str) -> bool {
    options
        .contact_process
        .as_ref()
        .is_some_and(|p| p.selected_fill.contains_key(id) || p.selected_walls.contains_key(id))
}
pub(super) fn feed(
    options: &ProcessOptions,
    path: &d::NativePath,
    material: Option<&MaterialProcess>,
) -> Result<f64, LoweringFailure> {
    let requested = if let Some(seed) = super::bridge::seed(options, &path.id) {
        seed.fixed_feed_mm_s
    } else {
        options
            .contact_process
            .as_ref()
            .map_or(options.deposition_feed_mm_s, |b| {
                b.selected_fill
                    .get(&path.id)
                    .map(|p| p.requested_feed_mm_s)
                    .or_else(|| {
                        b.selected_walls
                            .get(&path.id)
                            .map(|p| p.requested_feed_mm_s)
                    })
                    .unwrap_or(options.deposition_feed_mm_s)
            })
    };
    let capped = capped_feed(requested, path, material)?;
    if options.native_schedule.is_some() {
        quantized_feed_mm_s(capped)
    } else {
        Ok(capped)
    }
}
pub(super) fn capped_feed(
    requested: f64,
    path: &d::NativePath,
    material: Option<&MaterialProcess>,
) -> Result<f64, LoweringFailure> {
    Ok(match material {
        Some(m) => requested.min(m.nominal_volumetric_limit_mm3_s / d::bead_area(&path.bead)?),
        None => requested,
    })
}

// Positive lengths are accumulated with compensation within each *actual*
// formatted feed. Division once per equal-feed cohort is subdivision-stable
// (e.g. 200 mm / 25 mm/s is exactly 8 s). Different feeds are never pooled.
fn feed_time(spans: impl Iterator<Item = (f64, f64)>) -> f64 {
    let add = |sum: &mut (f64, f64), value: f64| {
        let total = sum.0 + value;
        sum.1 += if sum.0.abs() >= value.abs() {
            (sum.0 - total) + value
        } else {
            (value - total) + sum.0
        };
        sum.0 = total;
    };
    let mut cohorts = BTreeMap::<u64, (f64, f64)>::new();
    for (length, feed) in spans {
        add(cohorts.entry(feed.to_bits()).or_default(), length);
    }
    let mut time = (0., 0.);
    for (feed, length) in cohorts {
        add(&mut time, (length.0 + length.1) / f64::from_bits(feed));
    }
    time.0 + time.1
}

/// Only the selected contact process is fixed. Ordinary paths retain uniform
/// proportional slowdown with per-span floors; time sums actual rounded spans.
pub(super) fn slow_down(
    events: &mut [d::Event],
    origins: &[CommandOrigin],
    options: &ProcessOptions,
    policy: &CoolingPolicy,
) -> Vec<String> {
    let mut layers = BTreeMap::<usize, Vec<(usize, f64, f64, bool)>>::new();
    for (i, (e, o)) in events.iter().zip(origins).enumerate() {
        if o.phase == Phase::Deposition {
            layers.entry(e.layer).or_default().push((
                i,
                distance(
                    prepare::emitted_point(e.spans[0].start),
                    prepare::emitted_point(e.spans[0].end),
                ),
                e.feed_mm_s.unwrap(),
                is_contact(options, o.native_path.as_ref().unwrap()),
            ));
        }
    }
    let mut warnings = Vec::new();
    for (layer, rows) in layers {
        let commanded_feed = |requested: f64, fixed: bool, scale: f64| {
            if fixed || scale == 1. {
                return requested;
            }
            let floor = requested.min(policy.minimum_feed_mm_s);
            let wanted = (requested * scale).max(floor);
            ((wanted * 60. * 1e6).floor() / (60. * 1e6)).max(floor)
        };
        let rounded_feed = |feed: f64| format!("{:.6}", feed * 60.).parse::<f64>().unwrap() / 60.;
        // The monotone search includes the final F formatter, including fixed
        // contact feeds and floors, so a continuous-time solution cannot round
        // below the required emitted-command time.
        let time = |scale: f64| {
            feed_time(rows.iter().map(|(_, length, feed, fixed)| {
                (*length, rounded_feed(commanded_feed(*feed, *fixed, scale)))
            }))
        };
        let factor = if time(1.) >= policy.target_seconds {
            1.
        } else if time(0.) < policy.target_seconds {
            0.
        } else {
            let (mut low, mut high) = (0., 1.);
            for _ in 0..80 {
                let mid = (low + high) / 2.;
                if time(mid) >= policy.target_seconds {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            low
        };
        let actual_time = time(factor);
        for (i, _, requested, fixed) in rows {
            let feed = commanded_feed(requested, fixed, factor);
            events[i].feed_mm_s = Some(feed);
        }
        if actual_time < policy.target_seconds {
            warnings.push(format!("operating_policy/cooling_time: plane {layer} cannot meet {} s with fixed contact feed and ordinary deposition above its speed floor; no dwell or thermal claim.",policy.target_seconds));
        }
    }
    warnings
}

/// Reconstruct ONLY a nominal geometry view from the independently parsed
/// commands. Its line integral is reported separately, never substituted for
/// the accepted desired volume or used to manufacture a new source candidate.
pub(super) fn reopen_foundation(
    plan: &ExecutionPlan,
    observed: &[d::Event],
    l: &d::Limits,
) -> Result<serde_json::Value, LoweringFailure> {
    use serde_json::json;
    let Some(binding) = &plan.options.contact_process else {
        return Ok(serde_json::Value::Null);
    };
    let d::ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(fail(
            "not_native_intent",
            "Contact audit requires native intent.",
        ));
    };
    let mut b = p::WorkBudget::new(&intent.manufacturing.resources())
        .map_err(|e| fail(&e.code, e.message))?;
    // Reserve the cloned paths, parsed deposition copies and geometry view
    // before allocation. Source readers below still charge actual input bytes.
    b.metadata(intent).map_err(|e| fail(&e.code, e.message))?;
    b.metadata(&observed)
        .map_err(|e| fail(&e.code, e.message))?;
    let mut paths = intent.paths.clone();
    let mut geometry_events = Vec::new();
    let mut source_indices = Vec::new();
    let mut max_axis_error = 0_f64;
    let mut max_xy_error = 0_f64;
    for (i, (event, origin)) in observed.iter().zip(&plan.origins).enumerate() {
        if origin.phase != Phase::Deposition {
            continue;
        }
        let id = origin.native_path.as_ref().unwrap();
        let index = origin.native_span.unwrap();
        let path = paths.get_mut(id).unwrap();
        let original = &intent.paths[id];
        let span = &event.spans[0];
        for (point, native) in [
            (span.start, original.points[index]),
            (span.end, original.points[index + 1]),
        ] {
            let mut xy2 = 0.;
            for axis in 0..3 {
                let movement = (point.0[axis] - native.0[axis]).abs();
                let allowance = 0.5e-6
                    + 8. * f64::EPSILON * point.0[axis].abs().max(native.0[axis].abs()).max(1.);
                if movement > allowance {
                    return Err(fail(
                        "contact_formatter",
                        "Emitted coordinate exceeds the six-decimal formatter bound.",
                    ));
                }
                max_axis_error = max_axis_error.max(movement);
                if axis < 2 {
                    xy2 += movement * movement;
                }
            }
            max_xy_error = max_xy_error.max(xy2.sqrt());
        }
        if index > 0 && path.points[index] != span.start {
            return Err(fail("contact_geometry", "Emitted path is discontinuous."));
        }
        path.points[index] = span.start;
        path.points[index + 1] = span.end;
        geometry_events.push(event.clone());
        source_indices.push(i);
    }
    // Membership clips are also recalculated on actual coordinates, rather
    // than transporting old fractions through a formatter displacement.
    d::attribute_events(&mut geometry_events, &intent.objects, &intent.features, l)?;
    for (event, &i) in geometry_events.iter().zip(&source_indices) {
        let origin = &plan.origins[i];
        paths
            .get_mut(origin.native_path.as_ref().unwrap())
            .unwrap()
            .memberships[origin.native_span.unwrap()] = event.spans[0].memberships.clone();
    }
    for path in paths.values_mut() {
        path.desired_volume_mm3 = path
            .points
            .windows(2)
            .map(|v| distance(v[0], v[1]))
            .sum::<f64>()
            * d::bead_area(&path.bead)?;
    }
    let geometry = d::DepositionPlan::new(
        intent.manufacturing.single()?,
        paths,
        intent.dependencies.clone(),
        l,
    )?;
    let ids = binding
        .selected_fill
        .keys()
        .chain(binding.selected_walls.keys())
        .cloned()
        .collect::<Vec<_>>();
    let actual = f::classify(
        &geometry,
        &ids,
        &binding.foundation.policy.accuracy,
        l,
        &mut b,
    )
    .map_err(|e| fail(&e.code, e.message))?;
    let positions: BTreeMap<_, _> = plan
        .schedule
        .events
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();
    for edge in &actual.dependencies {
        if positions
            .get(edge.before.as_str())
            .zip(positions.get(edge.after.as_str()))
            .is_none_or(|(a, b)| a >= b)
        {
            return Err(fail(
                "emitted_contact_foundation",
                "Emitted geometry needs a prerequisite absent from deposition order.",
            ));
        }
    }
    for model in &actual.models {
        if model.gap_obstruction.is_some()
            || !matches!(&model.classification,
            f::FoundationClass::ContactFoundedPendingProcess{coverage,contacts} if coverage.status==f::CoverageStatus::Covered && !contacts.is_empty())
        {
            return Err(fail(
                "emitted_contact_foundation",
                format!(
                    "Emitted path {} loses exact nominal rooted contact footprint/gap coverage: {:?}",
                    model.path_id, model.classification
                ),
            ));
        }
    }
    Ok(
        json!({"foundation":actual,"original_intent_sha256":intent.sha256,
        "emitted_geometry_sha256":geometry.sha256,"maximum_formatter_axis_displacement_mm":max_axis_error,
        "maximum_formatter_xy_displacement_mm":max_xy_error,
        "original_desired_mm3":intent.paths.values().map(|p|p.desired_volume_mm3).sum::<f64>(),
        "emitted_geometry_line_integral_mm3":geometry.paths.values().map(|p|p.desired_volume_mm3).sum::<f64>(),
        "scope":"Actual rounded XYZ and unchanged declared bead sections are reclassified against actual deposited pin geometry. No blanket coverage margin is assumed. This geometric line integral neither changes desired volume nor claims physical delivery."}),
    )
}

#[cfg(test)]
mod elapsed_time_tests {
    use super::feed_time;

    #[test]
    fn equal_feed_subdivision_is_exact_without_combining_mixed_feeds() {
        let mut spans = vec![(8., 25.); 24];
        spans.extend([(0.0625, 25.); 23]);
        spans.push((6.5625, 25.));
        assert_eq!(feed_time(spans.iter().copied()), 8.);
        // One second of fixed contact plus eight seconds of ordinary
        // deposition, not total length / whichever feed happened to be last.
        spans.push((50., 50.));
        assert_eq!(feed_time(spans.into_iter()), 9.);
    }

    #[test]
    fn elapsed_time_keeps_both_sides_of_target_without_snapping() {
        assert!(feed_time([(200., 25_f64.next_up())].into_iter()) < 8.);
        assert!(feed_time([(200., 25_f64.next_down())].into_iter()) > 8.);
        assert_eq!(feed_time([(200., 25.)].into_iter()), 8.);
    }
}

/// Shared native F producer: largest canonical six-decimal mm/min command no
/// greater than the supplied mm/s cap. Canonical decoding makes this idempotent
/// even when multiplying a decoded f64 by 60e6 rounds below its integer tick.
/// These corrections compare exact canonical decoded values, not a tolerance.
pub(crate) fn quantized_feed_mm_s(cap: f64) -> Result<f64, LoweringFailure> {
    const TICKS_PER_MM_S: f64 = 60_000_000.;
    const MAX_EXACT_TICKS: f64 = 4_503_599_627_370_495.;
    if !cap.is_finite() || cap <= 0. || cap * TICKS_PER_MM_S >= MAX_EXACT_TICKS {
        return Err(fail(
            "motion_resolution",
            "Feed is outside the exactly indexed emitted F grid.",
        ));
    }
    let mut ticks = (cap * TICKS_PER_MM_S).floor() as u64;
    // At most a neighbouring integer can be crossed by one f64 operation.
    if ticks as f64 / TICKS_PER_MM_S > cap {
        ticks -= 1;
    }
    if (ticks + 1) as f64 / TICKS_PER_MM_S <= cap {
        ticks += 1;
    }
    if ticks == 0 {
        return Err(fail(
            "motion_resolution",
            "Feed is below emitted F resolution.",
        ));
    }
    Ok(ticks as f64 / TICKS_PER_MM_S)
}

#[cfg(test)]
mod native_feed_grid_tests {
    use super::quantized_feed_mm_s;
    #[test]
    fn capped_feed_is_idempotent_and_preserves_exact_emitted_f_ticks() {
        // Includes a real non-grid cap and decoded commands whose multiply
        // back to 60e6 can cross an integer through f64 rounding.
        for cap in [14. / 0.314, 50., 30., 0.000_001_23, 299.999_999_999] {
            let once = quantized_feed_mm_s(cap).unwrap();
            assert!(once <= cap);
            assert_eq!(quantized_feed_mm_s(once).unwrap(), once);
            let f = format!("{:.6}", once * 60.).parse::<f64>().unwrap();
            assert_eq!(format!("{:.6}", f), format!("{:.6}", once * 60.));
        }
        for ticks in (1u64..1024).chain([999_983, 1_234_567_891, 17_999_999_999]) {
            let command = ticks as f64 / 60_000_000.;
            assert_eq!(quantized_feed_mm_s(command).unwrap(), command, "{ticks}");
        }
        assert!(quantized_feed_mm_s(0.).is_err());
        assert!(quantized_feed_mm_s(f64::NAN).is_err());
    }
}
