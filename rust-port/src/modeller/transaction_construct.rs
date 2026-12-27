//! Construct preparation and attachment requirements, using the existing transaction store.
use super::super::check::{CheckReport, CheckStatus};
use super::super::construct_candidate::{self, ConstructCandidate};
use super::super::mesh::{ModelAsset, ModelResult};
use super::super::operations::construct_kernel::{ConstructOp, KernelLimits};
use super::super::operations::construct_primitive::PrimitiveParams;
use super::super::operations::Work;
use super::super::select::FaceSet;
use super::{error, RequiredChecks};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConstructParams {
    pub operation: ConstructOp,
    pub primitive: PrimitiveParams,
    #[serde(default)]
    pub limits: KernelLimits,
}

/// Enclosed material volume of the selected, checked object. The uncertainty is
/// an absolute forward bound for the separate, compensated f64 surface integral;
/// face provenance and the Boolean backend do not contribute to this proof.
#[derive(Clone, Copy)]
pub(super) struct CheckedVolume {
    pub(super) mm3: f64,
    pub(super) error_mm3: f64,
}

fn unchecked(message: impl Into<String>) -> super::super::mesh::ModelError {
    error("edit_construct_attachment_unchecked", "require", message, 1)
}

fn checked_volume(
    asset: &ModelAsset,
    report: &CheckReport,
    object: usize,
    work: &mut Work,
) -> ModelResult<CheckedVolume> {
    if report.shells_truncated {
        return Err(unchecked(
            "Positive material addition requires the complete checked shell inventory.",
        ));
    }
    let mut shells = 0usize;
    for shell in &report.shells {
        work.step(1)?;
        if shell.example_face.object != object {
            continue;
        }
        if !shell.closed
            || shell.nesting_depth.is_none()
            || !shell.signed_volume_mm3.is_some_and(f64::is_finite)
        {
            return Err(unchecked(
                "Selected-object shell closure, nesting or volume is unresolved.",
            ));
        }
        shells += 1;
    }
    if shells == 0 {
        return Err(unchecked(
            "The selected object has no complete checked shell.",
        ));
    }
    let selected = asset
        .objects
        .get(object)
        .ok_or_else(|| unchecked("Selected object is absent."))?;
    let mesh = asset
        .meshes
        .get(selected.mesh)
        .ok_or_else(|| unchecked("Selected mesh is absent."))?;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for chunk in mesh.positions.chunks(4096) {
        work.step(chunk.len() as u64)?;
        work.check()?;
        for point in chunk {
            if point.iter().any(|v| !v.is_finite()) {
                return Err(unchecked("Selected mesh has a nonfinite position."));
            }
            for axis in 0..3 {
                lo[axis] = lo[axis].min(point[axis]);
                hi[axis] = hi[axis].max(point[axis]);
            }
        }
    }
    if lo.iter().chain(hi.iter()).any(|v| !v.is_finite()) {
        return Err(unchecked("Selected mesh bounds are not finite."));
    }
    let centre: [f64; 3] = std::array::from_fn(|i| lo[i] * 0.5 + hi[i] * 0.5);
    if centre.iter().any(|v| !v.is_finite()) {
        return Err(unchecked("Selected mesh centre is not representable."));
    }
    // A closed oriented boundary integrates to six times its enclosed volume.
    // One centre for all faces preserves the signs of nested cavity shells.
    let (mut sum, mut correction, mut magnitude) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (face, corners) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        if face % 4096 == 0 {
            work.check()?;
        }
        let points = corners.map(|index| mesh.positions.get(index as usize).copied());
        let [Some(a), Some(b), Some(c)] = points else {
            return Err(unchecked("Selected mesh has an invalid face index."));
        };
        let a: [f64; 3] = std::array::from_fn(|i| a[i] - centre[i]);
        let b: [f64; 3] = std::array::from_fn(|i| b[i] - centre[i]);
        let c: [f64; 3] = std::array::from_fn(|i| c[i] - centre[i]);
        let terms = [
            a[0] * b[1] * c[2],
            -a[0] * b[2] * c[1],
            a[1] * b[2] * c[0],
            -a[1] * b[0] * c[2],
            a[2] * b[0] * c[1],
            -a[2] * b[1] * c[0],
        ];
        let term: f64 = terms.iter().sum();
        let term_magnitude: f64 = terms.iter().map(|v| v.abs()).sum();
        magnitude += term_magnitude;
        // Neumaier summation keeps accumulation error proportional to the sum
        // of absolute products rather than face_count times that sum.
        let next = sum + term;
        correction += if sum.abs() >= term.abs() {
            (sum - next) + term
        } else {
            (term - next) + sum
        };
        sum = next;
        if !sum.is_finite() || !correction.is_finite() || !magnitude.is_finite() {
            return Err(unchecked(
                "Selected-object volume arithmetic is not finite.",
            ));
        }
    }
    // Six products, their subtraction/addition, centering and compensated sum
    // are covered by 64 ulps of their absolute magnitude. Underflow gets an
    // absolute term per face. If the bound is unrepresentable, refuse.
    let error_mm3 = (64.0 * f64::EPSILON * magnitude
        + 64.0 * mesh.triangles.len() as f64 * f64::MIN_POSITIVE)
        / 6.0;
    let mm3 = (sum + correction) / 6.0;
    if !mm3.is_finite() || !error_mm3.is_finite() || error_mm3 <= 0.0 {
        return Err(unchecked(
            "Selected-object volume or numerical uncertainty is not representable.",
        ));
    }
    Ok(CheckedVolume { mm3, error_mm3 })
}

