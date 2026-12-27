use super::*;
use crate::{fill, walls};

fn disabled(value: &bool) -> bool {
    !*value
}

/// Route configuration only: the resolved native stage types remain authoritative.
/// No implicit nozzle, accuracy, width, speed or solid/sparse choice is supplied.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePolicy {
    pub schema: String,
    pub accuracy: p::AccuracyPolicy,
    pub nozzle_diameter_mm: f64,
    pub wall_width_mm: f64,
    pub wall_count: u32,
    pub wall_spacing_mm: f64,
    pub outer_first: bool,
    pub miter_limit: f64,
    pub arc_tolerance_mm: f64,
    pub max_boundary_deviation_mm: f64,
    pub boundary_sample_step_mm: f64,
    pub fill_width_mm: f64,
    pub wall_overlap_mm: f64,
    pub fill_phase_mm: f64,
    pub overlap_check_step_mm: f64,
    /// Surface partition uses actual adjacent native sections. Solid fills all
    /// remaining interior; sparse fraction applies only to its disjoint domain.
    pub top_thickness_mm: f64,
    pub bottom_thickness_mm: f64,
    pub sparse_fraction: f64,
    /// Opt in to stacking later sparse rows on the adjacent actual sparse
    /// product. The first sparse slab keeps the ordinary profile lattice.
    /// This is a geometry choice, never a foundation or process grant.
    #[serde(default, skip_serializing_if = "disabled")]
    pub prior_aligned_sparse: bool,
    pub solid: bool,
    pub tool: u32,
    pub limits: d::Limits,
    pub scheduler: crate::native_schedule::ScheduleProfile,
    pub process: l::ProcessOptions,
}
impl NativePolicy {
    pub fn walls(&self) -> walls::WallPolicy {
        walls::WallPolicy {
            width_mm: self.wall_width_mm,
            nozzle_diameter_mm: self.nozzle_diameter_mm,
            count: self.wall_count,
            spacing_mm: self.wall_spacing_mm,
            order: if self.outer_first {
                walls::WallOrder::OuterFirst
            } else {
                walls::WallOrder::InnerFirst
            },
            join: p::OffsetJoin::Miter {
                limit: self.miter_limit,
            },
            arc_tolerance_mm: self.arc_tolerance_mm,
            max_boundary_deviation_mm: self.max_boundary_deviation_mm,
            boundary_sample_step_mm: self.boundary_sample_step_mm,
            tool: self.tool,
            accuracy: self.accuracy.clone(),
        }
    }
    pub fn fill(&self, layer: u32) -> fill::FillPolicy {
        fill::FillPolicy {
            width_mm: self.fill_width_mm,
            nozzle_diameter_mm: self.nozzle_diameter_mm,
            arc_tolerance_mm: self.arc_tolerance_mm,
            wall_overlap_mm: self.wall_overlap_mm,
            phase_mm: self.fill_phase_mm,
            overlap_check_step_mm: self.overlap_check_step_mm,
            axis: if layer % 2 == 0 {
                fill::Axis::X
            } else {
                fill::Axis::Y
            },
            tool: self.tool,
            accuracy: self.accuracy.clone(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema != "3dp/native-slice-policy/1" {
            return Err(fail(
                "invalid_policy",
                "Expected 3dp/native-slice-policy/1.",
                2,
            ));
        }
        if !self.sparse_fraction.is_finite() || !(0. ..1.).contains(&self.sparse_fraction) {
            return Err(fail(
                "fill_density",
                "Sparse fraction must be finite in [0,1); full density uses solid.",
                2,
            ));
        }
        if self.prior_aligned_sparse && (self.solid || self.sparse_fraction == 0.) {
            return Err(fail(
                "sparse_prior_scope",
                "Prior-aligned sparse layout requires explicit nonzero sparse interior",
                2,
            ));
        }
        if self.process.contact_process.is_some()
            || self.process.bridge_process.is_some()
            || self.process.operating_policy.is_some()
            || self.process.native_schedule.is_some()
        {
            return Err(fail(
                "derived_process",
                "Contact, bridge and operating bindings are re-derived from actual generated paths and frozen profiles; do not supply precomputed bindings.",
                2,
            ));
        }
        p::Quantizer::new(&self.accuracy)?;
        Ok(())
    }
}
