//! Source-bound regular-layer sparse lattice; actual beads keep their own area.
//! Neither nominal strip density nor finite intended volume is physical density.
use super::*;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SparseLattice {
    pub request_sha256: String,
    pub candidate_sha256: String,
    pub process_profile_sha256: String,
    pub machine_profile_sha256: String,
    /// QIDIStudio c58fdc5 Fill.cpp:285-299 explicitly uses regular height and
    /// noninitial frInfill flow, keeping spacing independent of the current slab.
    pub spacing_source_sha256: &'static str,
    pub flow_source_sha256: &'static str,
    pub reference_height_source: m::LayerValueRef,
    /// The explicit native process choice supplies the effective width, just
    /// as Flow::new_from_config_width uses an explicitly configured width.
    pub reference_width_origin: &'static str,
    pub reference_width_mm: f64,
    pub reference_height_mm: f64,
    pub reference_area_mm2: f64,
    pub reference_flow_spacing_mm: f64,
    pub requested_reference_fraction: f64,
    pub pitch_ticks: Option<i64>,
    pub pitch_mm: Option<f64>,
    /// A single build-frame phase, quantized once, without a slab-local origin.
    pub phase_ticks: i64,
    pub phase_mm: f64,
    /// Infinite parallel strip ratios after grid quantization, not measured
    /// density and not a finite target's swept-area fraction.
    pub reference_nominal_strip_density: f64,
    pub actual_nominal_strip_density: f64,
    pub actual_bead_width_mm: f64,
    pub actual_bead_height_mm: f64,
    pub actual_bead_area_mm2: f64,
    /// Sum(actual line volume)/(target area*actual slab height). Includes the
    /// real clipping/end losses and wall overlap; endcap area adds no volume.
    /// None only for a zero-area target. This is not physical solid fraction.
    pub finite_target_intended_volume_ratio: Option<f64>,
}
impl SparseLattice {
    pub(super) fn heap_bytes(&self) -> usize {
        self.request_sha256.capacity()
            + self.candidate_sha256.capacity()
            + self.process_profile_sha256.capacity()
            + self.machine_profile_sha256.capacity()
            + self.reference_height_source.pointer.capacity()
    }
}