/// Exact face membership alone cannot prove a passage remains open after adding
/// material. Keep that declaration intact and refuse until a clearance proof exists.
pub(super) fn check_semantics(
    declarations: &[super::super::feature::FeatureDeclaration],
    work: &mut Work,
) -> ModelResult<()> {
    for declaration in declarations {
        work.step(1)?;
        if super::super::cut_semantics::is_semantic(declaration) {
            return Err(error(
                "edit_feature_unresolved",
                "features",
                format!(
                    "Construct cannot prove opening/boundary clearance for {}; preserve this declaration and use an operation with a clearance proof.",
                    declaration.name
                ),
                1,
            ));
        }
    }
    Ok(())
}

/// The transaction admits parent and selections before entering this check. Backend
/// import success cannot stand in for independent checks of the input geometry.
pub(super) fn check_parent(
    parent: &ModelAsset,
    required: &RequiredChecks,
    selected_object: usize,
    require_added_volume: bool,
    work: &mut Work,
) -> ModelResult<Option<CheckedVolume>> {
    let mut options = required.options.clone();
    options.limits.max_bytes = options.limits.max_bytes.min(work.remaining_bytes());
    options.limits.max_elapsed_ms = options.limits.max_elapsed_ms.min(work.remaining_ms());
    options.limits.max_examples = options.limits.max_examples.min(work.limits().max_examples);
    options.limits.cancellation = work.limits().cancellation.clone();
    let remaining_steps = work.limits().max_work_steps.saturating_sub(work.steps());
    let (checked, consumed) =
        super::super::check::check_asset_observed(parent, &options, remaining_steps);
    work.step(consumed.total_steps())?;
    work.check()?;
    if consumed.aggregate_exhausted {
        return Err(error(
            "edit_budget_exceeded",
            "max_work_steps",
            "Construct input checking exhausted the edit work allowance.",
            2,
        ));
    }
    let report = checked?;
    for &name in &required.checks {
        let section = report.section(name).ok_or_else(|| {
            error(
                "edit_construct_input_unchecked",
                "require",
                "An independent input check is absent.",
                1,
            )
        })?;
        if section.status != CheckStatus::Completed
            || section.findings != 0
            || section.inconclusive != 0
        {
            return Err(error(
                "edit_construct_input_invalid",
                "require",
                format!(
                    "Construct input {name:?}: {:?}, {} findings, {} inconclusive; no Boolean was run.",
                    section.status, section.findings, section.inconclusive
                ),
                1,
            ));
        }
    }
    if require_added_volume {
        Ok(Some(checked_volume(
            parent,
            &report,
            selected_object,
            work,
        )?))
    } else {
        Ok(None)
    }
}

