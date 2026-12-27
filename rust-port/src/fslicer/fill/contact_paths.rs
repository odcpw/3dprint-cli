//! Source-declared contact boundaries partition existing generated line material.
//! This does not generate extra material, qualify foundations or alter fill audits.
//! Generated fill and independently regenerated FS05 wall paths use the same
//! conservative material partition. A source selector alone grants no contact.
use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillPathPolicy {
    #[default]
    Original,
    DeclaredContacts,
}

/// A source wall is split at the bridge's *actual* accepted row band. Only
/// retained pieces enter deposition; owned pieces account for removed wall
/// material, which is not equal to the circular bridge-row material.
#[derive(Debug, Serialize)]
pub struct BridgeWallPiece {
    pub path_id: String,
    pub original_path_id: String,
    pub original_path_sha256: String,
    pub original_span: usize,
    pub start_fraction: f64,
    pub end_fraction: f64,
    pub retained_path_id: Option<String>,
    pub desired_volume_mm3: f64,
}

#[derive(Debug, Serialize)]
pub struct BridgeWallPartition {
    pub sha256: String,
    pub original_wall_sha256: String,
    pub bridge_generation_sha256: String,
    pub target_sha256: String,
    pub paths: Vec<d::NativePath>,
    pub pieces: Vec<BridgeWallPiece>,
    pub dependencies: Vec<d::Dependency>,
    pub original_wall_volume_mm3: f64,
    pub retained_wall_volume_mm3: f64,
    pub bridge_owned_wall_volume_mm3: f64,
    pub bridge_row_volume_mm3: f64,
    pub replacement_material_delta_mm3: f64,
}

// Return the closed portion of an axis-aligned source span lying within the
// original wall halfwidth of one accepted circular bridge row. Arithmetic is
// rounded inward, so a false positive cannot grant ownership at a tangent.
fn bridge_band_interval(
    pair: &[d::PointMm],
    row: &[d::PointMm],
    radius: f64,
    q: &p::Quantizer,
    quantum: f64,
) -> Option<[f64; 2]> {
    let k = axis(pair)?;
    let r = axis(row)?;
    if row[0].0[2] != pair[0].0[2] {
        return None;
    }
    let fixed = 1 - r;
    let offset = if k == r {
        (pair[0].0[fixed] - row[0].0[fixed]).abs()
    } else {
        let x = pair[0].0[r];
        (x - x.clamp(row[0].0[r].min(row[1].0[r]), row[0].0[r].max(row[1].0[r]))).abs()
    };
    if !offset.is_finite() || offset >= radius {
        return None;
    }
    let reach = (radius * radius - offset * offset).sqrt().next_down();
    let (lo, hi) = if k == r {
        (
            row[0].0[k].min(row[1].0[k]) - reach,
            row[0].0[k].max(row[1].0[k]) + reach,
        )
    } else {
        (row[0].0[k] - reach, row[0].0[k] + reach)
    };
    // Retire one source-grid tick at both ends to bound floating arithmetic
    // without introducing unrepresentable sub-ULP line fragments.
    let lt = (lo / quantum).ceil() + 1.;
    let ht = (hi / quantum).floor() - 1.;
    if !lt.is_finite() || !ht.is_finite() || lt >= ht || lt.abs() > 1e9 || ht.abs() > 1e9 {
        return None;
    }
    let lo = q.mm(lt as i64);
    let hi = q.mm(ht as i64);
    let delta = pair[1].0[k] - pair[0].0[k];
    let a = ((lo - pair[0].0[k]) / delta)
        .min((hi - pair[0].0[k]) / delta)
        .max(0.);
    let z = ((lo - pair[0].0[k]) / delta)
        .max((hi - pair[0].0[k]) / delta)
        .min(1.);
    (a.is_finite() && z.is_finite() && a < z).then_some([a, z])
}

