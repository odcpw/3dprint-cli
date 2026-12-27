//! Replayable provenance for the actual FS04 -> FS05 -> FS06 generation chain.
//! A caller-supplied FillResult/hash or a fill-looking path ID is not evidence.
use super::*;
use crate::{deposition as d, fill, manufacturing as m, planar as p, walls};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactFillKind {
    Bottom,
    InternalSolid,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillGeneration {
    pub object_id: String,
    pub layer_index: u32,
    #[serde(default)]
    pub section_policy: p::SectionPolicy,
    #[serde(default)]
    pub fill_path_policy: fill::FillPathPolicy,
    pub target: p::PolygonSet,
    pub kind: ContactFillKind,
    /// Exact existing policy wire encodings. Decoded below into production
    /// policy types and required to serialize identically; unknown fields fail.
    pub wall_policy: Value,
    pub fill_policy: Value,
}
impl FillGeneration {
    pub fn new(
        object_id: String,
        layer_index: u32,
        target: p::PolygonSet,
        kind: ContactFillKind,
        wall: &walls::WallPolicy,
        fill: &fill::FillPolicy,
    ) -> Result<Self, LoweringFailure> {
        Ok(Self {
            object_id,
            layer_index,
            section_policy: p::SectionPolicy::Profile,
            fill_path_policy: fill::FillPathPolicy::Original,
            target,
            kind,
            wall_policy: serde_json::to_value(wall)
                .map_err(|e| fail("fill_provenance", e.to_string()))?,
            fill_policy: serde_json::to_value(fill)
                .map_err(|e| fail("fill_provenance", e.to_string()))?,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillProvenance {
    pub generation: FillGeneration,
    pub frozen_plan_sha256: String,
    pub result_sha256: String,
    /// Raw FillResult path geometry identity for Original; the complete
    /// ContactPathPartition hash for DeclaredContacts when a split exists.
    /// The latter includes every boundary/outside fragment, never just selection.
    pub path_geometry_sha256: String,
    #[serde(default)]
    pub contact_partition_sha256: Option<String>,
    pub implementation_sha256: String,
}
fn number(v: &Value, k: &str) -> Result<f64, LoweringFailure> {
    v[k].as_f64()
        .filter(|x| x.is_finite())
        .ok_or_else(|| fail("fill_provenance", format!("Missing finite {k}")))
}
fn integer(v: &Value, k: &str) -> Result<u32, LoweringFailure> {
    v[k].as_u64()
        .and_then(|x| u32::try_from(x).ok())
        .ok_or_else(|| fail("fill_provenance", format!("Invalid {k}")))
}
fn policies(g: &FillGeneration) -> Result<(walls::WallPolicy, fill::FillPolicy), LoweringFailure> {
    let w = &g.wall_policy;
    let f = &g.fill_policy;
    let accuracy = |v: &Value| {
        serde_json::from_value::<p::AccuracyPolicy>(v["accuracy"].clone())
            .map_err(|e| fail("fill_provenance", e.to_string()))
    };
    let wall = walls::WallPolicy {
        width_mm: number(w, "width_mm")?,
        nozzle_diameter_mm: number(w, "nozzle_diameter_mm")?,
        count: integer(w, "count")?,
        spacing_mm: number(w, "spacing_mm")?,
        order: match w["order"].as_str() {
            Some("outer_first") => walls::WallOrder::OuterFirst,
            Some("inner_first") => walls::WallOrder::InnerFirst,
            _ => return Err(fail("fill_provenance", "Invalid wall order")),
        },
        join: match w["join"][0].as_str() {
            Some("square") if w["join"][1].is_null() => p::OffsetJoin::Square,
            Some("miter") => p::OffsetJoin::Miter {
                limit: w["join"][1]
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| fail("fill_provenance", "Invalid miter"))?,
            },
            _ => return Err(fail("fill_provenance", "Invalid join")),
        },
        arc_tolerance_mm: number(w, "arc_tolerance_mm")?,
        max_boundary_deviation_mm: number(w, "max_boundary_deviation_mm")?,
        boundary_sample_step_mm: number(w, "boundary_sample_step_mm")?,
        tool: integer(w, "tool")?,
        accuracy: accuracy(w)?,
    };
    let fill = fill::FillPolicy {
        width_mm: number(f, "width_mm")?,
        nozzle_diameter_mm: number(f, "nozzle_diameter_mm")?,
        arc_tolerance_mm: number(f, "arc_tolerance_mm")?,
        wall_overlap_mm: number(f, "wall_overlap_mm")?,
        phase_mm: number(f, "phase_mm")?,
        overlap_check_step_mm: number(f, "overlap_check_step_mm")?,
        axis: match f["axis"].as_str() {
            Some("x") => fill::Axis::X,
            Some("y") => fill::Axis::Y,
            _ => return Err(fail("fill_provenance", "Invalid fill axis")),
        },
        tool: integer(f, "tool")?,
        accuracy: accuracy(f)?,
    };
    if hash(&wall)? != hash(w)? || hash(&fill)? != hash(f)? || wall.accuracy != fill.accuracy {
        return Err(fail(
            "fill_provenance",
            "Policy fields differ from supported production encodings.",
        ));
    }
    Ok((wall, fill))
}
/// Returns real generated paths and a replay recipe. No supplied result is
/// promoted to provenance. Frozen source and profile-derived slabs are reopened.
pub fn generate_contact_fill(
    frozen: &m::FrozenPlan,
    g: &FillGeneration,
    l: &d::Limits,
) -> Result<(fill::FillResult, FillProvenance), LoweringFailure> {
    let mut b = p::WorkBudget::new(&frozen.request().declaration().resources)
        .map_err(|e| fail(&e.code, e.message))?;
    let (result, _, proof) = generate_contact_fill_with_budget(frozen, g, l, &mut b)?;
    Ok((result, proof))
}
/// Public replay consumes the caller's remaining budget, including actual input.
/// The unmodified fill audit and optional complete material partition both survive.
pub fn generate_contact_fill_with_budget(
    frozen: &m::FrozenPlan,
    g: &FillGeneration,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> Result<
    (
        fill::FillResult,
        Option<fill::ContactPathPartition>,
        FillProvenance,
    ),
    LoweringFailure,
> {
    let map = |e: p::PlanarError| fail(&e.code, e.message);
    b.metadata(g).map_err(map)?;
    let (wall, policy) = policies(g)?;
    let source = p::section_plan_source_with_policy(frozen, &policy.accuracy, g.section_policy, b)
        .map_err(map)?;
    b.metadata(&(
        frozen.candidate().objects(),
        &frozen.request().declaration().features,
    ))
    .map_err(map)?;
    let (_, features) = d::manufacturing_bindings(frozen, l)?;
    let frozen_hash = reserved_hash(frozen, b)?;
    replay_layer(
        frozen,
        g,
        &wall,
        &policy,
        &source,
        &features,
        &frozen_hash,
        b,
    )
}

/// Internal producer binding; it is not public evidence admission. FS03 always
/// regenerates the source result and partition before accepting this proof.
pub(crate) fn bind_contact_fill_product(
    frozen: &m::FrozenPlan,
    g: &FillGeneration,
    result: &fill::FillResult,
    partition: Option<&fill::ContactPathPartition>,
    b: &mut p::WorkBudget,
) -> Result<FillProvenance, LoweringFailure> {
    let frozen_hash = reserved_hash(frozen, b)?;
    product_proof(g, result, partition, &frozen_hash, b)
}
fn product_proof(
    g: &FillGeneration,
    result: &fill::FillResult,
    partition: Option<&fill::ContactPathPartition>,
    frozen_hash: &str,
    b: &mut p::WorkBudget,
) -> Result<FillProvenance, LoweringFailure> {
    b.metadata(&(
        g,
        frozen_hash,
        &result.path_geometry_sha256,
        partition.map(|p| &p.sha256),
    ))
    .map_err(|e| fail(&e.code, e.message))?;
    Ok(FillProvenance {
        generation: g.clone(),
        frozen_plan_sha256: frozen_hash.into(),
        result_sha256: reserved_hash(result, b)?,
        path_geometry_sha256: partition
            .map_or(&result.path_geometry_sha256, |p| &p.sha256)
            .clone(),
        contact_partition_sha256: partition.map(|p| p.sha256.clone()),
        implementation_sha256: fill::implementation_identity(),
    })
}

fn replay_layer(
    frozen: &m::FrozenPlan,
    g: &FillGeneration,
    wall: &walls::WallPolicy,
    policy: &fill::FillPolicy,
    source: &p::SourceSections,
    features: &d::FeatureSet,
    frozen_hash: &str,
    b: &mut p::WorkBudget,
) -> Result<
    (
        fill::FillResult,
        Option<fill::ContactPathPartition>,
        FillProvenance,
    ),
    LoweringFailure,
> {
    let sections = source.sections();
    let map = |e: p::PlanarError| fail(&e.code, e.message);
    if sections.layer_policy.is_none()
        || sections.accuracy != policy.accuracy
        || sections.section_policy != g.section_policy
    {
        return Err(fail(
            "fill_provenance",
            "A matching profile-bound actual layer schedule is required.",
        ));
    }
    let section = sections
        .objects
        .iter()
        .flatten()
        .find(|s| s.object.id == g.object_id && s.slab.index == g.layer_index)
        .ok_or_else(|| fail("fill_provenance", "Selected source object/layer is absent."))?;
    let walls = walls::generate_layer_walls(section, features, wall, b)
        .map_err(|e| fail(&e.code, e.message))?;
    let kind = match g.kind {
        ContactFillKind::Bottom => fill::FillKind::Bottom,
        ContactFillKind::InternalSolid => fill::FillKind::InternalSolid,
    };
    let result = fill::fill_region(
        fill::LayerInput {
            section,
            walls: &walls,
        },
        &g.target,
        kind,
        features,
        policy,
        b,
    )
    .map_err(map)?;
    let partition = if g.fill_path_policy == fill::FillPathPolicy::DeclaredContacts {
        fill::partition_contact_paths(source, frozen, &result, features, b).map_err(map)?
    } else {
        None
    };
    let provenance = product_proof(g, &result, partition.as_ref(), frozen_hash, b)?;
    Ok((result, partition, provenance))
}

pub(super) type GeneratedPaths = BTreeMap<String, (String, String, String)>;

// Each retained entry owns four strings plus one conservatively reserved
// BTree node. Rust 1.98 alloc/collections/btree/node.rs has B=6, 11 key/value
// slots and 12 child pointers. Sixteen pointer words cover child links, leaf
// header and alignment. Every live node owns >=1 entry; split nodes keep their
// old storage, so one full node per entry also covers insertion growth.
// No wall, FillResult, recipe clone or section escapes replay.
const PATH_NODE_BYTES: u64 = (11 * std::mem::size_of::<(String, (String, String, String))>()
    + 16 * std::mem::size_of::<usize>()) as u64;
fn retained_paths(paths: &GeneratedPaths) -> u64 {
    paths
        .iter()
        .map(|(id, (path, result, geometry))| {
            PATH_NODE_BYTES
                + id.capacity() as u64
                + path.capacity() as u64
                + result.capacity() as u64
                + geometry.capacity() as u64
        })
        .sum()
}
fn planar_failure(e: LoweringFailure) -> p::PlanarError {
    p::error(&e.code, e.message)
}

/// Share source sections once per exact accuracy AND source subdivision policy.
/// All proofs consume ONE input/work/deadline budget. Per-layer wall/fill/hash
/// arenas are temporary; only compared path identities survive their scope.
pub(super) fn replay_proofs(
    intent: &d::DepositionPlan,
    proofs: &[FillProvenance],
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> Result<GeneratedPaths, LoweringFailure> {
    let frozen = intent.manufacturing.single()?;
    b.temporary(|b| {
        b.metadata(&proofs)?;
        b.metadata(&(frozen.candidate().objects(), &frozen.request().declaration().features))?;
        let (_, features) = d::manufacturing_bindings(frozen, l).map_err(|e| p::error(&e.code, e.message))?;
        let frozen_hash = reserved_hash(frozen, b).map_err(planar_failure)?;
        // Canonical policy keys preserve all three fields, not just quantum.
        // Indices borrow proofs; grouping does not copy targets or source data.
        let mut groups = BTreeMap::<String, (p::AccuracyPolicy, p::SectionPolicy, Vec<usize>)>::new();
        b.charge(proofs.len() as u64 * 1024, proofs.len() as u64)?;
        for (index, supplied) in proofs.iter().enumerate() {
            let (key, accuracy) = b.temporary(|b| {
                b.metadata(&supplied.generation)?;
                let (_, policy) = policies(&supplied.generation).map_err(planar_failure)?;
                let key = reserved_hash(&(&policy.accuracy, supplied.generation.section_policy), b).map_err(planar_failure)?;
                let retained = key.capacity() as u64;
                Ok(((key, policy.accuracy), retained))
            })?;
            groups.entry(key).or_insert_with(|| (accuracy, supplied.generation.section_policy, Vec::new())).2.push(index);
        }
        let mut generated = GeneratedPaths::new();
        for (_, (accuracy, section_policy, indices)) in groups {
            b.temporary(|b| {
                let source = p::section_plan_source_with_policy(frozen, &accuracy, section_policy, b)?;
                let mut retained = 0;
                for index in indices {
                    // The only allocations escaping this closure are entries
                    // moved into `generated`. They are explicitly charged and
                    // retained below; partial entries die on any outer error.
                    retained += b.temporary(|b| {
                        let supplied = &proofs[index];
                        b.metadata(&supplied.generation)?;
                        let (wall, policy) = policies(&supplied.generation).map_err(planar_failure)?;
                        let (actual, partition, proof) = replay_layer(
                            frozen, &supplied.generation, &wall, &policy, &source,
                            &features, &frozen_hash, b,
                        ).map_err(planar_failure)?;
                        if proof != *supplied {
                            return Err(p::error("fill_provenance",
                                "Replayed FS04/FS05/FS06 generation differs from supplied identity."));
                        }
                        if let Some(partition) = &partition {
                            fill::require_contact_partition_intent(partition, intent, b)?;
                        }
                        let mut bytes = 0;
                        let actual_paths = partition.as_ref().map_or(actual.paths.as_slice(), |p| p.paths.as_slice());
                        for path in actual_paths {
                            let digest = reserved_hash(path, b).map_err(planar_failure)?;
                            // reserve String copies and the tree node BEFORE
                            // cloning/insertion; hash owns its prior reservation.
                            b.charge(PATH_NODE_BYTES + path.id.len() as u64
                                + proof.result_sha256.len() as u64
                                + proof.path_geometry_sha256.len() as u64, 1)?;
                            let id = path.id.clone();
                            let value = (digest, proof.result_sha256.clone(),
                                proof.path_geometry_sha256.clone());
                            bytes += PATH_NODE_BYTES + id.capacity() as u64 + value.0.capacity() as u64
                                + value.1.capacity() as u64 + value.2.capacity() as u64;
                            if generated.insert(id, value).is_some() {
                                return Err(p::error("fill_provenance", "Duplicate generation/path identity."));
                            }
                        }
                        Ok((bytes, bytes))
                    })?;
                }
                Ok(((), retained))
            })?;
        }
        let retained = retained_paths(&generated);
        Ok((generated, retained))
    }).map_err(|e| fail(&e.code, e.message))
}

fn reserved_hash<T: Serialize>(
    value: &T,
    b: &mut p::WorkBudget,
) -> Result<String, LoweringFailure> {
    m::canonical_hash_bounded(value, b).map_err(|e| fail(&e.code, e.message))
}

/// Independent FS05 wall recipe. It never masquerades as FillGeneration:
/// the complete wall layer and every contact/outside fragment are replayed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallGeneration {
    pub object_id: String,
    pub layer_index: u32,
    pub section_policy: p::SectionPolicy,
    pub wall_policy: walls::WallPolicy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallProvenance {
    pub generation: WallGeneration,
    pub frozen_plan_sha256: String,
    pub wall_result_sha256: String,
    pub partition_sha256: String,
    pub wall_implementation_sha256: String,
    pub fill_implementation_sha256: String,
}

pub fn generate_contact_walls(
    frozen: &m::FrozenPlan,
    g: &WallGeneration,
    l: &d::Limits,
) -> Result<
    (
        walls::LayerWalls,
        fill::ContactPathPartition,
        WallProvenance,
    ),
    LoweringFailure,
> {
    let mut b = p::WorkBudget::new(&frozen.request().declaration().resources)
        .map_err(|e| fail(&e.code, e.message))?;
    generate_contact_walls_with_budget(frozen, g, l, &mut b)
}

pub fn generate_contact_walls_with_budget(
    frozen: &m::FrozenPlan,
    g: &WallGeneration,
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> Result<
    (
        walls::LayerWalls,
        fill::ContactPathPartition,
        WallProvenance,
    ),
    LoweringFailure,
> {
    let map = |e: p::PlanarError| fail(&e.code, e.message);
    b.metadata(g).map_err(map)?;
    let source =
        p::section_plan_source_with_policy(frozen, &g.wall_policy.accuracy, g.section_policy, b)
            .map_err(map)?;
    if source.sections().layer_policy.is_none() {
        return Err(fail(
            "wall_provenance",
            "Profile-bound source slabs are required.",
        ));
    }
    b.metadata(&(
        frozen.candidate().objects(),
        &frozen.request().declaration().features,
    ))
    .map_err(map)?;
    let (_, features) = d::manufacturing_bindings(frozen, l)?;
    let section = source
        .sections()
        .objects
        .iter()
        .flatten()
        .find(|s| s.object.id == g.object_id && s.slab.index == g.layer_index)
        .ok_or_else(|| fail("wall_provenance", "Selected source object/layer is absent."))?;
    let wall = walls::generate_layer_walls(section, &features, &g.wall_policy, b)
        .map_err(|e| fail(&e.code, e.message))?;
    // Keep all unrelated FS05 unresolved findings in the bound complete
    // LayerWalls product. This proof selects a bounded contact fragment, not
    // an eligibility grant for the entire wall layer or finished object.
    let partition = fill::partition_contact_wall_paths(
        &source,
        frozen,
        &wall,
        &g.wall_policy.accuracy,
        &features,
        b,
    )
    .map_err(map)?
    .ok_or_else(|| {
        fail(
            "wall_provenance",
            "Wall layer has no source-declared partial contact to partition.",
        )
    })?;
    let proof = WallProvenance {
        generation: g.clone(),
        frozen_plan_sha256: reserved_hash(frozen, b)?,
        wall_result_sha256: reserved_hash(&wall, b)?,
        partition_sha256: partition.sha256.clone(),
        wall_implementation_sha256: walls::implementation_identity(),
        fill_implementation_sha256: fill::implementation_identity(),
    };
    Ok((wall, partition, proof))
}

/// Bind the already generated whole wall layer inside native compose. Public
/// process verification still independently regenerates the layer and split.
pub(crate) fn bind_contact_wall_product(
    frozen: &m::FrozenPlan,
    generation: &WallGeneration,
    wall: &walls::LayerWalls,
    partition: &fill::ContactPathPartition,
    b: &mut p::WorkBudget,
) -> Result<WallProvenance, LoweringFailure> {
    if generation.object_id != wall.object_id
        || generation.layer_index != wall.slab.index
        || partition.manufacturing_request_sha256 != frozen.request_sha256()
        || partition.candidate_sha256 != frozen.candidate_sha256()
    {
        return Err(fail(
            "wall_provenance",
            "Generated wall/source/partition identity differs.",
        ));
    }
    let wall_hash = reserved_hash(wall, b)?;
    if partition.original_wall_sha256.as_deref() != Some(wall_hash.as_str()) {
        return Err(fail(
            "wall_provenance",
            "Partition does not bind the whole generated wall.",
        ));
    }
    b.metadata(&(generation, &partition.sha256))
        .map_err(|e| fail(&e.code, e.message))?;
    Ok(WallProvenance {
        generation: generation.clone(),
        frozen_plan_sha256: reserved_hash(frozen, b)?,
        wall_result_sha256: wall_hash,
        partition_sha256: partition.sha256.clone(),
        wall_implementation_sha256: walls::implementation_identity(),
        fill_implementation_sha256: fill::implementation_identity(),
    })
}

pub(super) fn replay_wall_proofs(
    intent: &d::DepositionPlan,
    proofs: &[WallProvenance],
    l: &d::Limits,
    b: &mut p::WorkBudget,
) -> Result<GeneratedPaths, LoweringFailure> {
    let frozen = intent.manufacturing.single()?;
    b.temporary(|b| {
        b.metadata(&proofs)?;
        let mut generated = GeneratedPaths::new();
        for supplied in proofs {
            b.checkpoint()?;
            let (wall, partition, actual) =
                generate_contact_walls_with_budget(frozen, &supplied.generation, l, b)
                    .map_err(planar_failure)?;
            if actual != *supplied
                || partition.original_wall_sha256.as_deref()
                    != Some(actual.wall_result_sha256.as_str())
            {
                return Err(p::error(
                    "wall_provenance",
                    "Replayed source wall and complete partition differ from supplied identity.",
                ));
            }
            fill::require_contact_partition_intent(&partition, intent, b)?;
            b.charge(0, wall.paths.len() as u64)?;
            for path in &partition.paths {
                // A wall fragment is selectable only when the complete bead
                // capsule remains inside its unchanged source contact box.
                // Every other fragment is still required in intent above.
                b.charge(0, partition.pieces.len() as u64 + 1)?;
                if !partition.pieces.iter().any(|piece| {
                    piece.path_id == path.id
                        && !piece.source_box_capsule_features.is_empty()
                        && piece
                            .source_box_capsule_features
                            .iter()
                            .all(|id| piece.complete_contact_features.contains(id))
                }) {
                    continue;
                }
                let digest = reserved_hash(path, b).map_err(planar_failure)?;
                b.charge(
                    PATH_NODE_BYTES
                        + path.id.len() as u64
                        + actual.wall_result_sha256.len() as u64
                        + actual.partition_sha256.len() as u64,
                    1,
                )?;
                let id = path.id.clone();
                let value = (
                    digest,
                    actual.wall_result_sha256.clone(),
                    actual.partition_sha256.clone(),
                );
                if generated.insert(id, value).is_some() {
                    return Err(p::error("wall_provenance", "Duplicate wall/path identity."));
                }
            }
        }
        let retained = retained_paths(&generated);
        Ok((generated, retained))
    })
    .map_err(|e| fail(&e.code, e.message))
}
