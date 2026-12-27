//! Explicit native operating policy, derived from frozen profile bytes. This is
//! a bounded scheduling choice, not a reconstruction/qualification of QIDI's
//! geometry-dependent optimizer. Implemented wipe/slowdown modes remain bounded
//! native rules with exact source settings, not donor or physical equivalence.
use super::*;
use crate::manufacturing::{FrozenPlan, ProfileIdentity};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerCounting {
    /// One-based distinct ascending top-Z planes across all native objects.
    /// Independent support planes count; width splits at the same Z do not.
    /// Stratum IDs/heights remain separate and are never rewritten into this index.
    AscendingDistinctTopZ,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanChannelSource {
    pub channel: u32,
    /// Field in this policy's bound material profile. The fixed-speed subset
    /// checks the other applicable fan fields in resolve_operating_policy.
    pub material_pointer: String,
    /// One-based lines in the exact snapshot's config[macro_section].gcode.
    pub macro_section: String,
    pub condition_line: usize,
    pub condition: String,
    pub effect_line: usize,
    pub effect: String,
    pub target_section: String,
    /// A concrete use in the retained generated output, not proof of current
    /// firmware or of all possible donor profile/geometry combinations.
    pub reference_sha256: String,
    pub reference_line: usize,
    pub reference_command: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanPolicy {
    pub part_channel: FanChannelSource,
    pub auxiliary_channel: FanChannelSource,
    pub chamber_channel: FanChannelSource,
    pub part_off_layers: usize,
    pub auxiliary_off_layers: usize,
    pub first_part_fraction: f64,
    pub part_fraction: f64,
    pub auxiliary_fraction: f64,
    pub chamber_fraction: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationaryRetraction {
    pub length_mm: f64,
    pub retract_feed_mm_s: f64,
    pub recover_feed_mm_s: f64,
    pub minimum_xy_travel_mm: f64,
    pub on_layer_change: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WipePolicy {
    pub distance_mm: f64,
    pub distributed_fraction: f64,
    pub pre_wipe_fraction: f64,
    pub use_last_deposition_feed: bool,
    pub effective_settings_sha256: String,
    pub reference_sha256: String,
    pub reference_lines: Vec<usize>,
    pub short_history_scope: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoolingPolicy {
    pub enabled: bool,
    pub target_seconds: f64,
    pub minimum_feed_mm_s: f64,
    /// The bounded all-deposition slowdown requires the bound profile to allow
    /// slowing outer walls too. No per-role exception is silently discarded.
    pub preserve_outer_wall_speed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatingPolicy {
    pub schema: String,
    pub manufacturing_sha256: String,
    pub snapshot_sha256: String,
    pub machine: ProfileIdentity,
    pub process: ProfileIdentity,
    pub material: ProfileIdentity,
    pub layer_counting: LayerCounting,
    pub fans: FanPolicy,
    pub retraction: StationaryRetraction,
    pub wipe: Option<WipePolicy>,
    pub cooling: CoolingPolicy,
    /// These controls are not implemented by this bounded policy. They prevent
    /// a nominal body audit from becoming a complete operating qualification.
    pub unresolved: Vec<String>,
}

fn field<'a>(doc: &'a Value, pointer: &str) -> Result<&'a Value, LoweringFailure> {
    doc.pointer(pointer).ok_or_else(|| {
        fail(
            "operating_profile",
            format!("Missing operating field {pointer}; no default is inferred."),
        )
    })
}
fn number(value: &Value, pointer: &str) -> Result<f64, LoweringFailure> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .filter(|n: &f64| n.is_finite())
        .ok_or_else(|| {
            fail(
                "operating_profile",
                format!("{pointer} must be an explicit finite number."),
            )
        })
}
fn scalar(doc: &Value, pointer: &str) -> Result<f64, LoweringFailure> {
    number(field(doc, pointer)?, pointer)
}
fn flag(n: f64, pointer: &str) -> Result<bool, LoweringFailure> {
    match n {
        0. => Ok(false),
        1. => Ok(true),
        _ => Err(fail(
            "operating_profile",
            format!("{pointer} must explicitly be 0 or 1."),
        )),
    }
}
fn count(doc: &Value, pointer: &str) -> Result<usize, LoweringFailure> {
    let n = scalar(doc, pointer)?;
    if n < 0. || n > 1_000_000. || n.fract() != 0. {
        return Err(fail(
            "operating_profile",
            format!("{pointer} must be a bounded nonnegative layer count."),
        ));
    }
    Ok(n as usize)
}
fn fraction(doc: &Value, pointer: &str) -> Result<f64, LoweringFailure> {
    let n = scalar(doc, pointer)?;
    if !(0. ..=100.).contains(&n) {
        return Err(fail(
            "operating_profile",
            format!("{pointer} must be a percentage in 0..100."),
        ));
    }
    Ok(n / 100.)
}
fn override_value(machine: &Value, material: &Value, key: &str) -> Result<f64, LoweringFailure> {
    let mp = format!("/{key}/0");
    let fp = format!("/filament_{key}/0");
    // The explicit QIDI 'nil' sentinel inherits the bound machine setting. A
    // missing field or malformed override is not an inheritance instruction.
    let value = field(material, &fp)?;
    if value.as_str() == Some("nil") {
        scalar(machine, &mp)
    } else {
        number(value, &fp)
    }
}
fn profile(p: &ProfileIdentity, max: u64) -> Result<Value, LoweringFailure> {
    let bytes = read_bytes(&p.profile.path, max)?;
    if evidence::digest_bytes(&bytes) != p.profile.sha256 {
        return Err(fail(
            "stale_hash",
            format!("Operating profile {} changed.", p.profile.path.display()),
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| fail("operating_profile", e.to_string()))
}

fn fan_source(
    m: &MachineProfile,
    channel: u32,
    target: &str,
    pointer: &str,
    reference_command: &str,
) -> Result<FanChannelSource, LoweringFailure> {
    let section = "gcode_macro M106";
    let body = m.capture["config"][section]["gcode"].as_str().unwrap();
    let target_section = format!("fan_generic {target}");
    let condition =
        format!("{{% if p == {channel} and printer[\"{target_section}\"] is defined %}}");
    let effect = format!("SET_FAN_SPEED FAN={target} SPEED={{(params.S|float / 255.0)}}");
    let locate = |text: &str| {
        body.lines()
            .position(|s| s.trim() == text)
            .map(|i| i + 1)
            .ok_or_else(|| {
                fail(
                    "fan_source_mismatch",
                    format!("Captured {section} lacks {text}."),
                )
            })
    };
    if m.capture["config"].get(&target_section).is_none() {
        return Err(fail(
            "fan_source_mismatch",
            format!("Captured target {target_section} is absent."),
        ));
    }
    let reference_line = m
        .reference_gcode
        .lines()
        .enumerate()
        .skip(m.startup().last().unwrap().0)
        .find(|(_, s)| s.trim() == reference_command)
        .map(|(i, _)| i + 1)
        .ok_or_else(|| {
            fail(
                "fan_source_mismatch",
                format!("Bound reference lacks {reference_command}."),
            )
        })?;
    Ok(FanChannelSource {
        channel,
        material_pointer: pointer.into(),
        macro_section: section.into(),
        condition_line: locate(&condition)?,
        condition,
        effect_line: locate(&effect)?,
        effect,
        target_section,
        reference_sha256: m.reference_sha256.clone(),
        reference_line,
        reference_command: reference_command.into(),
    })
}

/// Resolve the currently understood fixed-speed Q2 profile subset. This API
/// binds every value to the frozen profiles and captured channel semantics.
/// `prepare` re-resolves it, so editing/re-hashing the values cannot authorize
/// different settings. FS07 must eventually consume these controls in its own
/// ordered schedule; this preparer accepts only FS02 deposition-only schedules
/// and never applies its pairs on top of an already scheduled process stream.
pub fn resolve_operating_policy(
    frozen: &FrozenPlan,
    machine: &MachineProfile,
    l: &Limits,
) -> Result<OperatingPolicy, LoweringFailure> {
    let d = frozen.request().declaration();
    resolve_profiles(
        crate::deposition::NativeProfiles {
            machine: &d.machine,
            material: &d.material,
            process: &d.process,
            layer_policy: d.layer_policy.as_ref(),
        },
        &d.resources,
        frozen.request_sha256(),
        || frozen.verify().map_err(|e| fail(&e.code, e.message)),
        machine,
        l,
    )
}
pub(super) fn resolve_source(
    source: &crate::deposition::NativeManufacturingSource,
    machine: &MachineProfile,
    l: &Limits,
) -> Result<OperatingPolicy, LoweringFailure> {
    if let crate::deposition::NativeManufacturingSource::Single(frozen) = source {
        return resolve_operating_policy(frozen, machine, l);
    }
    resolve_profiles(
        source.profiles()?,
        source.resources(),
        source.request_sha256(),
        || source.verify().map_err(Into::into),
        machine,
        l,
    )
}
fn resolve_profiles(
    d: crate::deposition::NativeProfiles<'_>,
    resources: &crate::manufacturing::ResourceBudget,
    request_sha256: &str,
    verify: impl FnOnce() -> Result<(), LoweringFailure>,
    machine: &MachineProfile,
    l: &Limits,
) -> Result<OperatingPolicy, LoweringFailure> {
    machine.validate(l)?;
    let max = l
        .max_input_bytes
        .min(l.max_document_bytes)
        .min(resources.max_input_bytes);
    let m = profile(d.machine, max)?;
    let p = profile(d.process, max)?;
    let f = profile(d.material, max)?;
    verify()?;
    // With unequal min/max speeds, cooling time and planned duration would be
    // needed. Neither a fan ramp nor a duration is guessed here.
    let part = fraction(&f, "/fan_min_speed/0")?;
    if part != fraction(&f, "/fan_max_speed/0")?
        || scalar(&f, "/full_fan_speed_layer/0")? != 0.
        || scalar(&f, "/additional_fan_full_speed_layer/0")? != 0.
        || fraction(&f, "/overhang_fan_speed/0")? != part
        || !flag(scalar(&m, "/auxiliary_fan")?, "/auxiliary_fan")?
        || flag(
            scalar(&m, "/support_cooling_filter")?,
            "/support_cooling_filter",
        )?
        || flag(
            scalar(&m, "/cooling_filter_enabled")?,
            "/cooling_filter_enabled",
        )?
        || field(&p, "/reduce_infill_retraction_mode")?.as_str() != Some("Disabled")
    {
        return Err(fail(
            "unsupported_operating_policy",
            "This policy requires fixed part/overhang fan speed, no fan ramp/filter, an auxiliary fan and disabled infill retraction suppression.",
        ));
    }
    let r = StationaryRetraction {
        length_mm: override_value(&m, &f, "retraction_length")?,
        retract_feed_mm_s: override_value(&m, &f, "retraction_speed")?,
        recover_feed_mm_s: override_value(&m, &f, "deretraction_speed")?,
        minimum_xy_travel_mm: override_value(&m, &f, "retraction_minimum_travel")?,
        on_layer_change: flag(
            override_value(&m, &f, "retract_when_changing_layer")?,
            "retract_when_changing_layer",
        )?,
    };
    let max_e = machine.capture["config"]["extruder"]["max_extrude_only_distance"]
        .as_str()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    let max_speed = machine.capture["config"]["extruder"]["max_extrude_only_velocity"]
        .as_str()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    if r.length_mm <= 0.
        || r.length_mm > max_e
        || r.minimum_xy_travel_mm < 0.
        || r.retract_feed_mm_s <= 0.
        || r.retract_feed_mm_s > max_speed
        || r.recover_feed_mm_s <= 0.
        || r.recover_feed_mm_s > max_speed
        || override_value(&m, &f, "retract_restart_extra")? != 0.
    {
        return Err(fail(
            "unsupported_operating_policy",
            "Stationary pairs require a positive bounded length/speed, nonnegative travel threshold and zero restart-extra; no extra prime is fabricated.",
        ));
    }
    let mut unresolved = vec!["operating_policy/layer_counting: native fan stages count ascending distinct deposition planes, including support; this is a declared policy, not recovered QIDI cooling order or physical qualification.".into()];
    // Missing defaults may only come from this exact FS00 effective-settings
    // capture and its input-profile identities (baseline/inventory.json).
    let same_inputs = d.machine.profile.sha256
        == "ca0a7633d4c8a606e94f769751996d9c0e788ab4945124ba15a77bfec77f8f37"
        && d.process.profile.sha256
            == "6eb86dbfe027b1bfbb78f2227ad308748ced6850fcf3fb6f1fd69ab67a5fe7db"
        && d.material.profile.sha256
            == "5ffce880a0febc4c6628a848f7fd580a28f76727adeb302119607215e3c91bc9";
    let wipe = if same_inputs && flag(override_value(&m, &f, "wipe")?, "wipe")? {
        let e = super::park::effective(l)?;
        let e = &e["values"];
        if field(e, "/retract_before_wipe/0")?.as_str() != Some("0%")
            || scalar(e, "/role_base_wipe_speed")? != 1.
        {
            return Err(fail(
                "unsupported_wipe",
                "Retained wipe requires its zero pre-wipe and last-deposition-feed policy.",
            ));
        }
        Some(WipePolicy {
            distance_mm: scalar(e, "/wipe_distance/0")?,
            distributed_fraction: 0.95,
            pre_wipe_fraction: 0.,
            use_last_deposition_feed: true,
            effective_settings_sha256: machine::Q2_REFERENCE_PROFILE_SHA256.into(),
            reference_sha256: machine.reference_sha256.clone(),
            reference_lines: vec![107, 108, 109, 110, 111, 112, 120],
            short_history_scope: "Native short-history behavior renormalizes 95% of the retraction over the available path and caps feed by retract velocity. Archived QIDIStudio GCode.cpp SHA256 0aa5dfdebd296f40e31263db63dc7dd1ba12e7654610d4077d259116eb32de4d lines 442-460 explicitly renormalizes short paths but retains planned wipe feed. FS00 inventory has no exact source-to-installed-02.07.02.60-binary relation or short-history command witness. This native short-history scope is unresolved, not source-rule-conformant.".into(),
        })
    } else {
        None
    };
    let cooling = CoolingPolicy {
        enabled: flag(
            scalar(&f, "/slow_down_for_layer_cooling/0")?,
            "slow_down_for_layer_cooling",
        )?,
        target_seconds: scalar(&f, "/slow_down_layer_time/0")?,
        minimum_feed_mm_s: scalar(&f, "/slow_down_min_speed/0")?,
        preserve_outer_wall_speed: flag(
            scalar(&f, "/no_slow_down_for_cooling_on_outwalls/0")?,
            "no_slow_down_for_cooling_on_outwalls",
        )?,
    };
    if cooling.target_seconds <= 0. || cooling.minimum_feed_mm_s <= 0. {
        return Err(fail(
            "operating_profile",
            "Cooling time and minimum feed must be positive.",
        ));
    }
    let lift = serde_json::json!({
        "machine_profile_sha256":d.machine.profile.sha256,
        "machine_fields":{
            "/z_hop/0":m.pointer("/z_hop/0"),
            "/z_hop_types/0":m.pointer("/z_hop_types/0"),
            "/retract_lift_above/0":m.pointer("/retract_lift_above/0"),
            "/retract_lift_below/0":m.pointer("/retract_lift_below/0")},
        "material_profile_sha256":d.material.profile.sha256,
        "material_fields":{
            "/filament_z_hop/0":f.pointer("/filament_z_hop/0"),
            "/filament_z_hop_types/0":f.pointer("/filament_z_hop_types/0")}
    });
    unresolved.push(format!("operating_policy/z_hop: bound travel-lift declarations {lift} (null means unspecified). Native connections use max(1 mm, highest native Z) + ProcessOptions.travel_clearance_mm; they do not implement this auto-lift policy or establish swept-head clearance. No profile/native equivalence is inferred."));
    if flag(override_value(&m, &f, "wipe")?, "wipe")? {
        unresolved.push("operating_policy/wipe: the bound profile enables wipe; this declared policy uses stationary retract/recover pairs and does not reproduce wipe geometry.".into());
    }
    if flag(
        scalar(&f, "/slow_down_for_layer_cooling/0")?,
        "slow_down_for_layer_cooling",
    )? {
        unresolved.push("operating_policy/cooling_time: the profile requests cooling slowdown; fixed fan commands do not implement duration-based slowdown or validate heat removal.".into());
    }
    Ok(OperatingPolicy {
        schema: "3dp/native-operating-policy/1".into(),
        manufacturing_sha256: request_sha256.into(),
        snapshot_sha256: machine.snapshot_sha256.clone(),
        machine: d.machine.clone(),
        process: d.process.clone(),
        material: d.material.clone(),
        layer_counting: LayerCounting::AscendingDistinctTopZ,
        fans: FanPolicy {
            part_channel: fan_source(machine, 0, "cooling_fan", "/fan_min_speed/0", "M106 S255")?,
            auxiliary_channel: fan_source(
                machine,
                2,
                "auxiliary_cooling_fan",
                "/additional_cooling_fan_speed/0",
                "M106 P2 S255",
            )?,
            chamber_channel: fan_source(
                machine,
                3,
                "chamber_circulation_fan",
                "/during_print_exhaust_fan_speed/0",
                "M106 P3 S255",
            )?,
            part_off_layers: count(&f, "/close_fan_the_first_x_layers/0")?,
            auxiliary_off_layers: count(&f, "/close_additional_fan_first_x_layers/0")?,
            first_part_fraction: fraction(&p, "/first_x_layer_fan_speed")?,
            part_fraction: part,
            auxiliary_fraction: fraction(&f, "/additional_cooling_fan_speed/0")?,
            chamber_fraction: fraction(&f, "/during_print_exhaust_fan_speed/0")?,
        },
        retraction: r,
        wipe,
        cooling,
        unresolved,
    })
}

impl FanPolicy {
    /// One-based distinct ascending native top-Z planes, shared by FS03/FS07.
    pub fn for_layer(&self, layer: usize) -> [(u32, f64); 3] {
        [
            (
                self.part_channel.channel,
                if layer <= self.part_off_layers {
                    self.first_part_fraction
                } else {
                    self.part_fraction
                },
            ),
            (
                self.auxiliary_channel.channel,
                if layer <= self.auxiliary_off_layers {
                    0.
                } else {
                    self.auxiliary_fraction
                },
            ),
            (self.chamber_channel.channel, self.chamber_fraction),
        ]
    }
}

/// Resolve source-backed process constraints BEFORE native route timing. The
/// result uses existing ProcessOptions and ScheduleProfile; no order or motion
/// is invented here. ContactProcessBinding is still created for the final
/// ScheduledPlan, where the existing resolver checks all foundation edges.
/// The optional circular bridge process is rederived before timing as well.
/// FS07 uses deliberate waits, so contact/bridge feeds stay fixed and no FS03 slowdown
/// is applied. Flow-to-E conversion remains exclusively in prepare().
pub fn resolve_schedule_process(
    intent: &crate::deposition::DepositionPlan,
    foundation: &crate::native_foundation::FoundationReport,
    selected_fill: &[String],
    provenance: &[FillProvenance],
    machine: &MachineProfile,
    options: &ProcessOptions,
    profile: &crate::native_schedule::ScheduleProfile,
    limits: &Limits,
) -> Result<(ProcessOptions, crate::native_schedule::ScheduleProfile), LoweringFailure> {
    resolve_schedule_process_with_walls(
        intent,
        foundation,
        selected_fill,
        provenance,
        &[],
        &[],
        machine,
        options,
        profile,
        limits,
    )
}

/// Resolve both explicit fill and wall contact before FS07 timing. The final
/// scheduled binding repeats all source, foundation and order checks.
pub fn resolve_schedule_process_with_walls(
    intent: &crate::deposition::DepositionPlan,
    foundation: &crate::native_foundation::FoundationReport,
    selected_fill: &[String],
    provenance: &[FillProvenance],
    selected_walls: &[String],
    wall_provenance: &[WallProvenance],
    machine: &MachineProfile,
    options: &ProcessOptions,
    profile: &crate::native_schedule::ScheduleProfile,
    limits: &Limits,
) -> Result<(ProcessOptions, crate::native_schedule::ScheduleProfile), LoweringFailure> {
    use crate::{deposition as d, native_schedule as ns};
    intent.validate(limits)?;
    machine.validate(limits)?;
    profile.validate().map_err(|e| fail(&e.code, e.message))?;
    if options.native_schedule.is_some() || options.contact_process.is_some() {
        return Err(fail(
            "derived_process",
            "Resolve before attaching a timed schedule or final contact binding.",
        ));
    }
    if options.retraction_mode != RetractionMode::StationaryPairs
        || options.cooling_mode != CoolingMode::Unchanged
    {
        return Err(fail(
            "duplicate_process_scheduler",
            "FS07 owns stationary retraction and deliberate layer waits; another wipe/slowdown pass would change timed actions.",
        ));
    }
    let operating = resolve_source(&intent.manufacturing, machine, limits)?;
    if options
        .operating_policy
        .as_ref()
        .is_some_and(|p| p != &operating)
        || profile
            .operating_policy
            .as_ref()
            .is_some_and(|p| p != &operating)
    {
        return Err(fail(
            "operating_policy_changed",
            "Fan/cooling/retraction rules differ from independently reopened source profiles.",
        ));
    }
    if let Some(bridge) = &options.bridge_process {
        if !selected_fill.is_empty()
            || !provenance.is_empty()
            || !selected_walls.is_empty()
            || !wall_provenance.is_empty()
        {
            return Err(fail(
                "bridge_process_scope",
                "Mixed contact/bridge process remains explicitly pending.",
            ));
        }
        let mut budget = crate::planar::WorkBudget::new(&intent.manufacturing.resources())
            .map_err(|e| fail(&e.code, e.message))?;
        bridge.verify(intent, foundation, machine, limits, &mut budget)?;
    }
    if profile
        .bridge_process
        .as_ref()
        .is_some_and(|p| Some(p) != options.bridge_process.as_ref())
    {
        return Err(fail(
            "bridge_process_mismatch",
            "Schedule and process carry different bridge candidates.",
        ));
    }
    let material = super::material::resolve_source(&intent.manufacturing, machine, limits)?;
    let selected = if selected_fill.is_empty() && selected_walls.is_empty() {
        if !provenance.is_empty() || !wall_provenance.is_empty() {
            return Err(fail(
                "contact_selection",
                "Contact proofs have no selected paths.",
            ));
        }
        Default::default()
    } else {
        let (paths, walls, contact_material, _) = super::contact::resolve_contact_basis_with_walls(
            intent,
            foundation,
            selected_fill,
            provenance,
            selected_walls,
            wall_provenance,
            machine,
            limits,
        )?;
        if material.as_ref() != Some(&contact_material) {
            return Err(fail(
                "material_process",
                "Selected contact and ordinary deposition disagree on shared material conversion.",
            ));
        }
        let mut fixed = paths
            .into_iter()
            .map(|(id, p)| (id, (p.requested_feed_mm_s, p.excluded_from_layer_slowdown)))
            .collect::<std::collections::BTreeMap<_, _>>();
        for (id, wall) in walls {
            if fixed
                .insert(
                    id,
                    (wall.requested_feed_mm_s, wall.excluded_from_layer_slowdown),
                )
                .is_some()
            {
                return Err(fail(
                    "contact_selection",
                    "Fill and wall select the same path.",
                ));
            }
        }
        fixed
    };
    if !options.deposition_feed_mm_s.is_finite()
        || options.deposition_feed_mm_s <= 0.
        || !options.travel_feed_mm_s.is_finite()
        || options.travel_feed_mm_s <= 0.
        || !options.acceleration_mm_s2.is_finite()
        || options.acceleration_mm_s2 <= 0.
    {
        return Err(fail(
            "machine_limit",
            "Finite positive feed and acceleration requests are required before timing.",
        ));
    }
    let startup = crate::native_schedule::startup_occupancy(machine, limits)
        .map_err(|e| fail(&e.code, e.message))?;
    if profile
        .startup_occupancy
        .as_ref()
        .is_some_and(|bound| bound != &startup)
    {
        return Err(fail(
            "native_start_binding",
            "Startup occupancy binds a different captured machine.",
        ));
    }
    let mut resolved = profile.clone();
    resolved.startup_occupancy = Some(startup);
    resolved.bridge_process = options.bridge_process.clone();
    if resolved
        .motion
        .path_feed_overrides_mm_s
        .keys()
        .any(|id| !intent.paths.contains_key(id))
    {
        return Err(fail(
            "unknown_process_path",
            "Feed request names a path absent from immutable intent.",
        ));
    }
    let motion = &mut resolved.motion;
    motion.deposition_feed_mm_s = motion
        .deposition_feed_mm_s
        .min(options.deposition_feed_mm_s)
        .min(machine.max_feed_mm_s());
    motion.travel_feed_mm_s = motion
        .travel_feed_mm_s
        .min(options.travel_feed_mm_s)
        .min(machine.max_feed_mm_s());
    motion.acceleration_mm_s2 = motion
        .acceleration_mm_s2
        .min(options.acceleration_mm_s2)
        .min(machine.max_acceleration_mm_s2());
    for (axis, limit) in [
        machine.max_feed_mm_s(),
        machine.max_feed_mm_s(),
        machine.max_z_feed_mm_s(),
    ]
    .into_iter()
    .enumerate()
    {
        motion.max_axis_feed_mm_s[axis] = motion.max_axis_feed_mm_s[axis].min(limit);
        motion.max_axis_acceleration_mm_s2[axis] =
            motion.max_axis_acceleration_mm_s2[axis].min(machine.max_acceleration_mm_s2());
    }
    if let Some(material) = &material {
        motion.max_volumetric_mm3_s = motion
            .max_volumetric_mm3_s
            .min(material.nominal_volumetric_limit_mm3_s);
    }
    if operating.cooling.enabled {
        motion.minimum_layer_time_s = motion
            .minimum_layer_time_s
            .max(operating.cooling.target_seconds);
        motion.minimum_deposition_feed_mm_s = motion
            .minimum_deposition_feed_mm_s
            .max(operating.cooling.minimum_feed_mm_s);
    }
    let r = &operating.retraction;
    motion.retraction = ns::Retraction {
        minimum_xy_travel_mm: r.minimum_xy_travel_mm,
        on_layer_change: r.on_layer_change,
        length_mm: r.length_mm,
        retract_feed_mm_s: r.retract_feed_mm_s,
        recover_feed_mm_s: r.recover_feed_mm_s,
    };
    for (id, path) in &intent.paths {
        let explicit = motion.path_feed_overrides_mm_s.get(id).copied();
        let bridge = super::bridge::seed(options, id);
        let requested = if let Some(seed) = bridge {
            seed.fixed_feed_mm_s
        } else if let Some(fixed) = selected.get(id) {
            if !fixed.1 {
                return Err(fail(
                    "contact_process",
                    "Selected captured contact feed must remain excluded from slowdown.",
                ));
            }
            fixed.0
        } else {
            explicit
                .unwrap_or(motion.deposition_feed_mm_s)
                .min(options.deposition_feed_mm_s)
        };
        let source_cap = super::contact::capped_feed(requested, path, material.as_ref())?;
        let effective = source_cap.min(motion.max_volumetric_mm3_s / d::bead_area(&path.bead)?);
        if selected.contains_key(id) || bridge.is_some() {
            let expected = ns::emitted_feed(source_cap).map_err(|e| fail(&e.code, e.message))?;
            if explicit.is_some_and(|feed| ns::emitted_feed(feed).ok() != Some(expected))
                || ns::emitted_feed(effective).map_err(|e| fail(&e.code, e.message))? != expected
            {
                return Err(fail(
                    "native_contact_feed",
                    "Explicit feed/volumetric constraint conflicts with the source-derived fixed contact feed.",
                ));
            }
            for span in path.points.windows(2) {
                if ns::command_feed(motion, span[0], span[1], effective)
                    .map_err(|e| fail(&e.code, e.message))?
                    != expected
                {
                    return Err(fail(
                        "native_contact_feed",
                        "Axis limit would lower fixed contact feed; no differently timed contact trace is admitted.",
                    ));
                }
            }
        }
        let mut command = super::contact::quantized_feed_mm_s(effective)?;
        for span in path.points.windows(2) {
            command = command.min(
                ns::command_feed(motion, span[0], span[1], command)
                    .map_err(|e| fail(&e.code, e.message))?,
            );
        }
        if command < motion.minimum_deposition_feed_mm_s {
            return Err(fail(
                "process_feed_conflict",
                "Source/axis/flow limit is below the permitted deposition feed floor.",
            ));
        }
        motion.path_feed_overrides_mm_s.insert(id.clone(), command);
    }
    resolved.operating_policy = Some(operating.clone());
    resolved.validate().map_err(|e| fail(&e.code, e.message))?;
    let mut process = options.clone();
    process.operating_policy = Some(operating);
    Ok((process, resolved))
}