/// Independently reproducible, complete FS05 wall partition. Polygon edges
/// supply exact target cuts; accepted bridge rows supply only locally backed
/// cuts. A row refusal can never remove an unsupported ordinary wall span.
pub(crate) fn partition_bridge_wall_paths(
    wall: &walls::LayerWalls,
    section: &p::LayerSection,
    target: &p::PolygonSet,
    bridge_paths: &[d::NativePath],
    bridge_generation_sha256: &str,
    features: &d::FeatureSet,
    accuracy: &AccuracyPolicy,
    b: &mut WorkBudget,
) -> p::Result<BridgeWallPartition> {
    b.checkpoint()?;
    let q = p::Quantizer::new(accuracy)?;
    if wall.object_id != section.object.id
        || wall.slab != section.slab
        || wall.source_sha256 != section.object.geometry.artifact.sha256
        || wall.section_sha256 != digest(section, b)?
    {
        return Err(p::error(
            "bridge_wall_source",
            "Wall does not bind the exact bridge source section",
        ));
    }
    target.validate(accuracy, b)?;
    let outside = target
        .boolean(&section.polygons, p::BooleanOp::Difference, accuracy, b)?
        .polygons;
    if !outside.regions.is_empty() {
        return Err(p::error(
            "bridge_wall_target",
            "Bridge target extends outside source section",
        ));
    }
    // This bounded ownership route currently proves exact interval cuts on
    // rectilinear target edges. Other source contours retain their wall paths
    // and need a separately reviewed exact polygon-line clipper.
    for ring in target.rings() {
        for (&a, &z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
            b.charge(0, 1)?;
            if a.x != z.x && a.y != z.y {
                return Err(p::error(
                    "bridge_wall_target_axis",
                    "Bridge wall ownership requires rectilinear target edges",
                ));
            }
        }
    }
    let original_wall_sha256 = digest(wall, b)?;
    let target_sha256 = digest(target, b)?;
    let key = digest(
        &(
            &original_wall_sha256,
            bridge_generation_sha256,
            &target_sha256,
        ),
        b,
    )?;
    b.metadata(&(&wall.paths, bridge_paths, target))?;
    reserve::<&d::NativePath>(bridge_paths.len(), b)?;
    let mut ordered_rows = bridge_paths.iter().collect::<Vec<_>>();
    b.charge(
        0,
        (ordered_rows.len() as u64).saturating_mul(ordered_rows.len().max(1).ilog2() as u64 + 1),
    )?;
    ordered_rows.sort_by(|a, z| a.id.cmp(&z.id));
    if ordered_rows.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err(p::error(
            "bridge_wall_row",
            "Accepted bridge row IDs repeat",
        ));
    }
    let edges = target
        .rings()
        .try_fold(0usize, |n, ring| n.checked_add(ring.points.len()))
        .ok_or_else(|| p::error("resource_budget", "Bridge target edge count overflow"))?;
    let cuts_per_span = edges
        .checked_mul(2)
        .and_then(|n| {
            bridge_paths
                .len()
                .checked_mul(2)
                .and_then(|r| n.checked_add(r))
        })
        .and_then(|n| n.checked_add(2))
        .ok_or_else(|| p::error("resource_budget", "Bridge wall cut count overflow"))?;
    let max_pieces = wall
        .paths
        .values()
        .try_fold(0usize, |n, path| {
            path.points
                .len()
                .saturating_sub(1)
                .checked_mul(cuts_per_span.saturating_sub(1))
                .and_then(|v| n.checked_add(v))
        })
        .ok_or_else(|| p::error("resource_budget", "Bridge wall piece count overflow"))?;
    reserve::<d::NativePath>(max_pieces, b)?;
    reserve::<BridgeWallPiece>(max_pieces, b)?;
    reserve::<d::Dependency>(max_pieces.saturating_add(wall.dependencies.len()), b)?;
    let mut result = BridgeWallPartition {
        sha256: String::new(),
        original_wall_sha256,
        bridge_generation_sha256: bridge_generation_sha256.into(),
        target_sha256,
        paths: Vec::with_capacity(max_pieces),
        pieces: Vec::with_capacity(max_pieces),
        dependencies: Vec::with_capacity(max_pieces.saturating_add(wall.dependencies.len())),
        original_wall_volume_mm3: 0.,
        retained_wall_volume_mm3: 0.,
        bridge_owned_wall_volume_mm3: 0.,
        bridge_row_volume_mm3: ordered_rows.iter().map(|p| p.desired_volume_mm3).sum(),
        replacement_material_delta_mm3: 0.,
    };
    for parent in wall.paths.values() {
        b.checkpoint()?;
        if parent.role != d::ExtrusionRole::Model
            || parent.object_id != wall.object_id
            || parent.points.len() < 2
            || parent.memberships.len() != parent.points.len() - 1
        {
            return Err(p::error("bridge_wall_path", "Invalid original wall path"));
        }
        let area = d::bead_area(&parent.bead).map_err(|e| p::error(&e.code, e.message))?;
        let parent_length: f64 = parent.points.windows(2).map(|v| length(v[0], v[1])).sum();
        if !same_volume(parent_length * area, parent.desired_volume_mm3) {
            return Err(p::error(
                "bridge_wall_volume",
                "Original wall line volume differs",
            ));
        }
        result.original_wall_volume_mm3 += parent.desired_volume_mm3;
        let parent_sha = digest(parent, b)?;
        let first_piece = result.pieces.len();
        let first_retained = result.paths.len();
        let mut allocated = 0.;
        for (span, pair) in parent.points.windows(2).enumerate() {
            let k = axis(pair).ok_or_else(|| {
                p::error(
                    "bridge_wall_axis",
                    "Bridge ownership requires axis-aligned source wall spans",
                )
            })?;
            let fixed = 1 - k;
            let line = q.tick(pair[0].0[fixed])?;
            if q.mm(line) != pair[0].0[fixed] {
                return Err(p::error(
                    "bridge_wall_axis",
                    "Wall line is not on the declared source grid",
                ));
            }
            let delta = pair[1].0[k] - pair[0].0[k];
            reserve::<f64>(cuts_per_span, b)?;
            reserve::<[f64; 2]>(bridge_paths.len(), b)?;
            let mut cuts = Vec::with_capacity(cuts_per_span);
            cuts.extend([0., 1.]);
            let mut bands = Vec::with_capacity(bridge_paths.len());
            for row in &ordered_rows {
                b.charge(0, row.points.len() as u64 + 1)?;
                if row.role != d::ExtrusionRole::Bridge
                    || row.object_id != wall.object_id
                    || row.stratum != parent.stratum
                    || row.points.len() != 2
                {
                    return Err(p::error(
                        "bridge_wall_row",
                        "Accepted bridge row differs from wall source slab",
                    ));
                }
                if let Some(interval) = bridge_band_interval(
                    pair,
                    &row.points,
                    parent.bead.width_mm / 2.,
                    &q,
                    accuracy.quantum_mm,
                ) {
                    cuts.extend(interval);
                    bands.push(interval);
                }
            }
            for ring in target.rings() {
                for (&a, &z) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                    b.charge(0, 1)?;
                    let (ak, zk, af, zf) = if k == 0 {
                        (a.x, z.x, a.y, z.y)
                    } else {
                        (a.y, z.y, a.x, z.x)
                    };
                    if af == zf {
                        if af == line {
                            for bound in [ak, zk] {
                                cuts.push((q.mm(bound) - pair[0].0[k]) / delta);
                            }
                        }
                    } else if line >= af.min(zf) && line <= af.max(zf) {
                        let crossing =
                            ak as f64 + (line - af) as f64 * (zk - ak) as f64 / (zf - af) as f64;
                        cuts.push((q.mm(crossing.round() as i64) - pair[0].0[k]) / delta);
                    }
                }
            }
            cuts.retain(|v| v.is_finite() && *v >= 0. && *v <= 1.);
            b.charge(0, (cuts.len() * cuts.len()) as u64)?;
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            for (part, interval) in cuts.windows(2).enumerate() {
                let at = |t: f64| {
                    let mut point = pair[0].0;
                    point[k] = pair[0].0[k] + t * delta;
                    d::PointMm(point)
                };
                let start = at(interval[0]);
                let end = at(interval[1]);
                let n = length(start, end);
                if n <= 0. || !n.is_finite() {
                    return Err(p::error(
                        "bridge_wall_numeric",
                        "Wall cut loses representable line material",
                    ));
                }
                let mid = at((interval[0] + interval[1]) / 2.);
                let in_target = target.contains_point(q.point([mid.0[0], mid.0[1]])?);
                let backed = bands
                    .iter()
                    .any(|band| interval[0] >= band[0] && interval[1] <= band[1]);
                let owned = in_target && backed;
                let volume = n * area;
                allocated += volume;
                b.charge(
                    (parent.id.len() * 2 + parent_sha.len() + key.len() + 256) as u64,
                    1,
                )?;
                let id = format!("{}:bridge:{}:{span}:{part}", parent.id, key);
                result.pieces.push(BridgeWallPiece {
                    path_id: id.clone(),
                    original_path_id: parent.id.clone(),
                    original_path_sha256: parent_sha.clone(),
                    original_span: span,
                    start_fraction: interval[0],
                    end_fraction: interval[1],
                    retained_path_id: (!owned).then(|| id.clone()),
                    desired_volume_mm3: volume,
                });
                if owned {
                    result.bridge_owned_wall_volume_mm3 += volume;
                } else {
                    let members = memberships(&[start, end], &parent.object_id, features, b)?;
                    let piece = d::NativePath {
                        id: id.clone(),
                        object_id: parent.object_id.clone(),
                        material_id: parent.material_id.clone(),
                        tool: parent.tool,
                        role: parent.role.clone(),
                        stratum: parent.stratum.clone(),
                        points: vec![start, end],
                        bead: parent.bead.clone(),
                        desired_volume_mm3: volume,
                        memberships: members,
                    };
                    if result.paths.len() > first_retained {
                        result.dependencies.push(d::Dependency {
                            before: result.paths.last().unwrap().id.clone(),
                            after: id.clone(),
                            reason: "source wall partition retains traversal".into(),
                        });
                    }
                    result.paths.push(piece);
                    result.retained_wall_volume_mm3 += volume;
                }
            }
        }
        if !same_volume(allocated, parent.desired_volume_mm3) {
            return Err(p::error(
                "bridge_wall_volume",
                "Wall partition lost original material",
            ));
        }
        // Adjust only binary representational remainder, as contact partition
        // does; do not transfer removed wall material to a bridge bead.
        let remainder = parent.desired_volume_mm3 - allocated;
        let last = result
            .pieces
            .last_mut()
            .ok_or_else(|| p::error("bridge_wall_volume", "Empty wall partition"))?;
        if !same_volume(last.desired_volume_mm3 + remainder, last.desired_volume_mm3)
            || last.desired_volume_mm3 + remainder <= 0.
        {
            return Err(p::error(
                "bridge_wall_volume",
                "Unrepresentable wall remainder",
            ));
        }
        last.desired_volume_mm3 += remainder;
        if let Some(id) = &last.retained_path_id {
            let path = result
                .paths
                .iter_mut()
                .rev()
                .find(|p| &p.id == id)
                .ok_or_else(|| {
                    p::error("bridge_wall_volume", "Retained remainder path is absent")
                })?;
            path.desired_volume_mm3 += remainder;
            result.retained_wall_volume_mm3 += remainder;
        } else {
            result.bridge_owned_wall_volume_mm3 += remainder;
        }
        if result.pieces.len() == first_piece {
            return Err(p::error("bridge_wall_volume", "Missing wall pieces"));
        }
    }
    for edge in &wall.dependencies {
        b.charge(0, result.pieces.len() as u64 + 1)?;
        let before = result.paths.iter().rev().find(|p| {
            result.pieces.iter().any(|v| {
                v.original_path_id == edge.before
                    && v.retained_path_id.as_deref() == Some(p.id.as_str())
            })
        });
        let after = result.paths.iter().find(|p| {
            result.pieces.iter().any(|v| {
                v.original_path_id == edge.after
                    && v.retained_path_id.as_deref() == Some(p.id.as_str())
            })
        });
        if let (Some(before), Some(after)) = (before, after) {
            result.dependencies.push(d::Dependency {
                before: before.id.clone(),
                after: after.id.clone(),
                reason: edge.reason.clone(),
            });
        }
    }
    if !same_volume(
        result.original_wall_volume_mm3,
        result.retained_wall_volume_mm3 + result.bridge_owned_wall_volume_mm3,
    ) {
        return Err(p::error(
            "bridge_wall_volume",
            "Retained and bridge-owned wall shares differ",
        ));
    }
    result.replacement_material_delta_mm3 =
        result.bridge_row_volume_mm3 - result.bridge_owned_wall_volume_mm3;
    result.sha256 = digest(&result, b)?;
    Ok(result)
}
#[derive(Debug, Serialize)]
pub struct ContactPathPiece {
    pub path_id: String,
    pub original_path_id: String,
    pub original_path_sha256: String,
    pub original_span: usize,
    pub start_fraction: f64,
    pub end_fraction: f64,
    pub complete_contact_features: Vec<String>,
    /// Nominal source-box containment only: the whole XY capsule lies within
    /// these unchanged source boxes.
    /// This is not actual deposited-pin coverage, rooting or process evidence.
    pub source_box_capsule_features: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct ContactPathPartition {
    pub sha256: String,
    pub manufacturing_request_sha256: String,
    pub candidate_sha256: String,
    pub contact_layer_recipe_sha256: String,
    pub original_fill_sha256: String,
    /// Present only for an independently regenerated complete wall layer.
    /// The legacy fill field stays empty on that branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_wall_sha256: Option<String>,
    /// Includes unchanged paths and every outside-contact piece; no crop.
    pub paths: Vec<d::NativePath>,
    pub pieces: Vec<ContactPathPiece>,
    /// Original traversal order only; this does not require FS07 adjacency.
    pub dependencies: Vec<d::Dependency>,
    pub original_desired_volume_mm3: f64,
    pub partitioned_desired_volume_mm3: f64,
}
enum OriginalProduct<'a> {
    Fill(&'a FillResult),
    Wall(&'a walls::LayerWalls),
}
fn digest<T: Serialize + ?Sized>(value: &T, b: &mut WorkBudget) -> p::Result<String> {
    m::canonical_hash_bounded(value, b)
}
fn length(a: d::PointMm, z: d::PointMm) -> f64 {
    (z.0[0] - a.0[0]).hypot(z.0[1] - a.0[1])
}
fn same_volume(a: f64, z: f64) -> bool {
    a.is_finite()
        && z.is_finite()
        && (a - z).abs() <= 64. * f64::EPSILON * a.abs().max(z.abs()).max(1.)
}
// Error-free TwoSum encloses the exact sum of finite binary coordinates.
// Round the source-box erosion inward; no geometric tolerance is introduced.
fn sum_bounds(a: f64, z: f64) -> [f64; 2] {
    let sum = a + z;
    let zv = sum - a;
    let error = (a - (sum - zv)) + (z - zv);
    [
        if error < 0. { sum.next_down() } else { sum },
        if error > 0. { sum.next_up() } else { sum },
    ]
}
fn inner_box(f: &d::FeatureSelector, radius: f64) -> Option<[[f64; 2]; 2]> {
    if !radius.is_finite() || radius <= 0. {
        return None;
    }
    let lo = std::array::from_fn(|k| sum_bounds(f.bounds.min.0[k], radius)[1]);
    let hi = std::array::from_fn(|k| sum_bounds(f.bounds.max.0[k], -radius)[0]);
    (0..2)
        .all(|k| lo[k].is_finite() && hi[k].is_finite() && lo[k] <= hi[k])
        .then_some([lo, hi])
}
fn axis(pair: &[d::PointMm]) -> Option<usize> {
    if pair[0].0[2] != pair[1].0[2] {
        return None;
    }
    match (pair[0].0[0] != pair[1].0[0], pair[0].0[1] != pair[1].0[1]) {
        (true, false) => Some(0),
        (false, true) => Some(1),
        _ => None,
    }
}
/// Additional construction only: the interval is inside the *unchanged* box
/// eroded by the actual round-bead radius. Diagonals keep original membership
/// cuts. No support polygon, virtual pin material or changed selector is made.
fn inner_interval(pair: &[d::PointMm], f: &d::FeatureSelector, radius: f64) -> Option<[f64; 2]> {
    let k = axis(pair)?;
    let [lo, hi] = inner_box(f, radius)?;
    let fixed = 1 - k;
    if pair[0].0[fixed] < lo[fixed]
        || pair[0].0[fixed] > hi[fixed]
        || pair[0].0[2] < f.bounds.min.0[2]
        || pair[0].0[2] > f.bounds.max.0[2]
    {
        return None;
    }
    let delta = pair[1].0[k] - pair[0].0[k];
    let a = (lo[k] - pair[0].0[k]) / delta;
    let z = (hi[k] - pair[0].0[k]) / delta;
    let start = a.min(z).max(0.);
    let end = a.max(z).min(1.);
    (start.is_finite() && end.is_finite() && start < end).then_some([start, end])
}
fn source_box_contains_capsule(pair: &[d::PointMm], f: &d::FeatureSelector, radius: f64) -> bool {
    let Some([lo, hi]) = inner_box(f, radius) else {
        return false;
    };
    axis(pair).is_some()
        && pair.iter().all(|point| {
            (0..2).all(|k| point.0[k] >= lo[k] && point.0[k] <= hi[k])
                && point.0[2] >= f.bounds.min.0[2]
                && point.0[2] <= f.bounds.max.0[2]
        })
}
fn needs_partition(
    path: &d::NativePath,
    contacts: &[&d::FeatureSelector],
    b: &mut WorkBudget,
) -> p::Result<bool> {
    b.charge(
        0,
        path.memberships
            .iter()
            .map(|s| s.len() as u64 + 1)
            .sum::<u64>()
            * (contacts.len() as u64 + 1),
    )?;
    if path.memberships.iter().flatten().any(|m| {
        contacts.iter().any(|f| f.id == m.feature_id)
            && (m.start_fraction != 0. || m.end_fraction != 1.)
    }) {
        return Ok(true);
    }
    for pair in path.points.windows(2) {
        b.charge(0, contacts.len() as u64 + 1)?;
        if contacts.iter().any(|f| {
            inner_interval(pair, f, path.bead.width_mm / 2.)
                .is_some_and(|cut| cut[0] > 0. || cut[1] < 1.)
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}
/// No source reads: authority is an immutable generated FS06 fill or FS05 wall
/// product paired with the same FS04 source sections.
/// FrozenPlan is used only for its same-identity transformed selector data;
/// neither a caller result/hash nor public SectionedPlan constructs authority.
/// Public purpose/contact replay recreates all inputs before entering here.
pub(crate) fn partition_contact_paths(
    source: &p::SourceSections,
    frozen: &m::FrozenPlan,
    original: &FillResult,
    features: &d::FeatureSet,
    b: &mut WorkBudget,
) -> p::Result<Option<ContactPathPartition>> {
    reserve::<&d::NativePath>(original.paths.len(), b)?;
    let paths = original.paths.iter().collect::<Vec<_>>();
    partition_generated_paths(
        source,
        frozen,
        &original.object_id,
        &original.slab,
        &original.source_sha256,
        &original.section_sha256,
        &original.policy.accuracy,
        &paths,
        OriginalProduct::Fill(original),
        features,
        b,
    )
}

/// Wall paths retain their original FS05 policy, level and source result.
/// All original paths, including outside-contact fragments, must enter intent.
pub(crate) fn partition_contact_wall_paths(
    source: &p::SourceSections,
    frozen: &m::FrozenPlan,
    original: &walls::LayerWalls,
    accuracy: &AccuracyPolicy,
    features: &d::FeatureSet,
    b: &mut WorkBudget,
) -> p::Result<Option<ContactPathPartition>> {
    reserve::<&d::NativePath>(original.paths.len(), b)?;
    let paths = original.paths.values().collect::<Vec<_>>();
    let mut result = partition_generated_paths(
        source,
        frozen,
        &original.object_id,
        &original.slab,
        &original.source_sha256,
        &original.section_sha256,
        accuracy,
        &paths,
        OriginalProduct::Wall(original),
        features,
        b,
    )?;
    if let Some(partition) = &mut result {
        // Retain FS05 inter-wall dependencies across complete fragment groups.
        reserve::<d::Dependency>(original.dependencies.len(), b)?;
        partition
            .dependencies
            .try_reserve(original.dependencies.len())
            .map_err(|_| p::error("resource_budget", "Wall contact dependencies exceed memory"))?;
        for edge in &original.dependencies {
            b.charge(0, partition.pieces.len() as u64 + 1)?;
            let first = partition
                .pieces
                .iter()
                .find(|p| p.original_path_id == edge.after)
                .map_or(edge.after.as_str(), |p| p.path_id.as_str());
            let last = partition
                .pieces
                .iter()
                .rev()
                .find(|p| p.original_path_id == edge.before)
                .map_or(edge.before.as_str(), |p| p.path_id.as_str());
            b.metadata(&(last, first, &edge.reason))?;
            partition.dependencies.push(d::Dependency {
                before: last.into(),
                after: first.into(),
                reason: edge.reason.clone(),
            });
        }
        partition.sha256.clear();
        let hash = digest(&*partition, b)?;
        partition.sha256 = hash;
    }
    Ok(result)
}

fn partition_generated_paths(
    source: &p::SourceSections,
    frozen: &m::FrozenPlan,
    object_id: &str,
    slab: &p::LayerSlab,
    source_sha256: &str,
    section_sha256: &str,
    accuracy: &AccuracyPolicy,
    original_paths: &[&d::NativePath],
    product: OriginalProduct<'_>,
    features: &d::FeatureSet,
    b: &mut WorkBudget,
) -> p::Result<Option<ContactPathPartition>> {
    b.checkpoint()?;
    let sections = source.sections();
    if sections.request_sha256 != frozen.request_sha256()
        || sections.candidate_sha256 != frozen.candidate_sha256()
        || *accuracy != sections.accuracy
    {
        return Err(p::error(
            "contact_partition_source",
            "Partition source/candidate/accuracy differs.",
        ));
    }
    let Some(recipe) = &sections.contact_layer_recipe else {
        return Ok(None);
    };
    b.charge(0, sections.objects.iter().map(|s| s.len() as u64).sum())?;
    let section = sections
        .objects
        .iter()
        .flatten()
        .find(|s| s.object.id == object_id && &s.slab == slab)
        .ok_or_else(|| {
            p::error(
                "contact_partition_source",
                "Generated paths are absent from the actual source stack.",
            )
        })?;
    if section.object.role != m::ObjectRole::FinishedModel {
        return Ok(None);
    }
    if source_sha256 != section.object.geometry.artifact.sha256
        || section_sha256 != digest(section, b)?
    {
        return Err(p::error(
            "contact_partition_source",
            "Generated path section/source binding differs.",
        ));
    }
    validate_features(section, features, b)?;
    reserve::<&d::FeatureSelector>(recipe.contacts.len(), b)?;
    let mut contacts = Vec::with_capacity(recipe.contacts.len());
    for contact in &recipe.contacts {
        b.charge(
            0,
            features.features.len() as u64 + contacts.len() as u64 + 1,
        )?;
        if contact.model_object_id != object_id || contact.model_bottom_tick != slab.bottom {
            continue;
        }
        if contact.model_geometry != section.object.geometry {
            return Err(p::error(
                "contact_partition_source",
                "Contact proof changes model geometry.",
            ));
        }
        let feature = features
            .features
            .iter()
            .find(|f| f.id == contact.model_feature.id)
            .ok_or_else(|| {
                p::error(
                    "contact_partition_feature",
                    "Declared model contact feature is absent.",
                )
            })?;
        b.charge(0, frozen.request().mapped_bounds().len() as u64)?;
        let mapped = frozen
            .request()
            .mapped_bounds()
            .iter()
            .find(|f| f.feature_id == feature.id)
            .ok_or_else(|| {
                p::error(
                    "contact_partition_feature",
                    "Source contact selector is absent.",
                )
            })?;
        let min = std::array::from_fn(|k| {
            mapped
                .plate_corners_mm
                .iter()
                .map(|x| x[k])
                .fold(f64::INFINITY, f64::min)
        });
        let max = std::array::from_fn(|k| {
            mapped
                .plate_corners_mm
                .iter()
                .map(|x| x[k])
                .fold(f64::NEG_INFINITY, f64::max)
        });
        if feature.object_id != object_id
            || feature.geometry_sha256 != source_sha256
            || feature.bounds.min.0 != min
            || feature.bounds.max.0 != max
            || mapped
                .plate_corners_mm
                .iter()
                .any(|x| (0..3).any(|k| x[k] != min[k] && x[k] != max[k]))
        {
            return Err(p::error(
                "contact_partition_feature",
                "Contact bounds differ from the exact source selector.",
            ));
        }
        if !contacts
            .iter()
            .any(|f: &&d::FeatureSelector| f.id == feature.id)
        {
            contacts.push(feature);
        }
    }
    if contacts.is_empty() {
        return Ok(None);
    }
    // Two original feature planes plus two inward source-box planes per
    // contact, in addition to the span endpoints. Each consecutive pair emits
    // one piece, including every outside/boundary piece.
    let cuts_per_span = contacts
        .len()
        .checked_mul(4)
        .and_then(|n| n.checked_add(2))
        .ok_or_else(|| p::error("resource_budget", "Contact cut count overflow"))?;
    let mut affected = false;
    let mut max_pieces = 0usize;
    for path in original_paths {
        affected |= needs_partition(path, &contacts, b)?;
        max_pieces = max_pieces
            .checked_add(
                path.points
                    .len()
                    .saturating_sub(1)
                    .checked_mul(cuts_per_span - 1)
                    .ok_or_else(|| p::error("resource_budget", "Contact split count overflow"))?,
            )
            .ok_or_else(|| p::error("resource_budget", "Contact split count overflow"))?;
    }
    if !affected {
        return Ok(None);
    }
    reserve::<d::NativePath>(max_pieces, b)?;
    reserve::<ContactPathPiece>(max_pieces, b)?;
    reserve::<d::Dependency>(max_pieces, b)?;
    let (original_fill_sha256, original_wall_sha256) = match product {
        OriginalProduct::Fill(fill) => (digest(fill, b)?, None),
        OriginalProduct::Wall(wall) => (String::new(), Some(digest(wall, b)?)),
    };
    let recipe_sha = digest(recipe, b)?;
    b.metadata(&(&sections.request_sha256, &sections.candidate_sha256))?;
    let mut result = ContactPathPartition {
        sha256: String::new(),
        manufacturing_request_sha256: sections.request_sha256.clone(),
        candidate_sha256: sections.candidate_sha256.clone(),
        contact_layer_recipe_sha256: recipe_sha,
        original_fill_sha256,
        original_wall_sha256,
        paths: Vec::with_capacity(max_pieces),
        pieces: Vec::with_capacity(max_pieces),
        dependencies: Vec::with_capacity(max_pieces),
        original_desired_volume_mm3: 0.,
        partitioned_desired_volume_mm3: 0.,
    };
    for path in original_paths {
        b.checkpoint()?;
        if path.object_id != object_id
            || path.role != d::ExtrusionRole::Model
            || path.points.len() < 2
            || path.memberships != memberships(&path.points, &path.object_id, features, b)?
        {
            return Err(p::error(
                "contact_partition_path",
                "Original fill path or membership differs.",
            ));
        }
        let split = needs_partition(path, &contacts, b)?;
        result.original_desired_volume_mm3 += path.desired_volume_mm3;
        if !split {
            b.metadata(path)?;
            result.paths.push(d::NativePath::clone(*path));
            result.partitioned_desired_volume_mm3 += path.desired_volume_mm3;
            continue;
        }
        let parent_sha = digest(path, b)?;
        let key = digest(
            &(
                &result.manufacturing_request_sha256,
                &result.candidate_sha256,
                &result.contact_layer_recipe_sha256,
                &parent_sha,
            ),
            b,
        )?;
        let area = d::bead_area(&path.bead).map_err(|e| p::error(&e.code, e.message))?;
        let parent_length: f64 = path.points.windows(2).map(|v| length(v[0], v[1])).sum();
        if !same_volume(parent_length * area, path.desired_volume_mm3) {
            return Err(p::error(
                "contact_partition_volume",
                "Original line volume is inconsistent.",
            ));
        }
        let first = result.paths.len();
        let mut allocated = 0.;
        for (span, pair) in path.points.windows(2).enumerate() {
            reserve::<f64>(cuts_per_span, b)?;
            let mut cuts = Vec::with_capacity(cuts_per_span);
            cuts.extend([0., 1.]);
            for member in &path.memberships[span] {
                b.charge(0, contacts.len() as u64 + 1)?;
                if contacts.iter().any(|f| f.id == member.feature_id) {
                    cuts.extend([member.start_fraction, member.end_fraction]);
                }
            }
            for f in &contacts {
                b.charge(0, 1)?;
                if let Some(inner) = inner_interval(pair, f, path.bead.width_mm / 2.) {
                    cuts.extend(inner);
                }
            }
            b.charge(0, (cuts.len() * cuts.len()) as u64)?;
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            let at = |t: f64| {
                if t == 0. {
                    return pair[0];
                }
                if t == 1. {
                    return pair[1];
                }
                let mut point =
                    std::array::from_fn(|k| pair[0].0[k] + t * (pair[1].0[k] - pair[0].0[k]));
                // Reuse the exact selected coordinate at a plane intersection;
                // avoid turning a full member into 0.999999... through cancellation.
                for f in &contacts {
                    for k in 0..3 {
                        let delta = pair[1].0[k] - pair[0].0[k];
                        if delta != 0. {
                            for bound in [f.bounds.min.0[k], f.bounds.max.0[k]] {
                                if (bound - pair[0].0[k]) / delta == t {
                                    point[k] = bound;
                                }
                            }
                        }
                    }
                }
                // For an actual axis-aligned span this substitutes only its
                // varying coordinate. The constant coordinate and source line
                // remain exact, including both outer fragments.
                if let Some(k) = axis(pair) {
                    for f in &contacts {
                        if inner_interval(pair, f, path.bead.width_mm / 2.).is_some() {
                            let bounds = inner_box(f, path.bead.width_mm / 2.).unwrap();
                            let delta = pair[1].0[k] - pair[0].0[k];
                            for bound in [bounds[0][k], bounds[1][k]] {
                                if (bound - pair[0].0[k]) / delta == t {
                                    point[k] = bound;
                                }
                            }
                        }
                    }
                }
                d::PointMm(point)
            };
            for (piece_index, interval) in cuts.windows(2).enumerate() {
                // Both endpoints inspect outer feature planes and inward box
                // planes for each contact. Charge those additional scans.
                b.charge(0, contacts.len() as u64 * 64 + 1)?;
                let start = at(interval[0]);
                let end = at(interval[1]);
                let n = length(start, end);
                if !n.is_finite() || n <= 0. {
                    return Err(p::error(
                        "contact_partition_numeric",
                        "A declared interval cannot be represented without losing line material.",
                    ));
                }
                let members = memberships(&[start, end], &path.object_id, features, b)?;
                reserve::<String>(contacts.len(), b)?;
                reserve::<String>(contacts.len(), b)?;
                let mut complete = Vec::with_capacity(contacts.len());
                let mut capsule_features = Vec::with_capacity(contacts.len());
                for f in &contacts {
                    b.charge(
                        0,
                        members[0].len() as u64 + path.memberships[span].len() as u64 + 1,
                    )?;
                    let original_member =
                        path.memberships[span].iter().find(|m| m.feature_id == f.id);
                    let inside = original_member.is_some_and(|m| {
                        interval[0] >= m.start_fraction && interval[1] <= m.end_fraction
                    });
                    let whole = members[0].iter().any(|m| {
                        m.feature_id == f.id && m.start_fraction == 0. && m.end_fraction == 1.
                    });
                    if inside != whole {
                        return Err(p::error(
                            "contact_partition_numeric",
                            "Exact contact boundary membership was not preserved.",
                        ));
                    }
                    if whole {
                        b.charge(f.id.len() as u64, 1)?;
                        complete.push(f.id.clone());
                        if source_box_contains_capsule(&[start, end], f, path.bead.width_mm / 2.) {
                            b.charge(f.id.len() as u64, 1)?;
                            capsule_features.push(f.id.clone());
                        }
                    }
                }
                b.metadata(path)?;
                b.charge(
                    (path.id.len() + key.len() + 96) as u64 * 4 + parent_sha.len() as u64,
                    1,
                )?;
                let id = format!("{}:contact:{}:{span}:{piece_index}", path.id, key);
                let volume = n * area;
                allocated += volume;
                let piece = d::NativePath {
                    id: id.clone(),
                    object_id: path.object_id.clone(),
                    material_id: path.material_id.clone(),
                    tool: path.tool,
                    role: path.role.clone(),
                    stratum: path.stratum.clone(),
                    points: vec![start, end],
                    bead: path.bead.clone(),
                    desired_volume_mm3: volume,
                    memberships: members,
                };
                if result.paths.len() > first {
                    let previous = &result.paths.last().unwrap().id;
                    b.metadata(&(previous, &id))?;
                    b.charge(64, 1)?;
                    result.dependencies.push(d::Dependency {
                        before: previous.clone(),
                        after: id.clone(),
                        reason: "source fill partition preserves span traversal".into(),
                    });
                }
                result.pieces.push(ContactPathPiece {
                    path_id: id,
                    original_path_id: path.id.clone(),
                    original_path_sha256: parent_sha.clone(),
                    original_span: span,
                    start_fraction: interval[0],
                    end_fraction: interval[1],
                    complete_contact_features: complete,
                    source_box_capsule_features: capsule_features,
                });
                result.paths.push(piece);
            }
        }
        if !same_volume(allocated, path.desired_volume_mm3) {
            return Err(p::error(
                "contact_partition_volume",
                "Partition changed the source line integral.",
            ));
        }
        // Assign only the representational remainder to the final fragment;
        // require the SAME existing FS02 cross-section integral tolerance.
        let last = result.paths.last_mut().unwrap();
        let adjusted = last.desired_volume_mm3 + (path.desired_volume_mm3 - allocated);
        if adjusted <= 0. || !same_volume(adjusted, last.desired_volume_mm3) {
            return Err(p::error(
                "contact_partition_volume",
                "Unrepresentable material remainder.",
            ));
        }
        last.desired_volume_mm3 = adjusted;
        let actual: f64 = result.paths[first..]
            .iter()
            .map(|p| p.desired_volume_mm3)
            .sum();
        if !same_volume(actual, path.desired_volume_mm3) {
            return Err(p::error(
                "contact_partition_volume",
                "Partition lost original material.",
            ));
        }
        result.partitioned_desired_volume_mm3 += actual;
    }
    if !same_volume(
        result.original_desired_volume_mm3,
        result.partitioned_desired_volume_mm3,
    ) {
        return Err(p::error(
            "contact_partition_volume",
            "Complete fill volume changed.",
        ));
    }
    // The wall branch adds mapped FS05 dependencies before sealing. Avoid a
    // throwaway whole-partition hash; the fill branch retains its old timing.
    if result.original_wall_sha256.is_none() {
        result.sha256 = digest(&result, b)?;
    }
    Ok(Some(result))
}

/// A partition recipe represents the WHOLE original path material. A partial
/// contact-only crop cannot retain this provenance, even if hashes are refreshed.
pub(crate) fn require_contact_partition_intent(
    partition: &ContactPathPartition,
    intent: &d::DepositionPlan,
    b: &mut WorkBudget,
) -> p::Result<()> {
    for path in &partition.paths {
        b.charge(
            0,
            path.points.len() as u64
                + path.memberships.iter().map(|m| m.len() as u64).sum::<u64>()
                + 1,
        )?;
        if intent.paths.get(&path.id) != Some(path) {
            return Err(p::error(
                "contact_partition_incomplete",
                format!("Missing/changed complete material fragment {}", path.id),
            ));
        }
    }
    for edge in &partition.dependencies {
        b.charge(0, intent.dependencies.len() as u64 + 1)?;
        if !intent.dependencies.contains(edge) {
            return Err(p::error(
                "contact_partition_order",
                "Missing original fragment traversal dependency.",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod inner_tests {
    use super::*;

    #[test]
    fn inner_interval_preserves_reversed_lines_and_refuses_empty_or_off_axis_claims() {
        let feature = d::FeatureSelector {
            id: "contact".into(),
            object_id: "model".into(),
            geometry_sha256: "source".into(),
            rule: d::CoverageRule::Region,
            bounds: d::BoundsMm {
                min: d::PointMm([112., 102., 5.9]),
                max: d::PointMm([114., 106., 6.8]),
            },
        };
        let forward = [
            d::PointMm([110., 104., 6.12]),
            d::PointMm([116., 104., 6.12]),
        ];
        let backward = [forward[1], forward[0]];
        let [lo, hi] = inner_box(&feature, 0.21).unwrap();
        assert!(lo[0] >= 112.21 && hi[0] <= 113.79);
        let a = inner_interval(&forward, &feature, 0.21).unwrap();
        let z = inner_interval(&backward, &feature, 0.21).unwrap();
        assert_eq!(a, [(lo[0] - 110.) / 6., (hi[0] - 110.) / 6.]);
        assert_eq!(z, [(hi[0] - 116.) / -6., (lo[0] - 116.) / -6.]);
        assert!(a[0] > 0. && a[1] < 1. && z[0] > 0. && z[1] < 1.);
        let inner = [
            d::PointMm([lo[0], 104., 6.12]),
            d::PointMm([hi[0], 104., 6.12]),
        ];
        assert!(source_box_contains_capsule(&inner, &feature, 0.21));
        let boundary = [d::PointMm([112., 104., 6.12]), inner[0]];
        assert!(!source_box_contains_capsule(&boundary, &feature, 0.21));
        // One representable coordinate beyond the conservative inner endpoint
        // cannot inherit its containment proof. No enlarged numerical tolerance.
        let outside = [d::PointMm([lo[0].next_down(), 104., 6.12]), inner[1]];
        assert!(!source_box_contains_capsule(&outside, &feature, 0.21));
        assert!(inner_interval(&forward, &feature, 1.01).is_none());
        let edge_row = [
            d::PointMm([110., 102.1, 6.12]),
            d::PointMm([116., 102.1, 6.12]),
        ];
        assert!(inner_interval(&edge_row, &feature, 0.21).is_none());
        let diagonal = [forward[0], d::PointMm([116., 104.1, 6.12])];
        assert!(inner_interval(&diagonal, &feature, 0.21).is_none());
        assert!(!source_box_contains_capsule(&diagonal, &feature, 0.21));
    }
}
