//! Explicit wider sparse material on a source-bound prior lattice. This is a
//! geometry and line-volume choice, never a foundation or bridge certificate.
use super::*;

/// The requested sparse fraction is retained separately from the selected
/// reference fraction needed to preserve the prior lattice at a wider width.
/// Neither nominal density nor the corridor width grants an anchored bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopAnchorSparse {
    pub previous_fill_sha256: String,
    pub ordinary_fill_sha256: String,
    pub selected_fill_sha256: String,
    pub requested_reference_fraction: f64,
    pub selected_reference_fraction: f64,
    pub requested_width_mm: f64,
    pub selected_width_mm: f64,
    pub selected_axis: Axis,
    pub selected_lattice_phase_mm: f64,
    pub selected_pitch_ticks: i64,
    pub ordinary_desired_volume_mm3: f64,
    pub selected_desired_volume_mm3: f64,
    pub added_desired_volume_mm3: f64,
    pub selected_finite_target_intended_volume_ratio: Option<f64>,
}
impl TopAnchorSparse {
    fn retained_bytes(&self) -> p::Result<u64> {
        let size = std::mem::size_of::<Self>()
            .checked_add(self.previous_fill_sha256.capacity())
            .and_then(|n| n.checked_add(self.ordinary_fill_sha256.capacity()))
            .and_then(|n| n.checked_add(self.selected_fill_sha256.capacity()))
            .ok_or_else(|| p::error("resource_budget", "Top-anchor evidence size overflow"))?;
        u64::try_from(size)
            .map_err(|_| p::error("resource_budget", "Top-anchor evidence size overflow"))
    }
}

