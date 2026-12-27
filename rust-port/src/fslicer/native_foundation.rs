//! FS06 nominal foundations from actual native bead sweeps. No mesh,
//! bounding box, donor role or radial connectivity witness supplies coverage.
//! Bed roots mean the plate Z=0 plane within the bound rectangular bed domain,
//! not qualified adhesion or swept-head clearance.
//! Contact-founded geometry still needs a distinct bound bottom-contact process;
//! this module changes neither paths nor volumes and produces no commands.
use crate::{deposition as d, evidence, manufacturing as m, planar as p};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

mod self_support;
pub use self_support::{
    CircularSeedKind, ModelRoot, ModelRootWitness, WidthDefinition, WidthOverlapWitness,
    WidthProofMethod, WidthSpanWitness,
};

const BEHAVIOR: &[u8] = include_bytes!("../../../profiles/fslicer/behavior-spec.json");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrozenPolicy {
    pub behavior_sha256: String,
    pub pointer: String,
    pub minimum_gap_mm: f64,
    pub maximum_gap_mm: f64,
    pub width_overlap_pointer: String,
    pub minimum_previous_width_overlap_fraction: f64,
    /// One uniform width definition, using same-object actual prior beads at
    /// exact top/bottom adjacency. Methods differ in sufficiency, not semantics.
    pub width_definition: WidthDefinition,
    pub accuracy: p::AccuracyPolicy,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BedDomain {
    pub profile: evidence::Artifact,
    pub printable_xy_mm: [[f64; 2]; 2],
    pub excluded_xy_mm: Vec<[[f64; 2]; 2]>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageStatus {
    Covered,
    Uncovered,
    /// Numerical resolution exhausted: never promoted to full coverage.
    UnresolvedBoundary,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageWitness {
    pub status: CoverageStatus,
    pub required_path: String,
    pub required_span: usize,
    pub point_mm: Option<[f64; 2]>,
    pub supporting_paths: Vec<String>,
    pub cells_checked: u64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PinRoot {
    BedPlane,
    PriorPinDeposition {
        coverage: CoverageWitness,
    },
    Unsupported {
        code: String,
        coverage: Option<CoverageWitness>,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinWitness {
    pub path_id: String,
    pub object_id: String,
    pub geometry_sha256: String,
    pub path_sha256: String,
    pub top_z_mm: f64,
    pub bead_bottom_z_mm: f64,
    pub root: PinRoot,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContactWitness {
    pub pin_path: String,
    pub pin_object: String,
    pub pin_feature: String,
    pub model_feature: String,
    pub declared_gap_mm: f64,
    pub nominal_gap_mm: f64,
    pub quantized_gap_mm: f64,
    pub pin_top_z_mm: f64,
    pub model_bead_bottom_z_mm: f64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FoundationClass {
    /// Nominal plate foundation within the bound bed domain; not adhesion.
    BedFounded,
    /// Bound local width proof plus a bed-rooted model ancestry. Process and
    /// physical overhang performance are not qualified by this geometric class.
    SelfSupported {
        /// Local bead WIDTH eligibility only; not full footprint contact cover.
        overlap: WidthOverlapWitness,
    },
    /// Geometry only. FS06 must bind the distinct process/cross-section, then
    /// recheck coverage and volume. This is never an executable role assignment.
    ContactFoundedPendingProcess {
        coverage: CoverageWitness,
        contacts: Vec<ContactWitness>,
    },
    /// Actual local-width ancestry reaches a geometrically verified contact
    /// foundation, whose distinct process remains unbound. This is NOT
    /// SelfSupported, nor a process promotion; prerequisites still apply.
    PriorFoundationPendingContactProcess {
        overlap: WidthOverlapWitness,
        contact_paths: Vec<String>,
    },
    /// Source-replayed two-anchor circular geometry. Process remains distinct
    /// from ordinary and contact flow and is not command-qualified here.
    AnchoredBridgePendingProcess { witness: crate::fill::BridgeWitness },
    /// Source-replayed, fully prior-rooted bridge-owned material. This is not
    /// an anchored unsupported span and keeps physical process qualification open.
    SupportedJunctionPendingProcess {
        witness: crate::fill::SupportedJunction,
    },
    PriorFoundationPendingBridgeProcess {
        overlap: WidthOverlapWitness,
        bridge_paths: Vec<String>,
        contact_paths: Vec<String>,
    },
    Unsupported {
        code: String,
        coverage: Option<CoverageWitness>,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapOrderProvenance {
    /// Reachable through caller intent dependencies, directly or transitively.
    CallerPredecessor,
    /// Reachable only after adding derived root/contact prerequisites.
    DerivedPredecessor,
    /// Includes unordered material and explicit successors. Neither permits
    /// final planned material to occupy the claimed release gap.
    NotRequiredBeforeModel,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GapObstruction {
    pub obstructing_path: String,
    pub obstructing_object: String,
    pub obstructing_span: usize,
    pub order_provenance: GapOrderProvenance,
    pub required_span: usize,
    /// Nominal XY sweep intersection; tangencies within floating-point
    /// representation error remain conservatively obstructed.
    pub point_mm: [f64; 2],
    pub obstructing_top_z_mm: f64,
    pub obstructing_bead_bottom_z_mm: f64,
    pub model_bead_bottom_z_mm: f64,
    pub quantized_clearance_mm: f64,
    pub declared_tip_path: String,
    pub declared_tip_top_z_mm: f64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelWitness {
    pub path_id: String,
    pub object_id: String,
    pub path_sha256: String,
    pub classification: FoundationClass,
    /// Includes nonqualifying candidates; an in-range declaration is not an
    /// actual gap, and a correct gap is not footprint/rooting proof.
    pub candidate_contacts: Vec<ContactWitness>,
    /// First planned bead occupying a claimed release gap, regardless of order.
    /// Dependency ancestry is provenance, never permission to ignore material.
    pub gap_obstruction: Option<GapObstruction>,
}
/// Compact ownership retained from the same source replay that classified the
/// circular foundation. The complete report hash and verify bind this map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeRecipeOrigin {
    pub recipe_index: usize,
    pub seed_kind: CircularSeedKind,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FoundationReport {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub deposition_plan_sha256: String,
    pub manufacturing_request_sha256: String,
    pub candidate_sha256: String,
    pub policy: FrozenPolicy,
    pub bed: BedDomain,
    pub pins: Vec<PinWitness>,
    /// All model paths, including unselected prerequisites. Pending contact
    /// ancestry is explicit and remains distinct from bed-rooted eligibility.
    pub model_roots: Vec<ModelRootWitness>,
    /// Every actual path fully associated with a declared contact feature,
    /// including unselected foundations needed by selected descendants. Each
    /// rederives full footprint, rooted pin prerequisites and final air gap;
    /// failed candidates remain visible and never seed pending ancestry.
    pub contact_foundations: Vec<ModelWitness>,
    /// Source-replayed recipes; no hashes or caller classes substitute for the
    /// actual rooted predecessors and exact regenerated circular geometry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridge_foundations: Vec<crate::fill::BridgeFoundation>,
    /// Actual generated path ID -> exact recipe and row/junction kind. Empty
    /// ordinary reports keep their prior serialized representation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bridge_recipe_origins: BTreeMap<String, BridgeRecipeOrigin>,
    /// Exactly the caller-selected paths, in deterministic ID order.
    pub models: Vec<ModelWitness>,
    /// Includes existing intent edges plus derived pin-root/contact prerequisites.
    /// A derived contact edge retained after downgrade is labelled footprint-only.
    /// Only when respected by FS07 is the cited coverage previously deposited.
    pub dependencies: Vec<d::Dependency>,
    pub desired_volume_mm3: f64,
}
fn hash(value: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<String> {
    // The complete report contains every root, selected witness and dependency.
    // Hash its unchanged canonical bytes with bounded encoder storage rather
    // than materializing two complete JSON trees alongside the retained report.
    m::canonical_hash_bounded(value, b)
}
fn policy(a: &p::AccuracyPolicy, b: &mut p::WorkBudget) -> p::Result<FrozenPolicy> {
    p::Quantizer::new(a)?;
    b.temporary(|b| {
        b.charge(BEHAVIOR.len() as u64 * 128 + 4096, 1)?;
        let v: serde_json::Value = serde_json::from_slice(BEHAVIOR)
            .map_err(|e| p::error("behavior_spec", e.to_string()))?;
        let width_overlap_pointer =
            "/initial_geometric_policy/overhang_min_previous_deposited_width_overlap_fraction";
        let minimum_previous_width_overlap_fraction = v
            .pointer(width_overlap_pointer)
            .and_then(serde_json::Value::as_f64)
            .filter(|f| f.is_finite() && *f > 0. && *f <= 1.)
            .ok_or_else(|| {
                p::error(
                    "behavior_spec",
                    "Missing finite local width overlap fraction",
                )
            })?;
        let pointer = "/initial_geometric_policy/contact_gap_mm";
        let v = &v
            .pointer(pointer)
            .ok_or_else(|| p::error("behavior_spec", "Missing contact policy"))?;
        let number = |key: &str| {
            v[key]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.)
                .ok_or_else(|| p::error("behavior_spec", "Invalid frozen contact limits"))
        };
        let result = FrozenPolicy {
            behavior_sha256: evidence::digest_bytes(BEHAVIOR),
            pointer: pointer.into(),
            minimum_gap_mm: number("minimum")?,
            maximum_gap_mm: number("maximum")?,
            width_overlap_pointer: width_overlap_pointer.into(),
            minimum_previous_width_overlap_fraction,
            width_definition: WidthDefinition::EveryCentrelineCenteredDiameter,
            accuracy: a.clone(),
        };
        if v["after_quantization"] != true || result.minimum_gap_mm > result.maximum_gap_mm {
            return Err(p::error(
                "behavior_spec",
                "Frozen quantized gap policy changed structure",
            ));
        }
        Ok((result, 1024))
    })
}

/// Small exact adapter for the actual bound Q2 profile's rectangular bed and
/// exclusions. Other polygon semantics stay unsupported rather than receiving
/// an enclosing rectangle falsely described as printable material.
pub(crate) fn bed(profile: &evidence::Artifact, b: &mut p::WorkBudget) -> p::Result<BedDomain> {
    b.temporary(|b| {
        let file = crate::native_slice::resolver::open(&profile.path)
            .map_err(|e| p::error("bed_profile", e.to_string()))?;
        let size = file
            .metadata()
            .map_err(|e| p::error("bed_profile", e.to_string()))?
            .len();
        let cap = size
            .checked_add(1)
            .ok_or_else(|| p::error("resource_budget", "Bed profile size overflow"))?;
        b.input(cap)?;
        b.charge(
            cap.checked_mul(128).ok_or_else(|| {
                p::error("resource_budget", "Bed profile parse reservation overflow")
            })?,
            size,
        )?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(
                usize::try_from(cap).map_err(|_| {
                    p::error("resource_budget", "Bed profile exceeds address range")
                })?,
            )
            .map_err(|_| p::error("resource_budget", "Bed profile allocation failed"))?;
        file.take(cap)
            .read_to_end(&mut bytes)
            .map_err(|e| p::error("bed_profile", e.to_string()))?;
        if bytes.len() as u64 != size || evidence::digest_bytes(&bytes) != profile.sha256 {
            return Err(p::error(
                "source_changed",
                "Bound bed profile bytes changed",
            ));
        }
        let doc: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| p::error("bed_profile", e.to_string()))?;
        let rectangle = |points: Vec<&str>| -> p::Result<[[f64; 2]; 2]> {
            if points.len() != 4 {
                return Err(p::error(
                    "unsupported_bed_domain",
                    "Four explicit rectangular corners required",
                ));
            }
            let mut xy = [[0.; 2]; 4];
            for (i, pair) in points.iter().enumerate() {
                let (x, y) = pair.split_once('x').ok_or_else(|| {
                    p::error("unsupported_bed_domain", "Expected x-separated coordinates")
                })?;
                for (k, s) in [x, y].into_iter().enumerate() {
                    xy[i][k] =
                        s.parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite())
                            .ok_or_else(|| {
                                p::error(
                                    "unsupported_bed_domain",
                                    "Finite bed coordinates required",
                                )
                            })?;
                }
            }
            let lo = std::array::from_fn(|k| xy.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min));
            let hi =
                std::array::from_fn(|k| xy.iter().map(|p| p[k]).fold(f64::NEG_INFINITY, f64::max));
            for i in 0..4 {
                let point = xy[i];
                let next = xy[(i + 1) % 4];
                if point == next
                    || (point[0] != next[0] && point[1] != next[1])
                    || xy[..i].contains(&point)
                    || (0..2).any(|k| lo[k] >= hi[k] || (point[k] != lo[k] && point[k] != hi[k]))
                {
                    return Err(p::error(
                        "unsupported_bed_domain",
                        "Bed corners must form an actual nondegenerate axis-aligned rectangle",
                    ));
                }
            }
            Ok([lo, hi])
        };
        let array = |key: &str| {
            doc[key].as_array().ok_or_else(|| {
                p::error("unsupported_bed_domain", format!("Missing explicit {key}"))
            })
        };
        let printable = rectangle(
            array("printable_area")?
                .iter()
                .map(|v| {
                    v.as_str().ok_or_else(|| {
                        p::error("unsupported_bed_domain", "Bed corners must be strings")
                    })
                })
                .collect::<p::Result<Vec<_>>>()?,
        )?;
        let mut excluded = Vec::new();
        for v in array("bed_exclude_area")? {
            let v = v.as_str().ok_or_else(|| {
                p::error(
                    "unsupported_bed_domain",
                    "Exclusion must be an explicit polygon string",
                )
            })?;
            excluded.push(rectangle(v.split(',').collect())?);
        }
        let result = BedDomain {
            profile: profile.clone(),
            printable_xy_mm: printable,
            excluded_xy_mm: excluded,
        };
        b.metadata(&result)?;
        let retained = 1024
            + result.profile.path.as_os_str().len() as u64 * 4
            + result.excluded_xy_mm.capacity() as u64 * 32;
        Ok((result, retained))
    })
}
fn bed_contains(path: &d::NativePath, bed: &BedDomain, b: &mut p::WorkBudget) -> p::Result<bool> {
    let radius = path.bead.width_mm / 2.;
    for point in &path.points {
        b.charge(0, 1)?;
        if (0..2).any(|k| {
            point.0[k] - radius < bed.printable_xy_mm[0][k]
                || point.0[k] + radius > bed.printable_xy_mm[1][k]
        }) {
            return Ok(false);
        }
    }
    // An expanded rectangular exclusion is a conservative superset of its
    // rounded Minkowski boundary: a possible corner touch stays unsupported.
    for pair in path.points.windows(2) {
        for bounds in &bed.excluded_xy_mm {
            b.charge(0, 1)?;
            let (mut low, mut high) = (0_f64, 1_f64);
            for k in 0..2 {
                let delta = pair[1].0[k] - pair[0].0[k];
                let lo = bounds[0][k] - radius;
                let hi = bounds[1][k] + radius;
                if delta == 0. {
                    if pair[0].0[k] < lo || pair[0].0[k] > hi {
                        low = 1.;
                        high = 0.;
                    }
                } else {
                    let a = (lo - pair[0].0[k]) / delta;
                    let z = (hi - pair[0].0[k]) / delta;
                    low = low.max(a.min(z));
                    high = high.min(a.max(z));
                }
            }
            if low <= high {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[derive(Clone, Copy)]
struct Capsule<'a> {
    a: [f64; 2],
    z: [f64; 2],
    radius: f64,
    path: &'a str,
    span: usize,
}
fn distance(point: [f64; 2], c: Capsule<'_>) -> f64 {
    let v = [c.z[0] - c.a[0], c.z[1] - c.a[1]];
    let n = v[0] * v[0] + v[1] * v[1];
    let t = if n == 0. {
        0.
    } else {
        ((point[0] - c.a[0]) * v[0] + (point[1] - c.a[1]) * v[1]) / n
    }
    .clamp(0., 1.);
    (point[0] - c.a[0] - t * v[0]).hypot(point[1] - c.a[1] - t * v[1])
}
/// Construct nominal round sweeps from the actual path and optionally its exact
/// independently validated feature subspans. XY clipping boxes are never fill.
fn capsules<'a>(
    path: &'a d::NativePath,
    feature: Option<&str>,
    b: &mut p::WorkBudget,
) -> p::Result<Vec<Capsule<'a>>> {
    let mut out = Vec::new();
    for (i, pair) in path.points.windows(2).enumerate() {
        b.charge(0, path.memberships[i].len() as u64 + 1)?;
        let interval = match feature {
            None => Some((0., 1.)),
            Some(f) => path.memberships[i]
                .iter()
                .find(|m| m.feature_id == f)
                .map(|m| (m.start_fraction, m.end_fraction)),
        };
        if let Some((lo, hi)) = interval {
            b.charge(256, 1)?; // Vec growth, two points and identity borrow
            let xy = |t| std::array::from_fn(|k| pair[0].0[k] + t * (pair[1].0[k] - pair[0].0[k]));
            out.push(Capsule {
                a: xy(lo),
                z: xy(hi),
                radius: path.bead.width_mm / 2.,
                path: &path.id,
                span: i,
            });
        }
    }
    Ok(out)
}
fn complete_member(path: &d::NativePath, feature: &str) -> bool {
    path.memberships.iter().all(|s| {
        s.iter()
            .any(|m| m.feature_id == feature && m.start_fraction == 0. && m.end_fraction == 1.)
    })
}

/// Closest centreline points give an actual intersection of the two round
/// sweeps. Unlike a bounding rectangle, this admits spatially disjoint beads.
fn sweep_intersection(a: Capsule<'_>, z: Capsule<'_>) -> Option<[f64; 2]> {
    let sub = |p: [f64; 2], q: [f64; 2]| [p[0] - q[0], p[1] - q[1]];
    let cross = |p: [f64; 2], q: [f64; 2]| p[0] * q[1] - p[1] * q[0];
    let u = sub(a.z, a.a);
    let v = sub(z.z, z.a);
    let delta = sub(z.a, a.a);
    let determinant = cross(u, v);
    if determinant != 0. {
        let t = cross(delta, v) / determinant;
        let s = cross(delta, u) / determinant;
        if (0. ..=1.).contains(&t) && (0. ..=1.).contains(&s) {
            return Some([a.a[0] + t * u[0], a.a[1] + t * u[1]]);
        }
    }
    let project = |point: [f64; 2], c: Capsule<'_>| {
        let v = sub(c.z, c.a);
        let n = v[0] * v[0] + v[1] * v[1];
        let t = if n == 0. {
            0.
        } else {
            let d = sub(point, c.a);
            ((d[0] * v[0] + d[1] * v[1]) / n).clamp(0., 1.)
        };
        [c.a[0] + t * v[0], c.a[1] + t * v[1]]
    };
    let mut closest = (a.a, project(a.a, z), f64::INFINITY);
    for (p, q) in [
        (a.a, project(a.a, z)),
        (a.z, project(a.z, z)),
        (project(z.a, a), z.a),
        (project(z.z, a), z.z),
    ] {
        let distance = (p[0] - q[0]).hypot(p[1] - q[1]);
        if distance < closest.2 {
            closest = (p, q, distance);
        }
    }
    let (p, q, distance) = closest;
    let radius = a.radius + z.radius;
    let scale =
        a.a.into_iter()
            .chain(a.z)
            .chain(z.a)
            .chain(z.z)
            .map(f64::abs)
            .fold(radius.max(1.), f64::max);
    if distance > radius + 128. * f64::EPSILON * scale {
        return None;
    }
    let t = a.radius / radius;
    Some([p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1])])
}

fn predecessors<'a>(
    target: &'a str,
    edges: &'a [d::Dependency],
    b: &mut p::WorkBudget,
) -> p::Result<BTreeSet<&'a str>> {
    b.charge(256, 1)?;
    let mut prior = BTreeSet::<&str>::new();
    let mut pending = vec![target];
    while let Some(after) = pending.pop() {
        for edge in edges {
            b.charge(0, 1)?;
            if edge.after == after && !prior.contains(edge.before.as_str()) {
                b.charge(256, 1)?;
                prior.insert(&edge.before);
                pending.push(&edge.before);
            }
        }
    }
    Ok(prior)
}

fn gap_obstruction(
    plan: &d::DepositionPlan,
    model: &d::NativePath,
    contacts: &[ContactWitness],
    edges: &[d::Dependency],
    q: &p::Quantizer,
    b: &mut p::WorkBudget,
) -> p::Result<Option<GapObstruction>> {
    b.temporary(|b| {
        // Record ancestry from caller and augmented intent, but examine every
        // planned bead. A missing edge cannot certify empty final geometry.
        let caller_prior = predecessors(&model.id, &plan.dependencies, b)?;
        let augmented_prior = predecessors(&model.id, edges, b)?;
        let bottom = q.tick(model.stratum.top_z_mm)? - q.tick(model.bead.height_mm)?;
        let required = capsules(model, None, b)?;
        for path in plan.paths.values() {
            b.charge(0, contacts.len() as u64 + 1)?;
            let top = q.tick(path.stratum.top_z_mm)?;
            let bead_bottom = top - q.tick(path.bead.height_mm)?;
            if bead_bottom >= bottom {
                continue;
            }
            // A reported lower tip may not certify air already occupied by
            // higher planned material. No partial-area contact-plane reassignment
            // is inferred when several declared tips have different heights.
            let mut buried_tip = None;
            for contact in contacts {
                if top > q.tick(contact.pin_top_z_mm)? {
                    buried_tip = Some(contact);
                    break;
                }
            }
            let Some(tip) = buried_tip else {
                continue;
            };
            for actual in capsules(path, None, b)? {
                for &need in &required {
                    b.charge(0, 1)?;
                    if let Some(point_mm) = sweep_intersection(need, actual) {
                        b.charge(
                            1024 + 4
                                * (path.id.len() + path.object_id.len() + tip.pin_path.len())
                                    as u64,
                            1,
                        )?;
                        let result = GapObstruction {
                            obstructing_path: path.id.clone(),
                            obstructing_object: path.object_id.clone(),
                            obstructing_span: actual.span,
                            order_provenance: if caller_prior.contains(path.id.as_str()) {
                                GapOrderProvenance::CallerPredecessor
                            } else if augmented_prior.contains(path.id.as_str()) {
                                GapOrderProvenance::DerivedPredecessor
                            } else {
                                GapOrderProvenance::NotRequiredBeforeModel
                            },
                            required_span: need.span,
                            point_mm,
                            obstructing_top_z_mm: q.mm(top),
                            obstructing_bead_bottom_z_mm: q.mm(bead_bottom),
                            model_bead_bottom_z_mm: q.mm(bottom),
                            quantized_clearance_mm: q.mm(bottom - top),
                            declared_tip_path: tip.pin_path.clone(),
                            declared_tip_top_z_mm: tip.pin_top_z_mm,
                        };
                        b.metadata(&result)?;
                        let retained = 1024
                            + 4 * (result.obstructing_path.capacity()
                                + result.obstructing_object.capacity()
                                + result.declared_tip_path.capacity())
                                as u64;
                        return Ok((Some(result), retained));
                    }
                }
            }
        }
        Ok((None, 0))
    })
}
fn understood(path: &d::NativePath) -> bool {
    matches!(path.bead.cross_section, d::CrossSection::RoundedRectangle)
        && !matches!(
            path.role,
            d::ExtrusionRole::Bridge | d::ExtrusionRole::Unknown | d::ExtrusionRole::Auxiliary
        )
}

/// The inscribed central body of an actual axis-aligned capsule. Its endcaps
/// are deliberately omitted. Transverse bounds round INWARD, so this rectangle
/// can prove support but cannot create material beyond the actual sweep.
fn axis_body_rectangle(s: Capsule<'_>) -> Option<[[f64; 2]; 2]> {
    if !s.radius.is_finite()
        || s.radius <= 0.
        || !s.a.iter().chain(s.z.iter()).all(|v| v.is_finite())
    {
        return None;
    }
    let transverse = match (s.a[0] == s.z[0], s.a[1] == s.z[1]) {
        (true, false) => 0,
        (false, true) => 1,
        _ => return None,
    };
    let mut lo = std::array::from_fn(|k| s.a[k].min(s.z[k]));
    let mut hi = std::array::from_fn(|k| s.a[k].max(s.z[k]));
    lo[transverse] = self_support::support_sum(s.a[transverse], -s.radius)[1];
    hi[transverse] = self_support::support_sum(s.a[transverse], s.radius)[0];
    (0..2)
        .all(|k| lo[k].is_finite() && hi[k].is_finite() && lo[k] < hi[k])
        .then_some([lo, hi])
}
/// Outward enclosure of the unmodified round capsule. In particular, a binary
/// rounding sliver may not disappear from the search used by rectangle proofs.
fn capsule_search_bounds(r: Capsule<'_>) -> p::Result<[[f64; 2]; 2]> {
    if !r.radius.is_finite()
        || r.radius <= 0.
        || !r.a.iter().chain(r.z.iter()).all(|v| v.is_finite())
    {
        return Err(p::error(
            "numeric_uncertainty",
            "Finite positive actual capsule required",
        ));
    }
    let lo = std::array::from_fn(|k| self_support::support_sum(r.a[k].min(r.z[k]), -r.radius)[0]);
    let hi = std::array::from_fn(|k| self_support::support_sum(r.a[k].max(r.z[k]), r.radius)[1]);
    if (0..2).any(|k| !lo[k].is_finite() || !hi[k].is_finite() || lo[k] >= hi[k]) {
        return Err(p::error(
            "numeric_uncertainty",
            "Actual capsule search enclosure overflow",
        ));
    }
    Ok([lo, hi])
}
fn rectangle_contains_cell(bounds: [[f64; 2]; 2], lo: [f64; 2], hi: [f64; 2]) -> bool {
    (0..2).all(|k| {
        lo[k].is_finite()
            && hi[k].is_finite()
            && bounds[0][k] <= lo[k]
            && lo[k] <= hi[k]
            && hi[k] <= bounds[1][k]
    })
}

/// Full-area proof, not samples along the required centreline or boundary.
/// Convex capsule containment handles exact vertical repetitions. Otherwise
/// adaptive cells cover the entire required capsule bounding rectangle: cells
/// outside its round sweep are excluded; every remaining cell must lie wholly
/// inside an actual supporting sweep. A whole cell inside an inward-rounded
/// actual axis-capsule body is covered analytically; otherwise distance is
/// 1-Lipschitz. Undecidable cells at the requested quantum remain unresolved.
/// The required bounding rectangle is search only, never support material.
fn coverage(
    required: &[Capsule<'_>],
    supports: &[Capsule<'_>],
    a: &p::AccuracyPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<CoverageWitness> {
    let first = required
        .first()
        .ok_or_else(|| p::error("empty_footprint", "No required actual bead spans"))?;
    b.charge(16 * 1024, 1)?; // fixed DFS stack plus result; no unbounded grid
    let rectangle_bytes = (supports.len() as u64)
        .checked_mul(std::mem::size_of::<Option<[[f64; 2]; 2]>>() as u64)
        .and_then(|bytes| bytes.checked_add(32))
        .ok_or_else(|| p::error("resource_budget", "Footprint rectangle cache overflow"))?;
    b.charge(rectangle_bytes, supports.len() as u64)?;
    let mut bodies = Vec::new();
    bodies.try_reserve_exact(supports.len()).map_err(|_| {
        p::error(
            "resource_budget",
            "Footprint rectangle cache allocation failed",
        )
    })?;
    for &support in supports {
        b.charge(0, 16)?;
        bodies.push(axis_body_rectangle(support));
    }
    let mut result = CoverageWitness {
        status: CoverageStatus::Covered,
        required_path: first.path.into(),
        required_span: first.span,
        point_mm: None,
        supporting_paths: vec![],
        cells_checked: 0,
    };
    let mut used = BTreeSet::<&str>::new();
    let mut stack = Vec::with_capacity(128);
    for &r in required {
        let scale =
            r.a.into_iter()
                .chain(r.z)
                .map(f64::abs)
                .fold(1., f64::max)
                .max(r.radius)
                .max(
                    supports
                        .iter()
                        .flat_map(|s| s.a.into_iter().chain(s.z).chain([s.radius]))
                        .map(f64::abs)
                        .fold(1., f64::max),
                );
        b.charge(0, supports.len() as u64)?;
        let eps = 128. * f64::EPSILON * scale;
        let mut single = None;
        for &s in supports {
            b.charge(0, 1)?;
            let same = (r.a == s.a && r.z == s.z) || (r.a == s.z && r.z == s.a);
            if (same && r.radius <= s.radius)
                || distance(r.a, s).max(distance(r.z, s)) + r.radius + eps < s.radius
            {
                single = Some(s.path);
                break;
            }
        }
        if let Some(id) = single {
            b.charge(128 + id.len() as u64, 1)?;
            used.insert(id);
            continue;
        }
        b.charge(0, 16)?;
        let [lo, hi] = capsule_search_bounds(r)?;
        stack.push((lo, hi));
        while let Some((lo, hi)) = stack.pop() {
            b.charge(0, 1)?;
            result.cells_checked += 1;
            let mid = [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2.];
            let half = (hi[0] - lo[0]).hypot(hi[1] - lo[1]) / 2.;
            let dr = distance(mid, r);
            if dr - half - eps > r.radius {
                continue;
            }
            let mut contains = None;
            let mut outside_all = true;
            for (&s, body) in supports.iter().zip(&bodies) {
                b.charge(0, 5)?;
                // C is a whole closed subdivision cell and body is an actual
                // support subset. C ⊆ body ⊆ support proves all of C ∩ required.
                // No source feature, inferred fill, epsilon or clipped sample
                // supplies support authority. Record the same actual path ID.
                if body.is_some_and(|rect| rectangle_contains_cell(rect, lo, hi)) {
                    contains = Some(s.path);
                    break;
                }
                let ds = distance(mid, s);
                if ds - eps <= s.radius {
                    outside_all = false;
                }
                if ds + half + eps < s.radius {
                    contains = Some(s.path);
                    break;
                }
            }
            if let Some(id) = contains {
                b.charge(128 + id.len() as u64, 1)?;
                used.insert(id);
                continue;
            }
            let uncovered = dr + eps < r.radius && outside_all;
            let axis = usize::from(hi[1] - lo[1] > hi[0] - lo[0]);
            if uncovered || hi[axis] - lo[axis] <= a.quantum_mm {
                result.status = if uncovered {
                    CoverageStatus::Uncovered
                } else {
                    CoverageStatus::UnresolvedBoundary
                };
                result.required_span = r.span;
                result.point_mm = Some(mid);
                break;
            }
            if stack.len() + 2 > stack.capacity() || mid[axis] <= lo[axis] || mid[axis] >= hi[axis]
            {
                return Err(p::error(
                    "resource_budget",
                    "Coverage subdivision cannot advance within its bounded stack",
                ));
            }
            let mut split_hi = hi;
            split_hi[axis] = mid[axis];
            let mut split_lo = lo;
            split_lo[axis] = mid[axis];
            stack.push((split_lo, hi));
            stack.push((lo, split_hi));
        }
        if result.status != CoverageStatus::Covered {
            break;
        }
    }
    b.charge(
        used.iter().map(|s| 128 + s.len() as u64).sum(),
        used.len() as u64,
    )?;
    result.supporting_paths = used.into_iter().map(str::to_owned).collect();
    Ok(result)
}

fn dependency(
    edges: &mut BTreeMap<(String, String), d::Dependency>,
    before: &str,
    after: &str,
    reason: &str,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    b.charge(
        512 + 4 * (before.len() + after.len() + reason.len()) as u64,
        1,
    )?;
    edges
        .entry((before.into(), after.into()))
        .or_insert_with(|| d::Dependency {
            before: before.into(),
            after: after.into(),
            reason: reason.into(),
        });
    Ok(())
}
fn acyclic(
    plan: &d::DepositionPlan,
    edges: &[d::Dependency],
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    b.charge((plan.paths.len() + edges.len()) as u64 * 256, 1)?;
    let mut degree: BTreeMap<&str, usize> = plan.paths.keys().map(|k| (k.as_str(), 0)).collect();
    let mut next: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for e in edges {
        b.charge(0, 1)?;
        *degree.get_mut(e.after.as_str()).unwrap() += 1;
        next.entry(&e.before).or_default().push(&e.after);
    }
    let mut ready: BTreeSet<_> = degree
        .iter()
        .filter_map(|(k, v)| (*v == 0).then_some(*k))
        .collect();
    let mut count = 0;
    while let Some(k) = ready.pop_first() {
        b.charge(0, 1)?;
        count += 1;
        for n in next.get(k).into_iter().flatten() {
            let v = degree.get_mut(n).unwrap();
            *v -= 1;
            if *v == 0 {
                ready.insert(*n);
            }
        }
    }
    if count != plan.paths.len() {
        return Err(p::error(
            "foundation_dependency_cycle",
            "Existing intent order contradicts actual foundation prerequisites",
        ));
    }
    Ok(())
}

/// Consume immutable FS02 intent. Selected model IDs name actual complete paths;
/// split a path at contact-feature boundaries upstream rather than promoting a
/// partial selector to whole-path support. All actual pin paths are root-checked.
pub fn classify(
    plan: &d::DepositionPlan,
    model_path_ids: &[String],
    accuracy: &p::AccuracyPolicy,
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<FoundationReport> {
    classify_with_bridges(plan, model_path_ids, accuracy, &[], limits, b)
}

pub fn classify_with_bridges(
    plan: &d::DepositionPlan,
    model_path_ids: &[String],
    accuracy: &p::AccuracyPolicy,
    bridge_bindings: &[crate::fill::BridgeFoundation],
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<FoundationReport> {
    m::validation_reads::with_budget(plan.manufacturing.resources().max_input_bytes, b, |b| {
        classify_with_bridges_inner(plan, model_path_ids, accuracy, bridge_bindings, limits, b)
    })
}

fn classify_with_bridges_inner(
    plan: &d::DepositionPlan,
    model_path_ids: &[String],
    accuracy: &p::AccuracyPolicy,
    bridge_bindings: &[crate::fill::BridgeFoundation],
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<FoundationReport> {
    b.checkpoint()?;
    // Opt-in stage counter (FSLICER_PROFILE_MESH): one line per foundation
    // classification, so a run can prove it classified exactly once.
    if std::env::var_os("FSLICER_PROFILE_MESH").is_some() {
        eprintln!(
            "fslicer_stage_event {}",
            serde_json::json!({"event":"foundation_classification","deposition_sha256":plan.sha256,"paths":model_path_ids.len(),"bridges":bridge_bindings.len()})
        );
    }
    let q = p::Quantizer::new(accuracy)?;
    if bridge_bindings.len() > limits.max_events
        || bridge_bindings
            .iter()
            .any(|r| &r.policy.accuracy != accuracy)
    {
        return Err(p::error(
            "bridge_provenance",
            "Bounded bridge recipes must use the exact foundation accuracy",
        ));
    }
    if model_path_ids.is_empty() || model_path_ids.len() > limits.max_events {
        return Err(p::error(
            "invalid_selection",
            "Select nonempty bounded actual model path IDs",
        ));
    }
    // The enclosing scope owns the aggregate reads through every bridge replay.
    // Each source parser arena still dies before geometric replay, so its peak
    // reservation cannot obstruct sections and nominal sweeps.
    plan.validate_with_budget(limits, b)
        .map_err(|e| p::error(&e.code, e.message))?;
    let replay = crate::fill::replay_bridge_foundations(plan, bridge_bindings, limits, b)?;
    let policy = policy(accuracy, b)?;
    let request = plan
        .manufacturing
        .profiles()
        .map_err(|e| p::error(&e.code, e.message))?;
    let contact_objects = match &plan.manufacturing {
        d::NativeManufacturingSource::Single(s) => s.request().declaration().objects.as_slice(),
        d::NativeManufacturingSource::Plate(plate) => {
            plate.ordinary_scope()?;
            &[]
        }
    };
    let layer_refs = request.layer_policy.ok_or_else(|| {
        p::error(
            "layer_policy",
            "Geometry-only slabs do not establish executable pin roots",
        )
    })?;
    let layers = p::resolve_layer_policy(&request.machine, &request.process, layer_refs, b)?;
    let bed = bed(&request.machine.profile, b)?;
    b.charge(
        0,
        (plan.paths.len() as u64)
            .checked_mul(plan.objects.len() as u64 + 1)
            .ok_or_else(|| p::error("resource_budget", "Object lookup work overflow"))?,
    )?;
    b.charge((plan.paths.len() + model_path_ids.len()) as u64 * 512, 1)?;
    let selected: BTreeSet<_> = model_path_ids.iter().collect();
    if selected.len() != model_path_ids.len() {
        return Err(p::error("invalid_selection", "Duplicate model path ID"));
    }
    for id in &selected {
        let path = plan
            .paths
            .get(*id)
            .ok_or_else(|| p::error("invalid_selection", format!("Missing model path {id}")))?;
        if !plan
            .objects
            .iter()
            .any(|o| o.id == path.object_id && o.role == d::ObjectRole::FinishedModel)
        {
            return Err(p::error(
                "invalid_selection",
                "Contact classification needs an actual finished-model path",
            ));
        }
    }
    // Every radius and coordinate used by the analytic sweep is range-checked;
    // all Z accounting uses this explicit grid, without rewriting path geometry.
    for path in plan.paths.values() {
        b.charge(0, path.points.len() as u64)?;
        q.tick(path.bead.width_mm)?;
        q.tick(path.bead.height_mm)?;
        // Final native geometry must already be quantized. A coarse caller grid
        // may not silently close a real air gap. Only representation error is
        // admitted here, not a manufacturing tolerance or geometric movement.
        for z in [path.stratum.top_z_mm, path.bead.height_mm] {
            let quantized = q.mm(q.tick(z)?);
            if (z - quantized).abs() > 4. * f64::EPSILON * z.abs().max(quantized.abs()).max(1.) {
                return Err(p::error(
                    "unquantized_geometry",
                    format!(
                        "Path {} Z/height is not on the declared grid; quantize upstream with explicit geometry/volume accounting",
                        path.id
                    ),
                ));
            }
        }
        for point in &path.points {
            for v in point.0 {
                q.tick(v)?;
            }
            for k in 0..2 {
                q.tick(point.0[k] - path.bead.width_mm / 2.)?;
                q.tick(point.0[k] + path.bead.width_mm / 2.)?;
            }
        }
    }
    let mut edges = BTreeMap::new();
    for e in &plan.dependencies {
        dependency(&mut edges, &e.before, &e.after, &e.reason, b)?;
    }
    let mut pin_paths: Vec<_> = plan
        .paths
        .values()
        .filter(|path| {
            plan.objects
                .iter()
                .any(|o| o.id == path.object_id && o.role == d::ObjectRole::SacrificialPin)
        })
        .collect();
    b.charge(
        0,
        (pin_paths.len() as u64)
            .saturating_mul((usize::BITS - pin_paths.len().leading_zeros()) as u64 + 1),
    )?;
    pin_paths.sort_by(|a, z| {
        a.stratum
            .top_z_mm
            .total_cmp(&z.stratum.top_z_mm)
            .then(a.id.cmp(&z.id))
    });
    let mut rooted = BTreeSet::<&str>::new();
    let mut pins = Vec::new();
    for path in &pin_paths {
        b.metadata(path)?;
        let top = q.tick(path.stratum.top_z_mm)?;
        let height = q.tick(path.bead.height_mm)?;
        let bottom = top - height;
        let root = if !understood(path) {
            PinRoot::Unsupported {
                code: "unsupported_bead_profile_or_role".into(),
                coverage: None,
            }
        } else if height <= 0
            || bottom < 0
            || path.bead.height_mm < layers.minimum_height_mm
            || path.bead.height_mm > layers.maximum_height_mm
        {
            PinRoot::Unsupported {
                code: "pin_layer_outside_profile".into(),
                coverage: None,
            }
        } else if !bed_contains(path, &bed, b)? {
            PinRoot::Unsupported {
                code: "pin_outside_bound_bed_domain".into(),
                coverage: None,
            }
        } else if bottom == 0 && height == q.tick(layers.first_height_mm)? {
            PinRoot::BedPlane
        } else {
            let required = capsules(path, None, b)?;
            let mut support = Vec::new();
            for prior in &pin_paths {
                b.charge(0, 1)?;
                if prior.object_id == path.object_id
                    && rooted.contains(prior.id.as_str())
                    && q.tick(prior.stratum.top_z_mm)? == bottom
                {
                    let cs = capsules(prior, None, b)?;
                    b.charge(cs.len() as u64 * 256, 1)?;
                    support.extend(cs);
                }
            }
            let proof = coverage(&required, &support, accuracy, b)?;
            if proof.status == CoverageStatus::Covered {
                PinRoot::PriorPinDeposition { coverage: proof }
            } else {
                PinRoot::Unsupported {
                    code: "pin_not_fully_rooted".into(),
                    coverage: Some(proof),
                }
            }
        };
        if let PinRoot::PriorPinDeposition { coverage } = &root {
            for prior in &coverage.supporting_paths {
                dependency(
                    &mut edges,
                    prior,
                    &path.id,
                    "actual full-footprint pin rooting",
                    b,
                )?;
            }
        }
        if !matches!(root, PinRoot::Unsupported { .. }) {
            rooted.insert(&path.id);
        }
        pins.push(PinWitness {
            path_id: path.id.clone(),
            object_id: path.object_id.clone(),
            geometry_sha256: plan
                .objects
                .iter()
                .find(|o| o.id == path.object_id)
                .unwrap()
                .geometry_sha256
                .clone(),
            path_sha256: hash(path, b)?,
            top_z_mm: q.mm(top),
            bead_bottom_z_mm: q.mm(bottom),
            root,
        });
    }
    let mut contact_foundations = Vec::new();
    let mut declared_contacts = BTreeSet::new();
    // Evaluate actual complete contact members, including unselected ancestors.
    // No label or declaration alone supplies a successful contact root.
    for path in plan.paths.values().filter(|path| {
        plan.objects
            .iter()
            .any(|o| o.id == path.object_id && o.role == d::ObjectRole::FinishedModel)
    }) {
        b.metadata(path)?;
        b.charge(0, contact_objects.len() as u64)?;
        let bottom = q.tick(path.stratum.top_z_mm)? - q.tick(path.bead.height_mm)?;
        let mut candidate_contacts = Vec::new();
        let mut valid_contacts = Vec::new();
        let mut supports = Vec::new();
        let mut matched = false;
        for object in contact_objects
            .iter()
            .filter(|o| o.role == m::ObjectRole::SacrificialPin)
        {
            for contact in &object.pin_contacts {
                b.charge(
                    0,
                    path.memberships
                        .iter()
                        .map(|s| s.len() as u64 + 1)
                        .sum::<u64>()
                        + 1,
                )?;
                b.charge(0, plan.features.features.len() as u64)?;
                let f = plan
                    .features
                    .features
                    .iter()
                    .find(|f| f.id == contact.model_feature)
                    .unwrap();
                if f.object_id != path.object_id || !complete_member(path, &contact.model_feature) {
                    continue;
                }
                matched = true;
                b.charge(0, pin_paths.len() as u64)?;
                for pin in pin_paths.iter().filter(|p| p.object_id == object.id) {
                    b.charge(
                        0,
                        pin.memberships
                            .iter()
                            .map(|s| s.len() as u64 + 1)
                            .sum::<u64>()
                            + 1,
                    )?;
                    if !pin
                        .memberships
                        .iter()
                        .flatten()
                        .any(|m| m.feature_id == contact.pin_feature)
                    {
                        continue;
                    }
                    let pin_top = q.tick(pin.stratum.top_z_mm)?;
                    let gap = q.mm(bottom - pin_top);
                    b.charge(
                        1024 + 4
                            * (pin.id.len()
                                + object.id.len()
                                + contact.pin_feature.len()
                                + contact.model_feature.len()) as u64,
                        1,
                    )?;
                    let witness = ContactWitness {
                        pin_path: pin.id.clone(),
                        pin_object: object.id.clone(),
                        pin_feature: contact.pin_feature.clone(),
                        model_feature: contact.model_feature.clone(),
                        declared_gap_mm: contact.gap_mm,
                        nominal_gap_mm: path.stratum.top_z_mm
                            - path.bead.height_mm
                            - pin.stratum.top_z_mm,
                        quantized_gap_mm: gap,
                        pin_top_z_mm: q.mm(pin_top),
                        model_bead_bottom_z_mm: q.mm(bottom),
                    };
                    b.metadata(&witness)?;
                    candidate_contacts.push(witness.clone());
                    if gap < policy.minimum_gap_mm
                        || gap > policy.maximum_gap_mm
                        || bottom - pin_top != q.tick(contact.gap_mm)?
                        || !rooted.contains(pin.id.as_str())
                    {
                        continue;
                    }
                    b.metadata(&witness)?;
                    valid_contacts.push(witness);
                    let cs = capsules(pin, Some(&contact.pin_feature), b)?;
                    b.charge(cs.len() as u64 * 256, 1)?;
                    supports.extend(cs);
                }
            }
        }
        if !matched {
            continue;
        }
        b.charge(256, 1)?;
        declared_contacts.insert(path.id.as_str());
        let classification = if !understood(path) || path.role != d::ExtrusionRole::Model {
            FoundationClass::Unsupported {
                code: "unsupported_bead_profile_or_role".into(),
                coverage: None,
            }
        } else if valid_contacts.is_empty() {
            FoundationClass::Unsupported {
                code: "no_rooted_tip_at_declared_quantized_gap".into(),
                coverage: None,
            }
        } else {
            let required = capsules(path, None, b)?;
            let proof = coverage(&required, &supports, accuracy, b)?;
            if proof.status == CoverageStatus::Covered {
                for pin in &proof.supporting_paths {
                    dependency(
                        &mut edges,
                        pin,
                        &path.id,
                        "actual contact footprint before model",
                        b,
                    )?;
                }
                valid_contacts.retain(|c| proof.supporting_paths.contains(&c.pin_path));
                FoundationClass::ContactFoundedPendingProcess {
                    coverage: proof,
                    contacts: valid_contacts,
                }
            } else {
                FoundationClass::Unsupported {
                    code: "insufficient_actual_tip_footprint".into(),
                    coverage: Some(proof),
                }
            }
        };
        contact_foundations.push(ModelWitness {
            path_id: path.id.clone(),
            object_id: path.object_id.clone(),
            path_sha256: hash(path, b)?,
            classification,
            candidate_contacts,
            gap_obstruction: None,
        });
    }
    b.charge(edges.len() as u64 * 256, 1)?;
    let mut dependencies: Vec<_> = edges.into_values().collect();
    acyclic(plan, &dependencies, b)?;
    for model in &mut contact_foundations {
        if let FoundationClass::ContactFoundedPendingProcess { contacts, .. } =
            &model.classification
        {
            if let Some(obstruction) = gap_obstruction(
                plan,
                &plan.paths[&model.path_id],
                contacts,
                &dependencies,
                &q,
                b,
            )? {
                b.charge(256, 1)?;
                model.gap_obstruction = Some(obstruction);
                model.classification = FoundationClass::Unsupported {
                    code: "prior_material_in_declared_contact_gap".into(),
                    coverage: None,
                };
                for edge in &mut dependencies {
                    b.charge(0, 1)?;
                    if edge.after == model.path_id
                        && edge.reason == "actual contact footprint before model"
                    {
                        b.charge(0, plan.dependencies.len() as u64)?;
                        // Caller constraints and their original reasons survive
                        // even if they use the same wording as our derived edge.
                        if !plan
                            .dependencies
                            .iter()
                            .any(|d| d.before == edge.before && d.after == edge.after)
                        {
                            let reason = "nominal footprint overlap only; contact gap obstructed";
                            b.charge(reason.len() as u64, 1)?;
                            edge.reason = reason.into();
                        }
                    }
                }
            }
        }
    }
    b.charge(contact_foundations.len() as u64 * 256, 1)?;
    let verified_contacts: BTreeSet<_> = contact_foundations
        .iter()
        .filter_map(|m| {
            matches!(
                m.classification,
                FoundationClass::ContactFoundedPendingProcess { .. }
            )
            .then_some(m.path_id.as_str())
        })
        .collect();
    // A wide model feature can outlive its physical contact plane, but no
    // declared PinContact may silently become an all-prior-model route. Keep
    // the original failed reports when no contact at all is verified; if one
    // association succeeds while another present association does not, refuse
    // the mixed source instead of promoting its successful subset.
    let mut unrealized_contact = false;
    for object in contact_objects
        .iter()
        .filter(|o| o.role == m::ObjectRole::SacrificialPin)
    {
        for contact in &object.pin_contacts {
            b.charge(0, plan.features.features.len() as u64)?;
            let feature = plan
                .features
                .features
                .iter()
                .find(|f| f.id == contact.model_feature)
                .ok_or_else(|| {
                    p::error(
                        "lost_mapping",
                        "Required contact model feature has no binding",
                    )
                })?;
            let mut has_member = false;
            for path in plan
                .paths
                .values()
                .filter(|p| p.object_id == feature.object_id)
            {
                b.charge(
                    0,
                    path.memberships
                        .iter()
                        .map(|s| s.len() as u64 + 1)
                        .sum::<u64>()
                        + 1,
                )?;
                has_member |= complete_member(path, &contact.model_feature);
            }
            if !has_member {
                continue;
            }
            b.charge(
                0,
                contact_foundations.len() as u64
                    + contact_foundations
                        .iter()
                        .map(|m| match &m.classification {
                            FoundationClass::ContactFoundedPendingProcess { contacts, .. } => {
                                contacts.len() as u64
                            }
                            _ => 0,
                        })
                        .sum::<u64>(),
            )?;
            let seeded = contact_foundations.iter().any(|model| {
                matches!(&model.classification,
                    FoundationClass::ContactFoundedPendingProcess {contacts, ..}
                        if contacts.iter().any(|c| c.pin_object == object.id
                            && c.pin_feature == contact.pin_feature
                            && c.model_feature == contact.model_feature
                            && c.declared_gap_mm == contact.gap_mm))
            });
            unrealized_contact |= !seeded;
        }
    }
    if unrealized_contact && !verified_contacts.is_empty() {
        return Err(p::error(
            "declared_contact_unrealized",
            "A source-declared pin contact with model members has no verified seed",
        ));
    }
    let mut higher_contact_members = BTreeSet::<String>::new();
    if !unrealized_contact {
        for model in &contact_foundations {
            b.charge(0, model.candidate_contacts.len() as u64 + 1)?;
            if model.gap_obstruction.is_some()
                || !matches!(&model.classification,
                    FoundationClass::Unsupported {code, ..}
                        if code == "no_rooted_tip_at_declared_quantized_gap")
                || model.candidate_contacts.is_empty()
            {
                continue;
            }
            let mut strictly_above = true;
            for candidate in &model.candidate_contacts {
                strictly_above &=
                    q.tick(candidate.quantized_gap_mm)? > q.tick(candidate.declared_gap_mm)?;
            }
            if strictly_above {
                b.charge(
                    256 + model.path_id.len() as u64 * 2,
                    16 * (higher_contact_members.len().max(1).ilog2() as u64 + 1),
                )?;
                higher_contact_members.insert(model.path_id.clone());
            }
        }
    }
    // Keep caller reasons and contact downgrade reasons while adding genuine
    // model prerequisites. This private seed set is derived above, not trusted
    // input supplied by a caller or a process-qualified flag.
    b.charge(dependencies.len() as u64 * 512, 1)?;
    let mut edges = BTreeMap::new();
    for edge in dependencies {
        dependency(&mut edges, &edge.before, &edge.after, &edge.reason, b)?;
    }
    for edge in replay.dependencies {
        dependency(&mut edges, &edge.before, &edge.after, &edge.reason, b)?;
    }
    let model_roots = self_support::classify_models(
        plan,
        &policy,
        &layers,
        &bed,
        &q,
        &declared_contacts,
        &verified_contacts,
        &higher_contact_members,
        &replay.row_witnesses,
        &replay.junction_certificates,
        &mut edges,
        b,
    )?;
    b.charge(edges.len() as u64 * 256, 1)?;
    let dependencies: Vec<_> = edges.into_values().collect();
    acyclic(plan, &dependencies, b)?;
    // Classification used every planned bead, independent of order. Refresh
    // only its provenance now that model ancestry edges have been derived.
    for contact in &mut contact_foundations {
        if let Some(obstruction) = &mut contact.gap_obstruction {
            if obstruction.order_provenance == GapOrderProvenance::NotRequiredBeforeModel
                && predecessors(&contact.path_id, &dependencies, b)?
                    .contains(obstruction.obstructing_path.as_str())
            {
                obstruction.order_provenance = GapOrderProvenance::DerivedPredecessor;
            }
        }
    }
    let lookup_entries = model_roots.len() + contact_foundations.len();
    b.charge(
        lookup_entries as u64 * 256,
        lookup_entries as u64 * (usize::BITS - lookup_entries.leading_zeros()) as u64 * 16 + 1,
    )?;
    let roots_by_id: BTreeMap<_, _> = model_roots
        .iter()
        .map(|r| (r.path_id.as_str(), r))
        .collect();
    let contacts_by_id: BTreeMap<_, _> = contact_foundations
        .iter()
        .map(|r| (r.path_id.as_str(), r))
        .collect();
    let mut models = Vec::new();
    for id in selected {
        b.charge(
            512,
            16 * (usize::BITS - model_roots.len().leading_zeros()) as u64 + 1,
        )?;
        let root = roots_by_id[id.as_str()];
        if let Some(contact) = contacts_by_id.get(id.as_str()) {
            // A complete region member above the physical contact plane can
            // be founded by actual previous model deposition. Preserve its
            // failed direct-contact witness, but report the proven model
            // ancestry for the selected path. An unresolved first contact
            // cannot obtain this exemption without a real prior overlap.
            if !higher_contact_members.contains(id.as_str())
                || !matches!(
                    root.root,
                    ModelRoot::PriorModelDeposition { .. }
                        | ModelRoot::PendingContactProcess {
                            overlap: Some(_),
                            ..
                        }
                        | ModelRoot::PendingBridgeProcess {
                            overlap: Some(_),
                            ..
                        }
                )
            {
                b.metadata(*contact)?;
                models.push((**contact).clone());
                continue;
            }
        }
        b.metadata(root)?;
        let classification = match &root.root {
            ModelRoot::BedPlane => FoundationClass::BedFounded,
            ModelRoot::PriorModelDeposition { overlap } => FoundationClass::SelfSupported {
                overlap: overlap.clone(),
            },
            ModelRoot::PendingContactProcess {
                contact_paths,
                overlap: Some(overlap),
            } => FoundationClass::PriorFoundationPendingContactProcess {
                overlap: overlap.clone(),
                contact_paths: contact_paths.clone(),
            },
            ModelRoot::PendingContactProcess { overlap: None, .. } => {
                return Err(p::error(
                    "foundation_ancestry",
                    "Contact seed lost its located foundation",
                ));
            }
            ModelRoot::PendingBridgeProcess {
                bridge_paths,
                contact_paths,
                overlap: Some(overlap),
                seed_kind: None,
            } => FoundationClass::PriorFoundationPendingBridgeProcess {
                overlap: overlap.clone(),
                bridge_paths: bridge_paths.clone(),
                contact_paths: contact_paths.clone(),
            },
            ModelRoot::PendingBridgeProcess {
                overlap: None,
                seed_kind: Some(CircularSeedKind::AnchoredRow),
                ..
            } => {
                let witness = replay.row_witnesses.get(id.as_str()).ok_or_else(|| {
                    p::error(
                        "foundation_ancestry",
                        "Anchored row lost its regenerated proof",
                    )
                })?;
                b.metadata(witness)?;
                FoundationClass::AnchoredBridgePendingProcess {
                    witness: witness.clone(),
                }
            }
            ModelRoot::PendingBridgeProcess {
                overlap: None,
                seed_kind: Some(CircularSeedKind::SupportedJunction),
                ..
            } => {
                let witness = replay
                    .junction_certificates
                    .get(id.as_str())
                    .ok_or_else(|| {
                        p::error(
                            "foundation_ancestry",
                            "Supported junction lost its regenerated proof",
                        )
                    })?;
                b.metadata(witness)?;
                FoundationClass::SupportedJunctionPendingProcess {
                    witness: witness.clone(),
                }
            }
            ModelRoot::PendingBridgeProcess { .. } => {
                return Err(p::error(
                    "foundation_ancestry",
                    "Circular seed kind and overlap proof disagree",
                ));
            }
            ModelRoot::Unsupported { code, .. } => FoundationClass::Unsupported {
                code: code.clone(),
                coverage: None,
            },
        };
        models.push(ModelWitness {
            path_id: root.path_id.clone(),
            object_id: root.object_id.clone(),
            path_sha256: root.path_sha256.clone(),
            classification,
            candidate_contacts: Vec::new(),
            gap_obstruction: None,
        });
    }
    b.metadata(&bridge_bindings)?;
    // Replay already charged and owns these map entries. Charge only the
    // serializer peak here; move the same map into the report without cloning.
    b.temporary(|b| {
        b.metadata(&replay.bridge_recipe_origins)?;
        Ok(((), 0))
    })?;
    let mut result = FoundationReport {
        schema: if bridge_bindings.is_empty() {
            "3dp/native-foundation/2"
        } else {
            "3dp/native-foundation/3"
        }
        .into(),
        sha256: String::new(),
        implementation_sha256: evidence::implementation_identity("native_foundation"),
        deposition_plan_sha256: plan.sha256.clone(),
        manufacturing_request_sha256: plan.manufacturing_request_sha256.clone(),
        candidate_sha256: plan.manufacturing.candidate_sha256().into(),
        policy,
        bed,
        pins,
        model_roots,
        contact_foundations,
        bridge_foundations: bridge_bindings.to_vec(),
        bridge_recipe_origins: replay.bridge_recipe_origins,
        models,
        dependencies,
        desired_volume_mm3: plan.paths.values().map(|p| p.desired_volume_mm3).sum(),
    };
    result.sha256 = hash(&result, b)?;
    b.checkpoint()?;
    Ok(result)
}

/// Check that a foundation report is the unmodified product of one
/// classification of exactly this plan: its content hash must reproduce and
/// it must name the plan's current hash. Classification is not re-run here;
/// a run classifies once, in compose, and every later consumer verifies the
/// report by hash.
pub fn verify(
    report: &FoundationReport,
    plan: &d::DepositionPlan,
    _limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    b.checkpoint()?;
    if report.deposition_plan_sha256 != plan.sha256
        || report.manufacturing_request_sha256 != plan.manufacturing_request_sha256
        || report.candidate_sha256 != plan.manufacturing.candidate_sha256()
    {
        return Err(p::error(
            "foundation_mismatch",
            "Foundation report names a different deposition plan",
        ));
    }
    let mut unsigned = report.clone();
    unsigned.sha256.clear();
    if hash(&unsigned, b)? != report.sha256 {
        return Err(p::error(
            "foundation_mismatch",
            "Foundation report content differs from its recorded hash",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "native_foundation/footprint_tests.rs"]
mod footprint_tests;