/// Public source-verifying entry. Repeated layer consumers should retain the
/// existing same-operation SourceSections and use the crate-only seam below.
/// The reference comes from actual verified profile layers and the same
/// explicit policy width as the current bead, never a caller-authored lattice.
pub fn fill_region_profiled(
    frozen: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<FillResult> {
    b.temporary(|b| {
        let source =
            p::section_plan_source_with_policy(frozen, &policy.accuracy, section_policy, b)?;
        let result = fill_region_from_source(&source, input, target, kind, features, policy, b)?;
        let retained = result.retained_bytes()?;
        Ok((result, retained))
    })
}

pub(crate) fn fill_region_from_source(
    source: &p::SourceSections,
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<FillResult> {
    if !matches!(kind, FillKind::Sparse { .. }) {
        return fill_region(input, target, kind, features, policy, b);
    }
    // Resolve inside the fill allocation scope: every escaping reference string
    // is newly charged there, rather than moving a precharged allocation across
    // a temporary-scope boundary and counting it twice.
    fill_region_impl(input, target, kind, features, policy, Some(source), None, b)
}

/// A named producer choice, not a foundation certificate. Its candidate rows
/// use the preceding *actual* sparse product's axis and build-frame phase.
/// The independent prior-only foundation audit must still prove every path;
/// changed sections can clip away a predecessor and leave a real gap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorAlignedSparse {
    pub previous_fill_sha256: String,
    pub requested_reference_fraction: f64,
    pub selected_axis: Axis,
    /// Requested build-frame phase copied from the prior fill policy.
    pub selected_phase_mm: f64,
    /// Phase actually placed on the integer lattice after quantization.
    pub selected_lattice_phase_mm: f64,
    pub original_axis: Axis,
    pub original_phase_mm: f64,
    /// Real finite-target line volume divided by target area times slab height.
    /// It is not relabelled as the caller's nominal requested fraction.
    pub actual_intended_volume_ratio: Option<f64>,
    pub desired_volume_mm3: f64,
    pub path_count: usize,
}
impl PriorAlignedSparse {
    fn retained_bytes(&self) -> p::Result<u64> {
        let bytes = std::mem::size_of::<Self>()
            .checked_add(self.previous_fill_sha256.capacity())
            .ok_or_else(|| {
                p::error(
                    "resource_budget",
                    "Prior-aligned sparse evidence size overflow",
                )
            })?;
        u64::try_from(bytes).map_err(|_| {
            p::error(
                "resource_budget",
                "Prior-aligned sparse evidence size overflow",
            )
        })
    }
}

/// Public geometry candidate for independent source and foundation tests.
/// It cannot grant an executable role: a missing/shifted prior bead is still
/// refused by the normal foundation audit on the eventual deposition plan.
pub fn fill_prior_aligned_profiled(
    frozen: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    requested_policy: &FillPolicy,
    previous: &FillResult,
    b: &mut WorkBudget,
) -> p::Result<(FillResult, PriorAlignedSparse)> {
    b.temporary(|b| {
        let source = p::section_plan_source_with_policy(
            frozen,
            &requested_policy.accuracy,
            section_policy,
            b,
        )?;
        let (result, evidence) = fill_prior_aligned_from_source(
            &source,
            input,
            target,
            kind,
            features,
            requested_policy,
            previous,
            b,
        )?;
        let retained = result
            .retained_bytes()?
            .checked_add(evidence.retained_bytes()?)
            .ok_or_else(|| p::error("resource_budget", "Prior sparse result size overflow"))?;
        Ok(((result, evidence), retained))
    })
}

pub(crate) fn fill_prior_aligned_from_source(
    source: &p::SourceSections,
    input: LayerInput<'_>,
    target: &PolygonSet,
    kind: FillKind,
    features: &d::FeatureSet,
    requested_policy: &FillPolicy,
    previous: &FillResult,
    b: &mut WorkBudget,
) -> p::Result<(FillResult, PriorAlignedSparse)> {
    let FillKind::Sparse { fraction } = kind else {
        return Err(p::error(
            "sparse_prior_scope",
            "Prior-aligned layout requires sparse material",
        ));
    };
    b.checkpoint()?;
    let adjacent = previous
        .slab
        .index
        .checked_add(1)
        .is_some_and(|index| index == input.section.slab.index)
        && previous.slab.top == input.section.slab.bottom;
    if !adjacent
        || previous.object_id != input.section.object.id
        || previous.source_sha256 != input.section.object.geometry.artifact.sha256
        || previous.kind != kind
        || previous.sparse_lattice.as_ref().is_none_or(|reference| {
            reference.requested_reference_fraction != fraction || reference.pitch_ticks.is_none()
        })
        || previous.paths.is_empty()
        || previous.policy.width_mm != requested_policy.width_mm
        || previous.policy.nozzle_diameter_mm != requested_policy.nozzle_diameter_mm
        || previous.policy.accuracy != requested_policy.accuracy
    {
        return Err(p::error(
            "sparse_prior_scope",
            "Only an adjacent actual same-source sparse product with the same nominal fraction and bead policy can select this layout",
        ));
    }
    let previous_fill_sha256 = m::canonical_hash_bounded(previous, b)?;
    let mut selected = requested_policy.clone();
    selected.axis = previous.policy.axis;
    selected.phase_mm = previous.policy.phase_mm;
    let mut result = fill_region_from_source(source, input, target, kind, features, &selected, b)?;
    let actual_intended_volume_ratio = result
        .sparse_lattice
        .as_ref()
        .and_then(|reference| reference.finite_target_intended_volume_ratio);
    let desired_volume_mm3 = result.volumes.desired_mm3.ok_or_else(|| {
        p::error(
            "sparse_volume",
            "Generated prior-aligned sparse paths lack actual desired volume",
        )
    })?;
    let evidence = PriorAlignedSparse {
        previous_fill_sha256,
        requested_reference_fraction: fraction,
        selected_axis: selected.axis,
        selected_phase_mm: selected.phase_mm,
        selected_lattice_phase_mm: result.actual_phase_mm,
        original_axis: requested_policy.axis,
        original_phase_mm: requested_policy.phase_mm,
        actual_intended_volume_ratio,
        desired_volume_mm3,
        path_count: result.paths.len(),
    };
    b.metadata(&evidence)?;
    result.prior_aligned_sparse = Some(evidence.clone());
    Ok((result, evidence))
}

pub(super) fn resolve(
    source: &p::SourceSections,
    section: &LayerSection,
    fraction: f64,
    policy: &FillPolicy,
    b: &mut WorkBudget,
) -> p::Result<SparseLattice> {
    b.checkpoint()?;
    FillKind::Sparse { fraction }.fraction()?;
    let sections = source.sections();
    if sections.accuracy != policy.accuracy {
        return Err(p::error(
            "sparse_reference",
            "Source and fill accuracy differ.",
        ));
    }
    let mut expected = None;
    for object in &sections.objects {
        for candidate in object {
            b.charge(0, 1)?;
            if candidate.object.id == section.object.id
                && candidate.slab.index == section.slab.index
            {
                expected = Some(candidate);
                break;
            }
        }
        if expected.is_some() {
            break;
        }
    }
    let expected = expected.ok_or_else(|| {
        p::error(
            "sparse_reference",
            "Selected layer is absent from the verified source.",
        )
    })?;
    if !std::ptr::eq(section, expected) {
        let equal = b.temporary(|b| {
            let a = m::canonical_hash_bounded(section, b)?;
            let z = m::canonical_hash_bounded(expected, b)?;
            Ok((a == z, 0))
        })?;
        if !equal {
            return Err(p::error(
                "sparse_reference",
                "Selected layer differs from the actual source section.",
            ));
        }
    }
    let layers = sections.layer_policy.as_ref().ok_or_else(|| {
        p::error(
            "sparse_reference",
            "Sparse reference requires actual profile-bound layers.",
        )
    })?;
    // FS04 has already verified the actual profile values and origin. A
    // native explicit width overrides defaults for BOTH flow and lattice;
    // regular height alone stays independent of the selected slab height.
    let width = policy.width_mm;
    let height = layers.regular_height_mm;
    let q = Quantizer::new(&policy.accuracy)?;
    let actual_height = q.mm(section.slab.top - section.slab.bottom);
    let actual_bead = d::DesiredBead {
        width_mm: policy.width_mm,
        height_mm: actual_height,
        cross_section: d::CrossSection::RoundedRectangle,
    };
    let actual_area = d::bead_area(&actual_bead).map_err(|e| p::error(&e.code, e.message))?;
    // Fill.cpp selects regular/noninitial flow; Flow.cpp:120-134 takes the
    // effective explicit width unchanged, not a second unrelated default.
    // This is the native f64 formula plus reported grid rounding, not donor
    // f32 bit parity or a measured density law.
    let reference_bead = d::DesiredBead {
        width_mm: width,
        height_mm: height,
        cross_section: d::CrossSection::RoundedRectangle,
    };
    let area = d::bead_area(&reference_bead).map_err(|e| p::error(&e.code, e.message))?;
    let spacing = area / height;
    let pitch = if fraction == 0. {
        None
    } else {
        let ticks = (spacing / fraction / policy.accuracy.quantum_mm).floor();
        if !ticks.is_finite() || ticks < 1. || ticks > policy.accuracy.max_coordinate_ticks as f64 {
            return Err(p::error(
                "fill_spacing",
                "Reference sparse pitch is unresolved or out of range.",
            ));
        }
        Some(ticks as i64)
    };
    let phase_ticks = q.tick(policy.phase_mm)?;
    b.metadata(&(
        &sections.request_sha256,
        &sections.candidate_sha256,
        &layers.process.profile.sha256,
        &layers.machine.profile.sha256,
        &layers.references.regular_height,
    ))?;
    b.charge(std::mem::size_of::<SparseLattice>() as u64 + 64, 1)?;
    let reference_density = pitch.map_or(0., |ticks| area / (height * q.mm(ticks)));
    let actual_density = pitch.map_or(0., |ticks| actual_area / (actual_height * q.mm(ticks)));
    if !reference_density.is_finite() || !actual_density.is_finite() {
        return Err(p::error(
            "numeric_overflow",
            "Sparse nominal density overflow.",
        ));
    }
    Ok(SparseLattice {
        request_sha256: sections.request_sha256.clone(),
        candidate_sha256: sections.candidate_sha256.clone(),
        process_profile_sha256: layers.process.profile.sha256.clone(),
        machine_profile_sha256: layers.machine.profile.sha256.clone(),
        spacing_source_sha256: "868d39d19dc1b85c5e7dd4f162ecf10a3220b54517acc11fd77a99918635aa87",
        flow_source_sha256: "04df4f9ed1cc2070b5c2735c9185cc068982d341d40fca141bab1e80b58ada3e",
        reference_width_origin: "explicit_native_fill_policy.width_mm",
        reference_height_source: layers.references.regular_height.clone(),
        reference_width_mm: width,
        reference_height_mm: height,
        reference_area_mm2: area,
        reference_flow_spacing_mm: spacing,
        requested_reference_fraction: fraction,
        pitch_ticks: pitch,
        pitch_mm: pitch.map(|t| q.mm(t)),
        phase_ticks,
        phase_mm: q.mm(phase_ticks),
        reference_nominal_strip_density: reference_density,
        actual_nominal_strip_density: actual_density,
        actual_bead_width_mm: policy.width_mm,
        actual_bead_height_mm: actual_height,
        actual_bead_area_mm2: actual_area,
        finite_target_intended_volume_ratio: None,
    })
}
