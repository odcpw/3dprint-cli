//! Profile-bound layer heights; uniform geometry sampling remains a separate API.
use super::{AccuracyPolicy, LayerSlab, Quantizer, Result, WorkBudget, error};
use crate::manufacturing::{
    FixedSlabs, LayerProfile, LayerValueRef, ProfileIdentity, ProfileLayerPolicy, ThinFinalLayer,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedLayerPolicy {
    pub machine: ProfileIdentity,
    pub process: ProfileIdentity,
    pub references: ProfileLayerPolicy,
    pub first_height_mm: f64,
    pub regular_height_mm: f64,
    pub minimum_height_mm: f64,
    pub maximum_height_mm: f64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalLayerAction {
    Exact,
    Quantized,
    SnappedToBoundary,
    RetainedRemainder,
    MergedPrevious,
}
#[derive(Debug, Clone, Serialize)]
pub struct ProfiledSlabs {
    pub slabs: Vec<LayerSlab>,
    pub policy: ResolvedLayerPolicy,
    pub final_action: FinalLayerAction,
    pub source_top_mm: f64,
    pub final_top_delta_mm: f64,
}

pub fn resolve_layer_policy(
    machine: &ProfileIdentity,
    process: &ProfileIdentity,
    references: &ProfileLayerPolicy,
    budget: &mut WorkBudget,
) -> Result<ResolvedLayerPolicy> {
    let machine_doc: serde_json::Value =
        serde_json::from_slice(&super::mesh::read_bound(&machine.profile, budget)?).map_err(
            |e| {
                error(
                    "layer_profile",
                    format!("Machine profile must expose JSON layer values: {e}"),
                )
            },
        )?;
    let process_doc: serde_json::Value =
        serde_json::from_slice(&super::mesh::read_bound(&process.profile, budget)?).map_err(
            |e| {
                error(
                    "layer_profile",
                    format!("Process profile must expose JSON layer values: {e}"),
                )
            },
        )?;
    let scalar = |reference: &LayerValueRef| -> Result<f64> {
        if !reference.pointer.starts_with('/') {
            return Err(error(
                "layer_profile",
                "Layer value needs an explicit JSON pointer.",
            ));
        }
        let doc = match reference.profile {
            LayerProfile::Machine => &machine_doc,
            LayerProfile::Process => &process_doc,
        };
        let value = doc.pointer(&reference.pointer).ok_or_else(|| {
            error(
                "layer_profile",
                format!("Missing layer field {}.", reference.pointer),
            )
        })?;
        let number=value.as_f64().or_else(||value.as_str().and_then(|v|v.parse::<f64>().ok()))
            .filter(|v|v.is_finite() && *v>0.).ok_or_else(||error("layer_profile","Layer height must be a finite positive scalar in millimetres; percentages/booleans are not inferred."))?;
        Ok(number)
    };
    let resolved = ResolvedLayerPolicy {
        machine: machine.clone(),
        process: process.clone(),
        references: references.clone(),
        first_height_mm: scalar(&references.first_height)?,
        regular_height_mm: scalar(&references.regular_height)?,
        minimum_height_mm: scalar(&references.minimum_height)?,
        maximum_height_mm: scalar(&references.maximum_height)?,
    };
    resolved.validate()?;
    budget.metadata(&resolved)?;
    Ok(resolved)
}
impl ResolvedLayerPolicy {
    fn validate(&self) -> Result<()> {
        let values = [
            self.first_height_mm,
            self.regular_height_mm,
            self.minimum_height_mm,
            self.maximum_height_mm,
        ];
        if values.iter().any(|v| !v.is_finite() || *v <= 0.)
            || self.minimum_height_mm > self.maximum_height_mm
            || [self.first_height_mm, self.regular_height_mm]
                .iter()
                .any(|h| *h < self.minimum_height_mm || *h > self.maximum_height_mm)
        {
            return Err(error(
                "layer_profile",
                "First/regular/minimum/maximum heights are inconsistent.",
            ));
        }
        Ok(())
    }
}

pub fn profiled_slabs(
    request: &FixedSlabs,
    source_top_mm: f64,
    policy: &ResolvedLayerPolicy,
    accuracy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<ProfiledSlabs> {
    // Reopen the generating identities: public/serialized values are not trusted
    // merely because they once came from this resolver.
    let reopened =
        resolve_layer_policy(&policy.machine, &policy.process, &policy.references, budget)?;
    if &reopened != policy {
        return Err(error(
            "layer_profile_changed",
            "Resolved layer values differ from their bound profile fields.",
        ));
    }
    let q = Quantizer::new(accuracy)?;
    if !request.origin_z_mm.is_finite()
        || request.origin_z_mm < 0.
        || request.count == 0
        || !source_top_mm.is_finite()
        || source_top_mm <= request.origin_z_mm
    {
        return Err(error(
            "invalid_slabs",
            "Profile slabs need a finite positive source extent and nonzero layer capacity.",
        ));
    }
    let origin = request.origin_z_mm;
    let boundary = |i: u32| {
        if i == 0 {
            origin
        } else {
            origin + policy.first_height_mm + (i - 1) as f64 * policy.regular_height_mm
        }
    };
    let source_tick = q.tick(source_top_mm)?;
    let mut target = source_tick;
    let mut action = if q.mm(source_tick) == source_top_mm {
        FinalLayerAction::Exact
    } else {
        FinalLayerAction::Quantized
    };
    if policy.references.snap_within_accuracy {
        // Consider only real positive layer boundaries, never snap away a whole
        // short object. Fixed capacity bounds both the search and output.
        let mut best: Option<(f64, i64)> = None;
        for i in 1..=request.count {
            budget.charge(0, 1)?;
            let tick = q.tick(boundary(i))?;
            let delta = (q.mm(tick) - source_top_mm).abs();
            if delta <= accuracy.max_boundary_error_mm && best.is_none_or(|old| delta < old.0) {
                best = Some((delta, tick));
            }
            if q.mm(tick) > source_top_mm + accuracy.max_boundary_error_mm {
                break;
            }
        }
        if let Some((_, tick)) = best {
            if tick != source_tick {
                action = FinalLayerAction::SnappedToBoundary;
            }
            target = tick;
        }
    }
    if target > q.tick(boundary(request.count))? {
        return Err(error(
            "slab_extent",
            "Profile first/regular heights and declared count do not cover the source.",
        ));
    }
    if (q.mm(target) - source_top_mm).abs() > accuracy.max_boundary_error_mm {
        return Err(error(
            "numeric_uncertainty",
            "Final top movement exceeds the declared accuracy.",
        ));
    }
    let min_ticks = height_tick_bound(policy.minimum_height_mm, true, accuracy)?;
    let max_ticks = height_tick_bound(policy.maximum_height_mm, false, accuracy)?;
    if min_ticks < 2 || max_ticks < min_ticks {
        return Err(error(
            "layer_profile",
            "Profile heights are unresolved at the requested quantum.",
        ));
    }
    let mut slabs: Vec<LayerSlab> = Vec::new();
    for index in 0..request.count {
        let bottom = q.tick(boundary(index))?;
        if bottom >= target {
            break;
        }
        let nominal_top = q.tick(boundary(index + 1))?;
        let top = target.min(nominal_top);
        let height = top - bottom;
        let final_layer = top == target;
        let remainder = top < nominal_top;
        if height < min_ticks {
            if !final_layer {
                return Err(error(
                    "layer_profile",
                    "Quantized ordinary height is below profile minimum.",
                ));
            }
            match policy.references.thin_final_layer {
                ThinFinalLayer::MergePrevious if !slabs.is_empty() => {
                    let previous = slabs.last_mut().unwrap();
                    if top - previous.bottom > max_ticks {
                        return Err(error(
                            "thin_final_layer",
                            "Merging remainder would exceed the bound profile maximum height.",
                        ));
                    }
                    previous.top = top;
                    previous.section = previous.bottom + (top - previous.bottom) / 2;
                    previous.requested_top_mm = q.mm(top);
                    previous.final_sliver = true;
                    previous.source_top_mm = Some(source_top_mm);
                    previous.top_quantization_delta_mm = q.mm(top) - source_top_mm;
                    action = FinalLayerAction::MergedPrevious;
                    break;
                }
                _ => {
                    return Err(error(
                        "thin_final_layer",
                        "Final stratum is below the bound profile minimum; no printable nanometre layer is returned.",
                    ));
                }
            }
        }
        if height > max_ticks {
            return Err(error(
                "layer_profile",
                "Layer thickness exceeds the bound profile maximum.",
            ));
        }
        if final_layer && remainder && action != FinalLayerAction::SnappedToBoundary {
            action = FinalLayerAction::RetainedRemainder;
        }
        budget.charge(256, 1)?;
        slabs.push(LayerSlab {
            index,
            bottom,
            section: bottom + height / 2,
            top,
            requested_bottom_mm: boundary(index),
            requested_top_mm: if final_layer {
                q.mm(top)
            } else {
                boundary(index + 1)
            },
            final_sliver: remainder,
            source_top_mm: final_layer.then_some(source_top_mm),
            top_quantization_delta_mm: if final_layer {
                q.mm(top) - source_top_mm
            } else {
                q.mm(top) - boundary(index + 1)
            },
        });
    }
    if slabs.is_empty() {
        return Err(error(
            "thin_final_layer",
            "Source extent collapses under the bound layer policy.",
        ));
    }
    Ok(ProfiledSlabs {
        slabs,
        policy: policy.clone(),
        final_action: action,
        source_top_mm,
        final_top_delta_mm: q.mm(target) - source_top_mm,
    })
}

// The same directed bounds apply to original profile layers and explicit
// source-derived contact subdivisions; no second height tolerance.
pub(super) fn height_tick_bound(mm: f64, minimum: bool, accuracy: &AccuracyPolicy) -> Result<i64> {
    let q = Quantizer::new(accuracy)?;
    q.tick(mm)?; // establish finite checked integer range before casting
    let scaled = mm / accuracy.quantum_mm;
    let nearest = scaled.round_ties_even();
    // Only arithmetic uncertainty at an exact tick is reconciled here; this
    // is not the geometric classification epsilon prohibited for meshes.
    let value = if (scaled - nearest).abs() <= scaled.abs() * 4. * f64::EPSILON {
        nearest
    } else if minimum {
        scaled.ceil()
    } else {
        scaled.floor()
    };
    Ok(value as i64)
}