pub(super) fn prepare(
    parent: &ModelAsset,
    selected: &FaceSet,
    protected: &FaceSet,
    params: &ConstructParams,
    work: &mut Work,
) -> ModelResult<ConstructCandidate> {
    construct_candidate::prepare_construct(
        parent,
        selected,
        protected,
        |mesh, material_count, work| {
            super::super::construct_worker::run(
                mesh,
                &params.primitive,
                material_count,
                params.operation,
                &params.limits,
                work,
            )
        },
        work,
    )
}

/// Union in this workflow means an attached addition to an existing solid. Closed
/// cavity shells are allowed; a separate outward shell is a detached solid. Full
/// shell coverage is essential because diagnostic truncation must not hide one.
pub(super) fn verify_attachment(
    params: &ConstructParams,
    candidate: &ConstructCandidate,
    checked: &CheckReport,
    input_volume: Option<CheckedVolume>,
    work: &mut Work,
) -> ModelResult<()> {
    if params.operation != ConstructOp::Union {
        return Ok(());
    }
    let source_faces = candidate.summary.unchanged_faces + candidate.summary.split_output_faces;
    if source_faces == 0 || candidate.summary.generated_faces == 0 {
        return Err(error(
            "edit_construct_no_attachment",
            "parameters.primitive",
            "An attached union must retain source surface and add primitive surface; a swallowed operand or unchanged object is not an attached-base edit.",
            1,
        ));
    }
    if checked.shells_truncated {
        return Err(error(
            "edit_construct_attachment_unchecked",
            "require.options.limits.max_shell_records",
            "Attachment requires the complete checked shell inventory.",
            1,
        ));
    }
    let mut solid_shells = 0usize;
    for shell in &checked.shells {
        if shell.example_face.object != candidate.summary.selected_object {
            continue;
        }
        let depth = shell.nesting_depth.ok_or_else(|| {
            error(
                "edit_construct_attachment_unchecked",
                "require",
                "The selected object's shell nesting is unresolved.",
                1,
            )
        })?;
        if depth % 2 == 0 {
            solid_shells += 1;
        }
    }
    if solid_shells != 1 {
        return Err(error(
            "edit_construct_detached",
            "parameters.primitive",
            format!(
                "The selected union has {solid_shells} solid shells; an attached base must form one connected solid."
            ),
            1,
        ));
    }
    let source = input_volume.ok_or_else(|| unchecked("Input volume was not checked."))?;
    let output = checked_volume(
        &candidate.asset,
        checked,
        candidate.summary.selected_object,
        work,
    )?;
    let addition = output.mm3 - source.mm3;
    let uncertainty = output.error_mm3 + source.error_mm3;
    if !addition.is_finite() || !uncertainty.is_finite() {
        return Err(unchecked("Added-volume comparison is not representable."));
    }
    if addition <= uncertainty {
        return Err(error(
            "edit_construct_no_attachment",
            "parameters.primitive",
            format!(
                "Positive material volume addition is not proven: measured change {addition} mm^3, numerical uncertainty {uncertainty} mm^3."
            ),
            1,
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn ensure_test_worker() {
    // The same resolution the production edit uses: FMODELLER_WORKER_BIN when set, otherwise the
    // companion beside the (test) executable. A missing companion fails here, never skips.
    let binary = crate::modeller::construct_worker::worker_path().expect("companion path resolves");
    assert!(
        binary.is_file(),
        "FM07 transaction tests need the real compiled companion, absent at {} (build it first: \
         cargo build --release --locked --features model-render --bin fmodeller-worker, or set \
         FMODELLER_WORKER_BIN)",
        binary.display()
    );
    let scratch = crate::modeller::construct_worker::scratch_root().expect("worker scratch root");
    assert!(
        scratch.is_dir(),
        "Worker scratch absent: {}",
        scratch.display()
    );
}
