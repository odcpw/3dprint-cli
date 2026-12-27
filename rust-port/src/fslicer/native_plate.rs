//! Explicit instances of complete independently frozen finished targets.
//! No merged source/target, implicit packing, or assembly/physical qualification.
pub mod io;
mod orientation;
pub use orientation::{
    OrientationAlternative, OrientationCost, OrientationFailure, OrientationReport, OrientationState,
    OrientationStop, evaluate_orientations,
};

use crate::{
    deposition as d, evidence, manufacturing as m, native_placement as place, native_slice as n,
    planar as p,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlateSource {
    pub frozen: m::FrozenPlan,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssemblyFrame {
    pub axes: [[i8; 3]; 3],
    pub origin_mm: [f64; 3],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AssemblyBinding {
    Independent,
    Declared {
        assembly_id: String,
        source_plate_to_assembly: AssemblyFrame,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlateInstance {
    pub id: String,
    pub source_sha256: String,
    pub placement: place::PlacementDomain,
    pub choice_index: usize,
    pub assembly: AssemblyBinding,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlateRequest {
    pub sources: BTreeMap<String, PlateSource>,
    pub instances: Vec<PlateInstance>,
    pub accuracy: p::AccuracyPolicy,
    pub resources: m::ResourceBudget,
    pub machine_fixed_protected_surface_ids: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceBinding {
    id: String,
    source_sha256: String,
    target_sha256: String,
    placed_candidate_sha256: String,
    placed: m::FrozenPlan,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenPlate {
    schema: String,
    implementation_sha256: String,
    request: PlateRequest,
    request_sha256: String,
    instances: Vec<InstanceBinding>,
    candidate_sha256: String,
}
fn error(message: impl Into<String>) -> p::PlanarError {
    p::error("plate_binding", message)
}
fn convert(e: n::NativeFailure) -> p::PlanarError {
    p::error(&e.code, e.message)
}
/// Crate version identity of the plate route; no source text is hashed.
fn implementation() -> String {
    evidence::implementation_identity("native_plate")
}
impl FrozenPlate {
    pub fn request(&self) -> &PlateRequest {
        &self.request
    }
    pub fn request_sha256(&self) -> &str {
        &self.request_sha256
    }
    pub fn candidate_sha256(&self) -> &str {
        &self.candidate_sha256
    }
    pub fn finished_target(&self, id: &str) -> n::Result<&m::FinishedTarget> {
        let i = self.instance(id)?;
        self.request
            .sources
            .get(&i.source_sha256)
            .map(|s| &s.frozen.request().declaration().finished_target)
            .ok_or_else(|| error("Instance has no original source target").into())
    }
    pub fn target_sha256(&self, id: &str) -> n::Result<&str> {
        self.instances
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.target_sha256.as_str())
            .ok_or_else(|| error("Unknown finished instance").into())
    }
    pub(crate) fn instance(&self, id: &str) -> p::Result<&PlateInstance> {
        self.request
            .instances
            .iter()
            .find(|i| i.id == id)
            .ok_or_else(|| error("Unknown plate instance"))
    }
    pub(crate) fn placed(&self, id: &str) -> p::Result<&m::FrozenPlan> {
        self.instances
            .iter()
            .find(|i| i.id == id)
            .map(|i| &i.placed)
            .ok_or_else(|| error("Missing placed instance source"))
    }
    pub(crate) fn profiles(&self) -> Result<d::NativeProfiles<'_>, d::DepositionFailure> {
        common_profiles(&self.request).map_err(|e| d::source_failure(&e.code, e.message))
    }
    pub(crate) fn ordinary_scope(&self) -> p::Result<()> {
        for s in self.request.sources.values() {
            if s.frozen
                .request()
                .declaration()
                .objects
                .iter()
                .any(|o| o.role != m::ObjectRole::FinishedModel || !o.pin_contacts.is_empty())
            {
                return Err(p::error(
                    "unsupported_plate_scope",
                    "Plate contact/pin generation requires independently scoped replay; original single-source route remains available",
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn check_policy(&self, policy: &n::NativePolicy) -> n::Result<()> {
        if self.request.accuracy != policy.accuracy {
            return Err(error("Plate numeric policy changed").into());
        }
        for i in &self.request.instances {
            place::check_policy(&i.placement, &i.placement.allowed[i.choice_index], policy)?;
        }
        Ok(())
    }
}
fn common_profiles(request: &PlateRequest) -> p::Result<d::NativeProfiles<'_>> {
    let first = request
        .sources
        .values()
        .next()
        .ok_or_else(|| error("Empty plate source catalog"))?
        .frozen
        .request()
        .declaration();
    for s in request.sources.values() {
        let r = s.frozen.request().declaration();
        if r.machine != first.machine
            || r.material != first.material
            || r.process != first.process
            || r.layer_policy != first.layer_policy
        {
            return Err(p::error(
                "unsupported_plate_scope",
                "Every plate member must bind identical machine/material/process profiles and layer references",
            ));
        }
    }
    Ok(d::NativeProfiles {
        machine: &first.machine,
        material: &first.material,
        process: &first.process,
        layer_policy: first.layer_policy.as_ref(),
    })
}
fn validate_request(request: &PlateRequest, b: &mut p::WorkBudget) -> p::Result<()> {
    b.checkpoint()?;
    p::Quantizer::new(&request.accuracy)?;
    if request.instances.is_empty() || request.sources.is_empty() {
        return Err(error("Plate sources/instances must be nonempty"));
    }
    let r = &request.resources;
    let q = p::Quantizer::new(&request.accuracy)?;
    if r.memory_bytes == 0
        || r.wall_time_seconds == 0
        || r.max_input_bytes == 0
        || r.max_candidates == 0
    {
        return Err(error("Plate budget must be positive"));
    }
    if request.instances.windows(2).any(|w| w[0].id >= w[1].id) {
        return Err(error(
            "Plate instances must use their canonical unique ID order",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut used = BTreeSet::new();
    b.metadata(&request.instances)?;
    for i in &request.instances {
        b.charge(0, 1)?;
        if i.id.trim().is_empty()
            || !ids.insert(&i.id)
            || !request.sources.contains_key(&i.source_sha256)
            || i.placement.accuracy != request.accuracy
        {
            return Err(error("Duplicate/dangling instance or changed accuracy"));
        }
        used.insert(&i.source_sha256);
        if i.placement.machine_fixed_protected_surface_ids
            != request.machine_fixed_protected_surface_ids
        {
            return Err(error(
                "Instance machine-fixed protection declarations disagree",
            ));
        }
        let source = request.sources[&i.source_sha256]
            .frozen
            .request()
            .declaration();
        if source
            .objects
            .iter()
            .any(|o| o.role != m::ObjectRole::FinishedModel || !o.pin_contacts.is_empty())
        {
            return Err(p::error(
                "unsupported_plate_scope",
                format!(
                    "Instance {} has pins or contacts requiring scoped replay",
                    i.id
                ),
            ));
        }
        if let AssemblyBinding::Declared {
            assembly_id,
            source_plate_to_assembly: a,
        } = &i.assembly
        {
            if assembly_id.trim().is_empty() || !a.origin_mm.iter().all(|x| x.is_finite()) {
                return Err(error("Invalid assembly frame"));
            }
            for value in a.origin_mm {
                if q.mm(q.tick(value)?) != value {
                    return Err(error("Assembly origin is off the unchanged tick grid"));
                }
            }
            for row in 0..3 {
                if (0..3).map(|k| i32::from(a.axes[row][k]).abs()).sum::<i32>() != 1
                    || (0..3).map(|k| i32::from(a.axes[k][row]).abs()).sum::<i32>() != 1
                {
                    return Err(error("Assembly axes must be a signed permutation"));
                }
            }
            let x = a.axes.map(|r| r.map(i32::from));
            let det = x[0][0] * (x[1][1] * x[2][2] - x[1][2] * x[2][1])
                - x[0][1] * (x[1][0] * x[2][2] - x[1][2] * x[2][0])
                + x[0][2] * (x[1][0] * x[2][1] - x[1][1] * x[2][0]);
            if det != 1 {
                return Err(error("Assembly reflection is unsupported"));
            }
        }
    }
    if used.len() != request.sources.len() {
        return Err(error("Unused source catalog entry"));
    }
    for (key, s) in &request.sources {
        if m::canonical_hash_bounded(&s.frozen, b)? != *key {
            return Err(error("Catalog key differs from original source identity"));
        }
    }
    common_profiles(request)?;
    Ok(())
}
fn derive(request: &PlateRequest, b: &mut p::WorkBudget) -> p::Result<Vec<InstanceBinding>> {
    validate_request(request, b)?;
    b.charge(
        (request.instances.len() as u64)
            .checked_mul(
                (std::mem::size_of::<InstanceBinding>() + std::mem::size_of::<p::SectionedPlan>())
                    as u64,
            )
            .ok_or_else(|| p::error("resource_budget", "Plate instance allocation overflow"))?,
        0,
    )?;
    let mut result = Vec::with_capacity(request.instances.len());
    let mut scenes = Vec::with_capacity(request.instances.len());
    let mut common = Vec::<p::LayerSlab>::new();
    for i in &request.instances {
        b.checkpoint()?;
        let (binding, slabs, sections) = b.temporary(|b| {
            let s = &request.sources[&i.source_sha256];
            let placed = place::derive_placement(
                s.frozen.workspace(),
                &s.frozen,
                &i.placement,
                i.choice_index,
                b,
            )
            .map_err(convert)?
            .into_frozen();
            let sections = p::section_plan_with_policy(
                &placed,
                &request.accuracy,
                p::SectionPolicy::DeclaredPinContacts,
                b,
            )?;
            b.metadata(&sections.slabs)?;
            let slabs = sections.slabs.clone();
            let binding = InstanceBinding {
                id: i.id.clone(),
                source_sha256: i.source_sha256.clone(),
                target_sha256: s.frozen.plan().target_sha256().into(),
                placed_candidate_sha256: placed.candidate_sha256().into(),
                placed,
            };
            let retained = place::retained(&(&binding, &slabs, &sections), b)?;
            b.charge(retained, 0)?;
            Ok(((binding, slabs, sections), retained))
        })?;
        if common.iter().zip(&slabs).any(|(a, z)| {
            // source_top belongs to each distinct finished source, so a shorter
            // complete prefix legitimately records its own final top here.
            a.index != z.index
                || a.bottom != z.bottom
                || a.section != z.section
                || a.top != z.top
                || a.requested_bottom_mm != z.requested_bottom_mm
                || a.requested_top_mm != z.requested_top_mm
                || a.final_sliver != z.final_sliver
                || a.top_quantization_delta_mm != z.top_quantization_delta_mm
        }) {
            return Err(p::error(
                "unsupported_plate_scope",
                "Complete instance layer boundaries are not exact prefixes",
            ));
        }
        if slabs.len() > common.len() {
            common = slabs;
        }
        for previous in &scenes {
            sections_disjoint(previous, &sections, b)?;
        }
        scenes.push(sections);
        result.push(binding);
    }
    result.sort_by(|a, z| a.id.cmp(&z.id));
    Ok(result)
}
pub fn freeze_plate(
    mut request: PlateRequest,
    budget: &mut p::WorkBudget,
) -> n::Result<FrozenPlate> {
    let limit = request.resources.max_input_bytes;
    Ok(m::validation_reads::with_budget(limit, budget, |b| {
        b.temporary(|b| {
            b.metadata(&request)?;
            // Canonical explicit order with admitted comparison work and no
            // temporary sort allocation. Duplicate IDs still refuse below.
            let count = request.instances.len() as u64;
            let width = request
                .instances
                .iter()
                .map(|i| i.id.len() as u64)
                .max()
                .unwrap_or(0);
            b.charge(
                0,
                count
                    .checked_mul(u64::from(count.max(1).ilog2()) + 1)
                    .and_then(|n| n.checked_mul(width + 1))
                    .and_then(|n| n.checked_mul(4))
                    .ok_or_else(|| p::error("resource_budget", "Plate ordering work overflow"))?,
            )?;
            request.instances.sort_unstable_by(|a, z| a.id.cmp(&z.id));
            let instances = derive(&request, b)?;
            let request_sha256 = m::canonical_hash_bounded(&request, b)?;
            let mut plate = FrozenPlate {
                schema: "3dp/native-plate/1".into(),
                implementation_sha256: implementation(),
                request,
                request_sha256,
                instances,
                candidate_sha256: String::new(),
            };
            plate.candidate_sha256 = m::canonical_hash_bounded(&plate, b)?;
            let retained = place::retained(&plate, b)?;
            b.charge(retained, 0)?;
            Ok((plate, retained))
        })
    })?)
}
pub fn verify_plate(plate: &FrozenPlate, budget: &mut p::WorkBudget) -> n::Result<()> {
    Ok(m::validation_reads::with_budget(
        plate.request.resources.max_input_bytes,
        budget,
        |b| {
            b.temporary(|b| {
                b.metadata(plate)?;
                if plate.schema != "3dp/native-plate/1"
                    || plate.implementation_sha256 != implementation()
                    || m::canonical_hash_bounded(&plate.request, b)? != plate.request_sha256
                    || derive(&plate.request, b)? != plate.instances
                {
                    return Err(error("Plate source/placement/target binding changed"));
                }
                let mut expected = plate.clone();
                expected.candidate_sha256.clear();
                if m::canonical_hash_bounded(&expected, b)? != plate.candidate_sha256 {
                    return Err(p::error("stale_hash", "Plate candidate changed"));
                }
                Ok(((), 0))
            })
        },
    )?)
}
/// Injective, bounded by the same actual ID/document budgets as its consumers.
/// This spelling identifies a pair; independent source replay supplies authority.
pub(crate) fn scoped(instance: &str, local: &str) -> String {
    format!("{}:{}/{}", instance.len(), instance, local)
}

fn sections_disjoint(
    a: &p::SectionedPlan,
    z: &p::SectionedPlan,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    for x in a.objects.iter().flatten() {
        for y in z.objects.iter().flatten() {
            b.charge(0, 1)?;
            if x.slab.bottom.max(y.slab.bottom) <= x.slab.top.min(y.slab.top)
                && closed_intersects(&x.polygons, &y.polygons, b)?
            {
                return Err(p::error(
                    "plate_intersection",
                    format!(
                        "Independent source groups touch or overlap at layers {} and {}",
                        x.slab.index, y.slab.index
                    ),
                ));
            }
        }
    }
    Ok(())
}
fn closed_intersects(
    a: &p::PolygonSet,
    z: &p::PolygonSet,
    b: &mut p::WorkBudget,
) -> p::Result<bool> {
    let cross = |a: p::Point, z: p::Point, c: p::Point| {
        (z.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
            - (z.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
    };
    let on = |a: p::Point, z: p::Point, c: p::Point| {
        cross(a, z, c) == 0
            && (a.x.min(z.x)..=a.x.max(z.x)).contains(&c.x)
            && (a.y.min(z.y)..=a.y.max(z.y)).contains(&c.y)
    };
    for ar in a.rings() {
        for zr in z.rings() {
            for (&x, &y) in ar.points.iter().zip(ar.points.iter().cycle().skip(1)) {
                for (&u, &v) in zr.points.iter().zip(zr.points.iter().cycle().skip(1)) {
                    b.charge(0, 1)?;
                    let (aa, az, za, zz) = (
                        cross(x, y, u),
                        cross(x, y, v),
                        cross(u, v, x),
                        cross(u, v, y),
                    );
                    if on(x, y, u)
                        || on(x, y, v)
                        || on(u, v, x)
                        || on(u, v, y)
                        || (aa != 0
                            && az != 0
                            && za != 0
                            && zz != 0
                            && aa.signum() != az.signum()
                            && za.signum() != zz.signum())
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    let na = a.rings().map(|r| r.points.len() as u64).sum::<u64>();
    let nz = z.rings().map(|r| r.points.len() as u64).sum::<u64>();
    b.charge(0, na.saturating_mul(nz).saturating_mul(2))?;
    Ok(a.regions
        .iter()
        .any(|r| r.outer.points.first().is_some_and(|v| z.contains_point(*v)))
        || z.regions
            .iter()
            .any(|r| r.outer.points.first().is_some_and(|v| a.contains_point(*v))))
}
pub use crate::native_slice::compose_plate;
