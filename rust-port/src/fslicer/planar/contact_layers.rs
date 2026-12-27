//! Source-derived contact planes refine a bound profile schedule. This proves
//! layer alignment only: actual bead coverage, contact process and support are
//! still independently checked by FS06/FS03.
use super::{
    AccuracyPolicy, LayerSlab, Quantizer, ResolvedLayerPolicy, Result, SurfaceMesh, WorkBudget,
    error,
};
use crate::manufacturing::{self as m, Feature, FeatureMapping, FrozenPlan, ObjectRole, Selector};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionPolicy {
    #[default]
    Profile,
    /// Refine the original schedule at source-derived pin tops and the exact
    /// declared gaps above them. No user-supplied replacement planes.
    DeclaredPinContacts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactPlaneProof {
    pub pin_object_id: String,
    pub model_object_id: String,
    pub pin_geometry: m::Geometry,
    pub model_geometry: m::Geometry,
    pub pin_feature: Feature,
    pub model_feature: Feature,
    pub contact: m::PinContact,
    pub pin_faces: Vec<u64>,
    pub model_faces: Vec<u64>,
    pub pin_top_mm: f64,
    pub model_bottom_mm: f64,
    pub pin_top_tick: i64,
    pub gap_ticks: i64,
    pub model_bottom_tick: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactLayerRecipe {
    pub base_slabs_sha256: String,
    pub derived_slabs_sha256: String,
    /// FixedSlabs.count continues to bound the original profile schedule and
    /// its source extent. This explicit policy permits at most two additional
    /// source planes per declared contact, under the original WorkBudget.
    pub base_count: u32,
    pub derived_count: u32,
    pub inserted_planes: Vec<i64>,
    pub contacts: Vec<ContactPlaneProof>,
}

fn digest<T: Serialize>(v: &T, b: &mut WorkBudget) -> Result<String> {
    b.temporary(|b| {
        b.canonical_json_scratch(v)?;
        let hash = m::canonical_hash(v).map_err(|e| error("identity", e.message))?;
        let bytes = hash.capacity() as u64;
        Ok((hash, bytes))
    })
}

fn orientation(a: [f64; 3], c: [f64; 3], d: [f64; 3]) -> Result<f64> {
    let xy = |p: [f64; 3]| robust::Coord { x: p[0], y: p[1] };
    let sign = robust::orient2d(xy(a), xy(c), xy(d));
    if !sign.is_finite() {
        return Err(error("contact_plane", "Nonfinite source-face predicate."));
    }
    Ok(sign)
}

/// Exact separating axes for a horizontal triangle and a plate-axis box.
/// Positive area overlap is required, not merely overlapping bounding boxes.
fn intersects(t: [[f64; 3]; 3], min: [f64; 3], max: [f64; 3]) -> Result<bool> {
    if t[0][2] < min[2] || t[0][2] > max[2] {
        return Ok(false);
    }
    for axis in 0..2 {
        let lo = t.iter().map(|p| p[axis]).fold(f64::INFINITY, f64::min);
        let hi = t.iter().map(|p| p[axis]).fold(f64::NEG_INFINITY, f64::max);
        if lo >= max[axis] || hi <= min[axis] {
            return Ok(false);
        }
    }
    let corners = [
        [min[0], min[1], t[0][2]],
        [max[0], min[1], t[0][2]],
        [max[0], max[1], t[0][2]],
        [min[0], max[1], t[0][2]],
    ];
    let positive = orientation(t[0], t[1], t[2])? > 0.;
    for i in 0..3 {
        let mut inside = false;
        for corner in corners {
            let sign = orientation(t[i], t[(i + 1) % 3], corner)?;
            inside |= if positive { sign > 0. } else { sign < 0. };
        }
        if !inside {
            return Ok(false);
        }
    }
    Ok(true)
}

fn bounds(plan: &FrozenPlan, feature: &Feature) -> Result<([f64; 3], [f64; 3])> {
    let mapped = plan
        .request()
        .mapped_bounds()
        .iter()
        .find(|b| b.feature_id == feature.id)
        .ok_or_else(|| {
            error(
                "contact_plane_selector",
                "Missing FS01 transformed contact bounds.",
            )
        })?;
    let min = std::array::from_fn(|a| {
        mapped
            .plate_corners_mm
            .iter()
            .map(|p| p[a])
            .fold(f64::INFINITY, f64::min)
    });
    let max = std::array::from_fn(|a| {
        mapped
            .plate_corners_mm
            .iter()
            .map(|p| p[a])
            .fold(f64::NEG_INFINITY, f64::max)
    });
    let mut keys = 0u16;
    for p in mapped.plate_corners_mm {
        let mut key = 0;
        for a in 0..3 {
            if p[a] == max[a] {
                key |= 1 << a;
            } else if p[a] != min[a] {
                return Err(error(
                    "contact_plane_selector",
                    format!(
                        "Contact feature {} is rotated/sheared; its AABB is not its selector.",
                        feature.id
                    ),
                ));
            }
        }
        keys |= 1 << key;
    }
    if keys != 255 || (0..3).any(|a| min[a] >= max[a]) {
        return Err(error(
            "contact_plane_selector",
            "Contact feature box must have positive extent.",
        ));
    }
    Ok((min, max))
}

/// A bound feature identifies one horizontal outward plane. A spatial selector
/// is intersected with actual triangles; its own upper/lower Z is never used as
/// a surface. Arbitrary/sloped/ambiguous contact faces remain explicit failures.
fn plane(
    plan: &FrozenPlan,
    mesh: &SurfaceMesh,
    feature: &Feature,
    upward: bool,
    b: &mut WorkBudget,
) -> Result<(f64, Vec<u64>)> {
    let selector = match &feature.mapping {
        FeatureMapping::Direct { geometry, selector }
            if feature.object_id == mesh.object.id && geometry == &mesh.object.geometry =>
        {
            selector
        }
        _ => {
            return Err(error(
                "contact_plane_source",
                "Contact feature does not bind the exact mesh/frame.",
            ));
        }
    };
    let box_bounds = match selector {
        Selector::Bounds { .. } => Some(bounds(plan, feature)?),
        Selector::Faces { .. } => None,
        _ => {
            return Err(error(
                "contact_plane_selector",
                "Contact plane needs bound faces or a plate-axis box.",
            ));
        }
    };
    // Reserve the complete possible face list before any push, without token-
    // sized reallocations. Input meshes already bound this count.
    b.charge(mesh.faces.len() as u64 * 8, 1)?;
    let mut faces = Vec::new();
    faces
        .try_reserve_exact(mesh.faces.len())
        .map_err(|_| error("resource_budget", "Contact face allocation failed."))?;
    let mut z = None;
    for (index, face) in mesh.faces.iter().enumerate() {
        b.charge(0, 1)?;
        if let Selector::Faces { indices } = selector {
            b.charge(0, indices.len() as u64)?;
            if !indices.contains(&(index as u64)) {
                continue;
            }
        }
        let triangle = face.map(|v| mesh.vertices[v]);
        if triangle[0][2] != triangle[1][2] || triangle[0][2] != triangle[2][2] {
            continue;
        }
        let sign = orientation(triangle[0], triangle[1], triangle[2])?;
        if (upward && sign <= 0.) || (!upward && sign >= 0.) {
            continue;
        }
        if let Some((min, max)) = box_bounds {
            if !intersects(triangle, min, max)? {
                continue;
            }
        }
        let here = triangle[0][2];
        if z.is_some_and(|old| old != here) {
            return Err(error(
                "contact_plane_ambiguous",
                format!(
                    "Feature {} intersects multiple horizontal contact planes.",
                    feature.id
                ),
            ));
        }
        z = Some(here);
        faces.push(index as u64);
    }
    z.map(|z| (z, faces)).ok_or_else(|| {
        error(
            "contact_plane_missing",
            format!(
                "Feature {} contains no actual {} horizontal surface.",
                feature.id,
                if upward { "upward" } else { "downward" }
            ),
        )
    })
}

fn exact_tick(q: &Quantizer, mm: f64) -> Result<i64> {
    let tick = q.tick(mm)?;
    if q.mm(tick) != mm {
        return Err(error(
            "contact_plane_grid",
            "Exact declared gap/source contact plane is not representable on the unchanged grid.",
        ));
    }
    Ok(tick)
}

pub(super) fn refine(
    plan: &FrozenPlan,
    meshes: &[SurfaceMesh],
    base: Vec<LayerSlab>,
    profile: Option<&ResolvedLayerPolicy>,
    accuracy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> Result<(Vec<LayerSlab>, Option<ContactLayerRecipe>)> {
    let count = meshes.iter().try_fold(0usize, |n, mesh| {
        n.checked_add(mesh.object.pin_contacts.len())
            .ok_or_else(|| error("resource_budget", "Contact count overflow."))
    })?;
    if count == 0 {
        return Ok((base, None));
    }
    let profile = profile.ok_or_else(|| {
        error(
            "contact_layer_profile",
            "Contact subdivision requires captured first/minimum/maximum layer heights.",
        )
    })?;
    let q = Quantizer::new(accuracy)?;
    let mut contacts = Vec::new();
    let mut planes = Vec::new();
    b.charge(
        (count as u64)
            .checked_mul(2048)
            .ok_or_else(|| error("resource_budget", "Contact count overflow."))?,
        1,
    )?;
    contacts
        .try_reserve_exact(count)
        .map_err(|_| error("resource_budget", "Contact allocation failed."))?;
    planes
        .try_reserve_exact(
            count
                .checked_mul(2)
                .ok_or_else(|| error("resource_budget", "Contact count overflow."))?,
        )
        .map_err(|_| error("resource_budget", "Contact plane allocation failed."))?;
    for pin in meshes {
        for contact in &pin.object.pin_contacts {
            b.charge(
                0,
                (plan.request().declaration().features.len() as u64)
                    .saturating_mul(2)
                    .saturating_add(meshes.len() as u64),
            )?;
            if pin.object.role != ObjectRole::SacrificialPin {
                return Err(error(
                    "contact_plane_role",
                    "Declared pin contact is not owned by a sacrificial pin.",
                ));
            }
            let feature = |id: &str| {
                plan.request()
                    .declaration()
                    .features
                    .iter()
                    .find(|f| f.id == id)
                    .ok_or_else(|| error("contact_plane_source", format!("Missing feature {id}.")))
            };
            let pin_feature = feature(&contact.pin_feature)?;
            let model_feature = feature(&contact.model_feature)?;
            let model = meshes
                .iter()
                .find(|m| {
                    m.object.id == model_feature.object_id
                        && m.object.role == ObjectRole::FinishedModel
                })
                .ok_or_else(|| {
                    error(
                        "contact_plane_role",
                        "Contact model feature has no finished-model source.",
                    )
                })?;
            b.metadata(&(
                &pin.object,
                &model.object,
                pin_feature,
                model_feature,
                contact,
            ))?;
            let (pin_z, pin_faces) = plane(plan, pin, pin_feature, true, b)?;
            let (model_z, model_faces) = plane(plan, model, model_feature, false, b)?;
            let pin_tick = exact_tick(&q, pin_z)?;
            let model_tick = exact_tick(&q, model_z)?;
            let gap = exact_tick(&q, contact.gap_mm)?;
            if gap < 0 || pin_tick.checked_add(gap) != Some(model_tick) {
                return Err(error(
                    "contact_plane_gap",
                    format!(
                        "{} actual top {pin_z} + declared gap {} does not equal {} actual bottom {model_z}.",
                        pin_feature.id, contact.gap_mm, model_feature.id
                    ),
                ));
            }
            planes.extend([pin_tick, model_tick]);
            contacts.push(ContactPlaneProof {
                pin_object_id: pin.object.id.clone(),
                model_object_id: model.object.id.clone(),
                pin_geometry: pin.object.geometry.clone(),
                model_geometry: model.object.geometry.clone(),
                pin_feature: pin_feature.clone(),
                model_feature: model_feature.clone(),
                contact: contact.clone(),
                pin_faces,
                model_faces,
                pin_top_mm: pin_z,
                model_bottom_mm: model_z,
                pin_top_tick: pin_tick,
                gap_ticks: gap,
                model_bottom_tick: model_tick,
            });
        }
    }
    planes.sort_unstable();
    planes.dedup();
    let base_hash = digest(&base, b)?;
    let base_count =
        u32::try_from(base.len()).map_err(|_| error("resource_budget", "Layer count overflow."))?;
    let slabs = split(&base, &planes, profile, accuracy, b)?;
    b.charge(0, (planes.len() as u64).saturating_mul(base.len() as u64))?;
    let mut inserted_planes = planes;
    inserted_planes.retain(|p| !base.iter().any(|s| s.bottom == *p || s.top == *p));
    let recipe = ContactLayerRecipe {
        base_slabs_sha256: base_hash,
        derived_slabs_sha256: digest(&slabs, b)?,
        base_count,
        derived_count: u32::try_from(slabs.len())
            .map_err(|_| error("resource_budget", "Layer count overflow."))?,
        inserted_planes,
        contacts,
    };
    Ok((slabs, Some(recipe)))
}

fn split(
    base: &[LayerSlab],
    planes: &[i64],
    profile: &ResolvedLayerPolicy,
    accuracy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> Result<Vec<LayerSlab>> {
    let first = base
        .first()
        .ok_or_else(|| error("contact_layer_extent", "Empty original schedule."))?;
    let last = base.last().unwrap();
    if planes.iter().any(|p| *p <= first.bottom || *p >= last.top) {
        return Err(error(
            "contact_layer_extent",
            "Contact plane must be inside the bound printed extent.",
        ));
    }
    if planes.iter().any(|p| *p < first.top) {
        return Err(error(
            "contact_first_layer",
            "Contact refinement cannot change the captured first layer.",
        ));
    }
    let q = Quantizer::new(accuracy)?;
    let min = super::layers::height_tick_bound(profile.minimum_height_mm, true, accuracy)?;
    let max = super::layers::height_tick_bound(profile.maximum_height_mm, false, accuracy)?;
    let capacity = base
        .len()
        .checked_add(planes.len())
        .ok_or_else(|| error("resource_budget", "Layer count overflow."))?;
    b.charge(capacity as u64 * 256, capacity as u64)?;
    b.charge(0, (planes.len() as u64).saturating_mul(base.len() as u64))?;
    let mut slabs = Vec::new();
    slabs
        .try_reserve_exact(capacity)
        .map_err(|_| error("resource_budget", "Contact slab allocation failed."))?;
    for original in base {
        let mut bottom = original.bottom;
        for top in planes
            .iter()
            .copied()
            .filter(|p| *p > original.bottom && *p < original.top)
            .chain(std::iter::once(original.top))
        {
            b.charge(0, 1)?;
            if top - bottom < min || top - bottom > max {
                return Err(error(
                    "contact_layer_height",
                    format!(
                        "Source-derived split [{}, {}] is outside unchanged profile heights [{}, {}] mm.",
                        q.mm(bottom),
                        q.mm(top),
                        profile.minimum_height_mm,
                        profile.maximum_height_mm
                    ),
                ));
            }
            let mut slab = original.clone();
            slab.index = u32::try_from(slabs.len())
                .map_err(|_| error("resource_budget", "Layer count overflow."))?;
            if bottom != original.bottom || top != original.top {
                slab.bottom = bottom;
                slab.top = top;
                slab.section = bottom + (top - bottom) / 2;
                slab.requested_bottom_mm = q.mm(bottom);
                slab.requested_top_mm = q.mm(top);
                if top != original.top {
                    slab.final_sliver = false;
                    slab.source_top_mm = None;
                    slab.top_quantization_delta_mm = 0.;
                }
            }
            slabs.push(slab);
            bottom = top;
        }
    }
    Ok(slabs)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile() -> ResolvedLayerPolicy {
        let request: m::PlanRequest =
            serde_json::from_str(include_str!("../../manufacturing/example/request.json")).unwrap();
        let field = |pointer: &str| m::LayerValueRef {
            profile: m::LayerProfile::Process,
            pointer: pointer.into(),
        };
        ResolvedLayerPolicy {
            machine: request.machine,
            process: request.process,
            references: m::ProfileLayerPolicy {
                first_height: field("/first"),
                regular_height: field("/regular"),
                minimum_height: field("/minimum"),
                maximum_height: field("/maximum"),
                snap_within_accuracy: true,
                thin_final_layer: m::ThinFinalLayer::MergePrevious,
            },
            first_height_mm: 0.2,
            regular_height_mm: 0.16,
            minimum_height_mm: 0.08,
            maximum_height_mm: 0.28,
        }
    }
    fn budget() -> WorkBudget {
        WorkBudget::new(&m::ResourceBudget {
            memory_bytes: 1024 * 1024,
            wall_time_seconds: 10,
            max_input_bytes: 1024 * 1024,
            max_candidates: 1,
        })
        .unwrap()
    }
    fn base() -> Vec<LayerSlab> {
        [(0, 20000), (20000, 36000), (36000, 52000)]
            .into_iter()
            .enumerate()
            .map(|(index, (bottom, top))| LayerSlab {
                index: index as u32,
                bottom,
                section: bottom + (top - bottom) / 2,
                top,
                requested_bottom_mm: bottom as f64 / 100000.,
                requested_top_mm: top as f64 / 100000.,
                final_sliver: false,
                source_top_mm: (index == 2).then_some(0.52),
                top_quantization_delta_mm: 0.,
            })
            .collect()
    }
    #[test]
    fn subdivision_keeps_minimum_first_layer_and_exact_extent() {
        let base = base();
        let out = split(
            &base,
            &[28000],
            &profile(),
            &AccuracyPolicy::default(),
            &mut budget(),
        )
        .unwrap();
        assert_eq!(out.len(), 4);
        assert_eq!(out[0], base[0]);
        assert_eq!((out[1].bottom, out[1].top), (20000, 28000));
        assert_eq!((out[2].bottom, out[2].top), (28000, 36000));
        assert_eq!(out.last().unwrap().source_top_mm, Some(0.52));
        assert_eq!(out.last().unwrap().top, 52000);
        for planes in [&[27000][..], &[28000, 28001][..]] {
            assert_eq!(
                split(
                    &base,
                    planes,
                    &profile(),
                    &AccuracyPolicy::default(),
                    &mut budget()
                )
                .unwrap_err()
                .code,
                "contact_layer_height"
            );
        }
        assert_eq!(
            split(
                &base,
                &[10000],
                &profile(),
                &AccuracyPolicy::default(),
                &mut budget()
            )
            .unwrap_err()
            .code,
            "contact_first_layer"
        );
        let before = m::canonical_hash(&base).unwrap();
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            split(
                &base,
                &[28000],
                &profile(),
                &AccuracyPolicy::default(),
                &mut cancelled
            )
            .unwrap_err()
            .code,
            "cancelled"
        );
        assert_eq!(m::canonical_hash(&base).unwrap(), before);
    }
    #[test]
    fn contact_surface_witness_is_not_a_triangle_bounding_box() {
        let triangle = [[0., 0., 5.8], [2., 0., 5.8], [0., 2., 5.8]];
        assert!(intersects(triangle, [0.5, 0.5, 5.79], [1., 1., 5.81]).unwrap());
        assert!(!intersects(triangle, [1.5, 1.5, 5.79], [2.1, 2.1, 5.81]).unwrap());
        assert!(!intersects(triangle, [1., 1., 5.79], [2., 2., 5.81]).unwrap());
        assert!(!intersects(triangle, [0.5, 0.5, 5.81], [1., 1., 5.9]).unwrap());
        let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
        assert_eq!(exact_tick(&q, 0.24).unwrap(), 24000);
        assert_eq!(
            exact_tick(&q, 0.240001).unwrap_err().code,
            "contact_plane_grid"
        );
    }
}