/// The caller explicitly chooses `selected_width_mm`; the existing source
/// and target producer clips the resulting actual beads. A named density
/// change is calculated to retain the prior integer pitch. The independent
/// foundation and bridge producers must verify all actual support and anchors.
pub fn fill_top_anchor_profiled(
    frozen: &m::FrozenPlan,
    section_policy: p::SectionPolicy,
    input: LayerInput<'_>,
    target: &PolygonSet,
    requested_kind: FillKind,
    features: &d::FeatureSet,
    requested_policy: &FillPolicy,
    previous: &FillResult,
    selected_width_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<(FillResult, TopAnchorSparse)> {
    b.temporary(|b| {
        let source = p::section_plan_source_with_policy(
            frozen,
            &requested_policy.accuracy,
            section_policy,
            b,
        )?;
        let (selected, evidence) = fill_top_anchor_from_source(
            &source,
            input,
            target,
            requested_kind,
            features,
            requested_policy,
            previous,
            selected_width_mm,
            b,
        )?;
        let retained = selected
            .retained_bytes()?
            .checked_add(evidence.retained_bytes()?)
            .ok_or_else(|| p::error("resource_budget", "Top-anchor result size overflow"))?;
        Ok(((selected, evidence), retained))
    })
}

pub(crate) fn fill_top_anchor_from_source(
    source: &p::SourceSections,
    input: LayerInput<'_>,
    target: &PolygonSet,
    requested_kind: FillKind,
    features: &d::FeatureSet,
    requested_policy: &FillPolicy,
    previous: &FillResult,
    selected_width_mm: f64,
    b: &mut WorkBudget,
) -> p::Result<(FillResult, TopAnchorSparse)> {
    let FillKind::Sparse { fraction } = requested_kind else {
        return Err(p::error(
            "sparse_anchor_scope",
            "Top-anchor material requires sparse fill",
        ));
    };
    if fraction <= 0.
        || !selected_width_mm.is_finite()
        || selected_width_mm <= requested_policy.width_mm
    {
        return Err(p::error(
            "sparse_anchor_scope",
            "A finite, explicitly wider bead and nonzero original sparse fraction are required",
        ));
    }
    // This source-bound call authenticates the actual predecessor and produces
    // the ordinary comparator on the same target. Its entire allocation is
    // charged to the caller's unchanged operation budget.
    let (ordinary, ordinary_choice) = super::sparse::fill_prior_aligned_from_source(
        source,
        input,
        target,
        requested_kind,
        features,
        requested_policy,
        previous,
        b,
    )?;
    let prior_pitch = previous
        .sparse_lattice
        .as_ref()
        .and_then(|lattice| lattice.pitch_ticks)
        .ok_or_else(|| {
            p::error(
                "sparse_anchor_scope",
                "Actual predecessor has no sparse pitch",
            )
        })?;
    let layers = source.sections().layer_policy.as_ref().ok_or_else(|| {
        p::error(
            "sparse_reference",
            "Top-anchor width needs actual profile regular height",
        )
    })?;
    let q = Quantizer::new(&requested_policy.accuracy)?;
    let pitch_mm = q.mm(prior_pitch);
    if selected_width_mm >= pitch_mm {
        return Err(p::error(
            "sparse_anchor_scope",
            "Wider neighboring sparse rows must remain separate on the prior pitch",
        ));
    }
    let selected_bead = d::DesiredBead {
        width_mm: selected_width_mm,
        height_mm: layers.regular_height_mm,
        cross_section: d::CrossSection::RoundedRectangle,
    };
    let reference_area = d::bead_area(&selected_bead).map_err(|e| p::error(&e.code, e.message))?;
    let spacing = reference_area / layers.regular_height_mm;
    // Choose the centre of the quantization bin. The ordinary sparse producer
    // still resolves and verifies the exact integer pitch; no lattice is
    // injected into its result.
    let bin_midpoint = (prior_pitch as f64 + 0.5) * requested_policy.accuracy.quantum_mm;
    let selected_fraction = spacing / bin_midpoint;
    FillKind::Sparse {
        fraction: selected_fraction,
    }
    .fraction()?;
    let mut policy = requested_policy.clone();
    policy.width_mm = selected_width_mm;
    policy.axis = ordinary_choice.selected_axis;
    policy.phase_mm = ordinary_choice.selected_lattice_phase_mm;
    let selected = super::sparse::fill_region_from_source(
        source,
        input,
        target,
        FillKind::Sparse {
            fraction: selected_fraction,
        },
        features,
        &policy,
        b,
    )?;
    let lattice = selected.sparse_lattice.as_ref().ok_or_else(|| {
        p::error(
            "sparse_anchor_scope",
            "Selected sparse product lacks a profile lattice",
        )
    })?;
    if lattice.pitch_ticks != Some(prior_pitch)
        || lattice.phase_ticks != q.tick(ordinary.actual_phase_mm)?
        || selected.policy.axis != ordinary.policy.axis
    {
        return Err(p::error(
            "sparse_anchor_scope",
            "Selected wider material changed the verified prior lattice",
        ));
    }
    let ordinary_volume = ordinary.volumes.desired_mm3.ok_or_else(|| {
        p::error(
            "sparse_volume",
            "Ordinary sparse product lacks commanded line volume",
        )
    })?;
    let selected_volume = selected.volumes.desired_mm3.ok_or_else(|| {
        p::error(
            "sparse_volume",
            "Selected sparse product lacks commanded line volume",
        )
    })?;
    let added = selected_volume - ordinary_volume;
    if !added.is_finite() || added <= 0. {
        return Err(p::error(
            "sparse_anchor_scope",
            "Wider material did not add finite commanded line volume",
        ));
    }
    let evidence = TopAnchorSparse {
        previous_fill_sha256: ordinary_choice.previous_fill_sha256,
        ordinary_fill_sha256: m::canonical_hash_bounded(&ordinary, b)?,
        selected_fill_sha256: m::canonical_hash_bounded(&selected, b)?,
        requested_reference_fraction: fraction,
        selected_reference_fraction: selected_fraction,
        requested_width_mm: requested_policy.width_mm,
        selected_width_mm,
        selected_axis: selected.policy.axis,
        selected_lattice_phase_mm: selected.actual_phase_mm,
        selected_pitch_ticks: prior_pitch,
        ordinary_desired_volume_mm3: ordinary_volume,
        selected_desired_volume_mm3: selected_volume,
        added_desired_volume_mm3: added,
        selected_finite_target_intended_volume_ratio: lattice.finite_target_intended_volume_ratio,
    };
    b.metadata(&evidence)?;
    Ok((selected, evidence))
}
