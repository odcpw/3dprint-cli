//! Bounded normalization of generated integer Boolean/offset output only.
//! Accepted source contours never enter this path. Exact contact decomposition
//! retains every edge and signed area; bounded endpoint insertion retains its
//! original generated walks and charges two ticks plus two union ticks per pass.
use super::{AccuracyPolicy, Point, PolygonSet, Quantizer, Result, Ring, WorkBudget, error};
use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct GeneratedTopology {
    /// Positional uncertainty added by generated-output normalization, in mm.
    pub added_error_bound_mm: f64,
    /// Exact integer contacts at which a generated closed walk was decomposed.
    /// This changes representation only; positive/negative signed areas survive.
    pub split_contacts: Vec<Point>,
    /// Existing vertices inserted into edges that contain them exactly.
    pub vertex_on_segment_contacts: Vec<Point>,
    /// Degenerate generated cycles carry no area but remain inspectable.
    pub zero_area_cycles: Vec<Ring>,
    /// Original generated walks retained before a bounded repeat Boolean
    /// composition of integer-rounding microcrossings. Never source contours.
    pub recomposed_walks: Vec<Vec<Ring>>,
    /// Generated endpoints inserted into another generated edge, with each
    /// insertion proven within two ticks of that original segment. Existing
    /// endpoints and every original walk remain unchanged in the record.
    pub snapped_contacts: Vec<GeneratedSnap>,
    /// Exact NonZero-equivalent winding changes on isolated generated rings.
    pub orientation_corrections: Vec<GeneratedOrientationCorrection>,
    /// Original generated walks participating in proved sibling-hole or
    /// island/containing-hole contacts; no edges or NonZero filling changed.
    pub exact_hole_contact_walks: Vec<Ring>,
    /// Bounded whole-group construction attempts. Successful attempts retain
    /// their own normalization records, associated with these exact path IDs.
    pub candidate_attempts: Vec<GeneratedCandidateAttempt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratedCandidateMethod {
    /// The bounded round-stroke primitive may use closed or open-chain
    /// construction. Complete paths use capsules when no round construction
    /// can be numerically certified, including after a memory admission decision.
    RoundStrokeWithCapsuleFallback,
    CardinalCapsules,
}

#[derive(Debug, Clone, Serialize)]
pub struct GeneratedCandidateAttempt {
    pub method: GeneratedCandidateMethod,
    pub path_ids: Vec<String>,
    pub failure: Option<super::PlanarError>,
    /// Present only after strict qualification of this complete group. Keeping
    /// this nested prevents corrections from being attributed to another group
    /// or to a failed candidate. The final layer has its own root record.
    pub normalization: Option<Box<GeneratedTopology>>,
}
impl GeneratedCandidateAttempt {
    pub(crate) fn retained_bytes(&self) -> Result<u64> {
        let mut bytes =
            (self.path_ids.capacity() as u64).checked_mul(std::mem::size_of::<String>() as u64);
        for id in &self.path_ids {
            bytes = bytes.and_then(|n| n.checked_add(id.capacity() as u64));
        }
        if let Some(failure) = &self.failure {
            bytes = bytes
                .and_then(|n| n.checked_add(failure.code.capacity() as u64))
                .and_then(|n| n.checked_add(failure.message.capacity() as u64))
                .and_then(|n| {
                    n.checked_add(failure.object_id.as_ref().map_or(0, |s| s.capacity()) as u64)
                })
                .and_then(|n| n.checked_add((failure.faces.capacity() as u64).checked_mul(8)?));
        }
        if let Some(normalization) = &self.normalization {
            let nested = normalization.retained_bytes()?;
            bytes = bytes
                .and_then(|n| n.checked_add(std::mem::size_of::<GeneratedTopology>() as u64))
                .and_then(|n| n.checked_add(nested));
        }
        bytes.ok_or_else(|| error("resource_budget", "Generated candidate capacity overflow"))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GeneratedSnap {
    pub edge: [Point; 2],
    pub endpoint: Point,
}

#[derive(Debug, Clone, Serialize)]
pub struct GeneratedOrientationCorrection {
    pub original: Ring,
    /// Exact signed integer areas are strings to preserve them in JSON readers.
    pub original_signed_area2_ticks: String,
    pub normalized_signed_area2_ticks: String,
    pub boundary_displacement_mm: f64,
    pub nonzero_filled_area_change_mm2: f64,
    pub domain_equivalence: &'static str,
}

impl GeneratedTopology {
    pub(crate) fn retained_bytes(&self) -> Result<u64> {
        let topology = self;
        fn add<T>(sum: u64, items: &Vec<T>) -> Result<u64> {
            (items.capacity() as u64)
                .checked_mul(std::mem::size_of::<T>() as u64)
                .and_then(|n| sum.checked_add(n))
                .ok_or_else(|| error("resource_budget", "Generated topology capacity overflow"))
        }
        fn rings(mut sum: u64, values: &Vec<Ring>) -> Result<u64> {
            sum = add(sum, values)?;
            for ring in values {
                sum = add(sum, &ring.points)?;
            }
            Ok(sum)
        }
        let mut bytes = add(0, &topology.candidate_attempts)?;
        for attempt in &topology.candidate_attempts {
            bytes = bytes
                .checked_add(attempt.retained_bytes()?)
                .ok_or_else(|| error("resource_budget", "Generated candidate capacity overflow"))?;
        }
        bytes = add(bytes, &topology.split_contacts)?;
        bytes = add(bytes, &topology.vertex_on_segment_contacts)?;
        bytes = add(bytes, &topology.snapped_contacts)?;
        bytes = add(bytes, &topology.orientation_corrections)?;
        for correction in &topology.orientation_corrections {
            bytes = add(bytes, &correction.original.points)?;
            bytes = bytes
                .checked_add(correction.original_signed_area2_ticks.capacity() as u64)
                .and_then(|n| {
                    n.checked_add(correction.normalized_signed_area2_ticks.capacity() as u64)
                })
                .ok_or_else(|| {
                    error("resource_budget", "Generated orientation capacity overflow")
                })?;
        }
        bytes = rings(bytes, &topology.zero_area_cycles)?;
        bytes = rings(bytes, &topology.exact_hole_contact_walks)?;
        bytes = add(bytes, &topology.recomposed_walks)?;
        for walks in &topology.recomposed_walks {
            bytes = rings(bytes, walks)?;
        }
        Ok(bytes)
    }
}
/// Finish generated backend walks with strict polygon validation. The caller
/// scopes the complete generating operation with `WorkBudget::temporary` and
/// retains both the polygon and `GeneratedTopology::retained_bytes()`. Broad
/// crossings, insufficient numeric allowance and unresolved output still fail.
pub(crate) fn normalize_generated_rings(
    rings: Vec<Ring>,
    accuracy: &AccuracyPolicy,
    mut err: f64,
    budget: &mut WorkBudget,
) -> Result<(PolygonSet, GeneratedTopology)> {
    let q = Quantizer::new(accuracy)?;
    if !err.is_finite() || err < 0. || err > accuracy.max_boundary_error_mm {
        return Err(error(
            "numeric_uncertainty",
            "Invalid inherited generated-output error bound",
        ));
    }
    let inherited_error_mm = err;
    err = err.max(q.rounding_bound_mm());
    for ring in &rings {
        budget.charge(0, ring.points.len() as u64)?;
        for point in &ring.points {
            q.check_point(*point)?;
        }
    }
    let (mut rings, mut topology) = split_generated_walks(rings, budget)?;
    // Integer Boolean output can retain very narrow crossing edge pairs after
    // intersection rounding. Compose their nonzero filled domain again, within
    // the existing error allowance, retaining every original generated walk.
    // Broad crossings and exhaustion still refuse; no source contour enters
    // this path and no small-loop area threshold authorizes deletion.
    for _ in 0..2 {
        let insertions = crossing_insertions(&rings, budget)?;
        if insertions.is_empty() {
            break;
        }
        // Two ticks for the bounded kink, then two for the pinned union.
        err += 4. * accuracy.quantum_mm;
        if err > accuracy.max_boundary_error_mm {
            return Err(error(
                "numeric_uncertainty",
                "Generated output recomposition exceeds its positional error allowance",
            ));
        }
        budget.metadata(&rings)?;
        let adjusted = insert_generated_nodes(&rings, &insertions, budget)?;
        let (adjusted, snapped_report) = split_generated_walks(adjusted, budget)?;
        topology
            .split_contacts
            .extend(snapped_report.split_contacts);
        topology
            .vertex_on_segment_contacts
            .extend(snapped_report.vertex_on_segment_contacts);
        topology
            .zero_area_cycles
            .extend(snapped_report.zero_area_cycles);
        let inputs: clipper2_rust::Paths64 = adjusted
            .iter()
            .map(|r| {
                r.points
                    .iter()
                    .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                    .collect()
            })
            .collect();
        let composed = PolygonSet::union_generated_paths(&inputs, accuracy, budget)?;
        budget.checkpoint()?;
        topology.recomposed_walks.push(rings);
        topology
            .snapped_contacts
            .extend(insertions.iter().map(|s| GeneratedSnap {
                edge: s.original,
                endpoint: s.point,
            }));
        let (next, report) = split_generated_walks(
            composed
                .into_iter()
                .map(|r| Ring {
                    points: r.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
                })
                .collect(),
            budget,
        )?;
        rings = next;
        topology.split_contacts.extend(report.split_contacts);
        topology
            .vertex_on_segment_contacts
            .extend(report.vertex_on_segment_contacts);
        topology.zero_area_cycles.extend(report.zero_area_cycles);
    }
    let mut validation = validate_generated_copy(&rings, accuracy, budget);
    if validation
        .as_ref()
        .is_err_and(|e| matches!(e.code.as_str(), "contour_orientation" | "touching_contours"))
    {
        topology.orientation_corrections = canonicalize_isolated_clockwise(&mut rings, budget)?;
        if !topology.orientation_corrections.is_empty() {
            validation = validate_generated_copy(&rings, accuracy, budget);
        }
    }
    let mut result = match validation {
        Ok(result) => result,
        Err(e) => {
            let witness = if matches!(e.code.as_str(), "contour_orientation" | "touching_contours")
            {
                // Geometry has already refused. Diagnostic allocation, work
                // exhaustion or cancellation must not replace that primary
                // failure with a different error code.
                orientation_witness(&rings, budget)
                    .unwrap_or_else(|failure| format!("unavailable ({})", failure.code))
            } else {
                String::new()
            };
            return Err(error(
                &e.code,
                format!(
                    "{} Generated-output exact split contacts: {:?}; orientation witness: {}",
                    e.message,
                    topology.split_contacts.iter().take(8).collect::<Vec<_>>(),
                    witness
                ),
            ));
        }
    };
    if !result.generated_hole_contacts.is_empty() {
        for ring in &rings {
            budget.charge(
                0,
                (ring.points.len() as u64)
                    .checked_mul(u64::from(result.generated_hole_contacts.len().max(1).ilog2()) + 1)
                    .ok_or_else(|| error("resource_budget", "Generated contact lookup overflow"))?,
            )?;
            if ring
                .points
                .iter()
                .any(|p| result.generated_hole_contacts.binary_search(p).is_ok())
            {
                budget.metadata(ring)?;
                budget.charge(128, 1)?;
                topology.exact_hole_contact_walks.push(ring.clone());
            }
        }
    }
    result.boundary_error_bound_mm = err;
    topology.added_error_bound_mm = err - inherited_error_mm;
    Ok((result, topology))
}

// Every speculative validation copy dies within this scope. Only a successful
// strict polygon product escapes and remains charged by its actual capacity.
fn validate_generated_copy(
    rings: &[Ring],
    accuracy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<PolygonSet> {
    budget.temporary(|budget| {
        let clone_bytes = rings.iter().try_fold(
            (rings.len() as u64)
                .checked_mul(std::mem::size_of::<Ring>() as u64)
                .ok_or_else(|| error("resource_budget", "Generated witness size overflow"))?,
            |sum, ring| {
                sum.checked_add(
                    (ring.points.len() as u64)
                        .checked_mul(std::mem::size_of::<Point>() as u64)
                        .ok_or_else(|| {
                            error("resource_budget", "Generated witness size overflow")
                        })?,
                )
                .ok_or_else(|| error("resource_budget", "Generated witness size overflow"))
            },
        )?;
        budget.charge(clone_bytes, rings.len() as u64)?;
        let result = PolygonSet::from_generated_rings(rings.to_vec(), accuracy, budget)?;
        let retained = result.retained_bytes()?;
        Ok((result, retained))
    })
}

// Both eligible strict failures occur after every ring passed self-validation.
// Contacts may have prevented containment/orientation validation from finishing,
// so the parent scan is only a candidate filter. Prove that each candidate's
// entire interior is disjoint from every other ring before reversing it. Its
// winding is then -1 solely in that interior; +1 fills exactly the same domain.
// Full strict validation still follows. No depth-based flipping is permitted.
fn canonicalize_isolated_clockwise(
    rings: &mut [Ring],
    budget: &mut WorkBudget,
) -> Result<Vec<GeneratedOrientationCorrection>> {
    let (areas, parents) = generated_containment(rings, budget)?;
    let mut corrections = Vec::new();
    for i in 0..rings.len() {
        budget.charge(0, 1)?;
        if areas[i] >= 0 || parents[i].is_some() {
            continue;
        }
        budget.charge(0, parents.len() as u64)?;
        if parents.contains(&Some(i)) {
            continue;
        }
        let mut disjoint = true;
        for j in 0..rings.len() {
            if i != j && !vertex_contact_disjoint(&rings[i], &rings[j], budget)? {
                disjoint = false;
                break;
            }
        }
        if !disjoint {
            continue;
        }
        budget.metadata(&rings[i])?;
        budget.charge(1024, 1)?;
        let after = areas[i]
            .checked_neg()
            .ok_or_else(|| error("numeric_overflow", "Orientation signed area overflow"))?;
        corrections.push(GeneratedOrientationCorrection {
            original: rings[i].clone(),
            original_signed_area2_ticks: areas[i].to_string(),
            normalized_signed_area2_ticks: after.to_string(),
            boundary_displacement_mm: 0.,
            nonzero_filled_area_change_mm2: 0.,
            domain_equivalence: "simple_childless_root: interior winding -1 to +1; exterior 0 unchanged",
        });
        rings[i].points.reverse();
    }
    Ok(corrections)
}

// Exact interior-disjointness for two simple generated rings. Contacts must be
// shared endpoints only: neither interior crossings nor coincident edge spans
// are admitted. Thus the winding relative to the other ring is constant on each
// open edge, and its exact midpoint decides the whole edge. Checking both ways
// also excludes containment (including child holes) and vertex-only crossings.
fn vertex_contact_disjoint(a: &Ring, b: &Ring, budget: &mut WorkBudget) -> Result<bool> {
    let bounds = |r: &Ring| {
        let mut lo = Point {
            x: i64::MAX,
            y: i64::MAX,
        };
        let mut hi = Point {
            x: i64::MIN,
            y: i64::MIN,
        };
        for p in &r.points {
            lo.x = lo.x.min(p.x);
            lo.y = lo.y.min(p.y);
            hi.x = hi.x.max(p.x);
            hi.y = hi.y.max(p.y);
        }
        (lo, hi)
    };
    budget.charge(0, a.points.len() as u64 + b.points.len() as u64)?;
    let (al, ah) = bounds(a);
    let (bl, bh) = bounds(b);
    if ah.x < bl.x || bh.x < al.x || ah.y < bl.y || bh.y < al.y {
        return Ok(true);
    }
    // Do not materialize edge copies; the local predicate uses exact i128
    // products over already range-checked coordinates.
    let on_segment = |p: Point, u: Point, v: Point| {
        super::polygon::orient(u, v, p) == 0
            && (u.x.min(v.x)..=u.x.max(v.x)).contains(&p.x)
            && (u.y.min(v.y)..=u.y.max(v.y)).contains(&p.y)
    };
    for (p, q) in a.points.iter().zip(a.points.iter().cycle().skip(1)) {
        for (r, s) in b.points.iter().zip(b.points.iter().cycle().skip(1)) {
            budget.charge(0, 1)?;
            if !super::polygon::touches(*p, *q, *r, *s) {
                continue;
            }
            let shared = (p == r || p == s || q == r || q == s)
                && ![(*p, *r, *s), (*q, *r, *s), (*r, *p, *q), (*s, *p, *q)]
                    .iter()
                    .any(|&(v, x, y)| v != x && v != y && on_segment(v, x, y))
                && !((p == r && q == s) || (p == s && q == r));
            if !shared {
                return Ok(false);
            }
        }
    }
    for (source, other) in [(a, b), (b, a)] {
        for (p, q) in source
            .points
            .iter()
            .zip(source.points.iter().cycle().skip(1))
        {
            if midpoint_side(other, *p, *q, budget)? != -1 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

// Every open edge needs its own witness here, not just the first non-boundary
// point sufficient after complete topology validation. Reuse the shared exact
// predicate and charge its traversal before calling it.
fn midpoint_side(ring: &Ring, p: Point, q: Point, budget: &mut WorkBudget) -> Result<i8> {
    budget.charge(0, ring.points.len() as u64)?;
    Ok(super::polygon::contains_edge_midpoint(ring, p, q))
}

// After contact failure this is a candidate filter, not a containment proof;
// vertex_contact_disjoint supplies that proof before any correction. The same
// exact winding scan also supplies the retained orientation-failure witness.
fn generated_containment(
    rings: &[Ring],
    budget: &mut WorkBudget,
) -> Result<(Vec<i128>, Vec<Option<usize>>)> {
    budget.temporary(|budget| {
        budget.charge(
            (rings.len() as u64).checked_mul(64).ok_or_else(|| {
                error(
                    "resource_budget",
                    "Generated containment allocation overflow",
                )
            })?,
            rings.len() as u64,
        )?;
        let points = rings.iter().try_fold(0u64, |n, r| {
            n.checked_add(r.points.len() as u64)
                .ok_or_else(|| error("resource_budget", "Generated containment work overflow"))
        })?;
        budget.charge(0, points)?;
        let areas = rings.iter().map(signed_area2).collect::<Result<Vec<_>>>()?;
        let mut parents: Vec<Option<usize>> = vec![None; rings.len()];
        let index = super::polygon::RingCandidateIndex::new(rings, budget)?;
        let mut candidates = Vec::new();
        candidates.try_reserve_exact(rings.len()).map_err(|_| {
            error(
                "resource_budget",
                "Generated containment query allocation failed",
            )
        })?;
        for i in 0..rings.len() {
            index.query(i, &mut candidates, budget)?;
            for &j in &candidates {
                budget.charge(0, 1)?;
                if i == j || areas[j].abs() <= areas[i].abs() {
                    continue;
                }
                // Only strictly disjoint closed bounds were pruned. Do not
                // require enclosure here: this is also a diagnostic/candidate
                // scan before cross-ring topology has necessarily qualified.
                let side = super::polygon::containment_side(&rings[i], &rings[j], budget)?;
                if side > 0 && parents[i].is_none_or(|parent| areas[j].abs() < areas[parent].abs())
                {
                    parents[i] = Some(j);
                }
            }
        }
        let retained = (areas.capacity() as u64)
            .checked_mul(std::mem::size_of::<i128>() as u64)
            .and_then(|n| {
                n.checked_add(
                    (parents.capacity() as u64)
                        .checked_mul(std::mem::size_of::<Option<usize>>() as u64)?,
                )
            })
            .ok_or_else(|| error("resource_budget", "Generated containment capacity overflow"))?;
        Ok(((areas, parents), retained))
    })
}

fn orientation_witness(rings: &[Ring], budget: &mut WorkBudget) -> Result<String> {
    let (areas, parents) = generated_containment(rings, budget)?;
    for i in 0..rings.len() {
        let mut chain = Vec::new();
        let mut parent = parents[i];
        while let Some(j) = parent {
            budget.charge(64, 1)?;
            chain.push(j);
            if chain.len() > rings.len() {
                return Err(error(
                    "containment_cycle",
                    "Generated witness containment cycle",
                ));
            }
            parent = parents[j];
        }
        if (chain.len() % 2 == 0) != (areas[i] > 0) {
            let witness = diagnostic_ring(&rings[i], budget)?;
            let ancestor_witnesses = chain
                .iter()
                .take(8)
                .map(|&j| {
                    let ring = diagnostic_ring(&rings[j], budget)?;
                    Ok(serde_json::json!({"ring_index":j,
                    "signed_area2_ticks":areas[j].to_string(),
                    "ring":ring["ring"],"ring_summary":ring["ring_summary"]}))
                })
                .collect::<Result<Vec<_>>>()?;
            let value = serde_json::json!({
                "ring_index": i,
                "signed_area2_ticks": areas[i].to_string(),
                "depth": chain.len(),
                "ring": witness["ring"],
                "ring_summary": witness["ring_summary"],
                "parents": ancestor_witnesses,
                "omitted_parent_count": chain.len().saturating_sub(8),
                "total_rings": rings.len(),
                "ccw_rings": areas.iter().filter(|&&area| area > 0).count(),
                "cw_rings": areas.iter().filter(|&&area| area < 0).count(),
            });
            return serde_json::to_string(&value)
                .map_err(|e| error("generated_witness", e.to_string()));
        }
    }
    Ok("exact containment scan found no depth/orientation mismatch".into())
}

// Failure diagnostics must not duplicate megabytes of ancestor geometry into
// an error string. Small rings remain exact; large rings are explicitly absent,
// with an ordered-coordinate hash and bounded samples for a reproducible lookup.
// These summaries never participate in geometry, containment or acceptance.
fn diagnostic_ring(ring: &Ring, budget: &mut WorkBudget) -> Result<serde_json::Value> {
    use sha2::{Digest, Sha256};
    budget.charge(128 * 1024, ring.points.len() as u64)?;
    let mut digest = Sha256::new();
    digest.update(b"fslicer/generated-witness/ring-points/le-i64/v1\0");
    digest.update((ring.points.len() as u64).to_le_bytes());
    let mut lo = [i64::MAX; 2];
    let mut hi = [i64::MIN; 2];
    for (i, p) in ring.points.iter().enumerate() {
        if i % 1024 == 0 {
            budget.checkpoint()?;
        }
        for (axis, v) in [p.x, p.y].into_iter().enumerate() {
            digest.update(v.to_le_bytes());
            lo[axis] = lo[axis].min(v);
            hi[axis] = hi[axis].max(v);
        }
    }
    let ordered_ticks_sha256: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(serde_json::json!({
        "ring": if ring.points.len() <= 64 { Some(ring) } else { None },
        "ring_summary": {
            "vertex_count":ring.points.len(),
            "coordinates_complete":ring.points.len() <= 64,
            "ordered_ticks_sha256":ordered_ticks_sha256,
            "hash_encoding":"fslicer/generated-witness/ring-points/le-i64/v1; NUL then u64 little-endian count then interleaved signed i64 little-endian x,y",
            "bounds_ticks": if ring.points.is_empty() { None } else { Some([lo,hi]) },
            "sample_vertices":&ring.points[..ring.points.len().min(8)]
        }
    }))
}

#[cfg(test)]
fn has_micro_crossing(rings: &[Ring], budget: &mut WorkBudget) -> Result<bool> {
    Ok(!crossing_insertions(rings, budget)?.is_empty())
}

#[derive(Clone, Copy)]
struct SnapInsertion {
    ring: usize,
    edge: usize,
    original: [Point; 2],
    point: Point,
}

fn crossing_insertions(rings: &[Ring], budget: &mut WorkBudget) -> Result<Vec<SnapInsertion>> {
    budget.temporary(|budget| {
        let insertions = crossing_insertions_inner(rings, budget)?;
        // The complete-set edge index has died; spare insertion slots still
        // escape and remain charged, including after deduplication.
        let retained = (insertions.capacity() as u64)
            .checked_mul(std::mem::size_of::<SnapInsertion>() as u64)
            .ok_or_else(|| error("resource_budget", "Generated insertion capacity overflow"))?;
        Ok((insertions, retained))
    })
}

fn crossing_insertions_inner(
    rings: &[Ring],
    budget: &mut WorkBudget,
) -> Result<Vec<SnapInsertion>> {
    let cross = |a: Point, b: Point, c: Point| {
        (b.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
            - (b.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
    };
    // A backend's different output rings can cross after integer intersection
    // rounding just as two edges of one walk can. Enumerate the whole generated
    // set, retaining ring/edge identity; source validation never uses this path.
    // Closed x/y bounds discard only impossible contacts. This linear-storage
    // sweep is work-metered even when many long edge boxes overlap.
    let n = rings.iter().try_fold(0usize, |sum, ring| {
        sum.checked_add(ring.points.len())
            .ok_or_else(|| error("resource_budget", "Generated edge count overflow"))
    })?;
    let bytes = (n as u64)
        .checked_mul(std::mem::size_of::<(usize, usize)>() as u64)
        .ok_or_else(|| error("resource_budget", "Generated edge index overflow"))?;
    let work = (n as u64)
        .checked_mul(u64::from(n.max(1).ilog2()) + 1)
        .ok_or_else(|| error("resource_budget", "Generated edge work overflow"))?;
    budget.charge(bytes, work)?;
    let mut edges = Vec::new();
    edges
        .try_reserve_exact(n)
        .map_err(|_| error("resource_budget", "Generated edge index allocation failed"))?;
    for (ri, ring) in rings.iter().enumerate() {
        edges.extend((0..ring.points.len()).map(|i| (ri, i)));
    }
    let endpoints = |ri: usize, i: usize| {
        let points = &rings[ri].points;
        (points[i], points[(i + 1) % points.len()])
    };
    edges.sort_unstable_by_key(|&(ri, i)| {
        let (a, b) = endpoints(ri, i);
        (a.x.min(b.x), ri, i)
    });
    budget.checkpoint()?;
    let mut insertions = Vec::new();
    for (ei, &(ri, i)) in edges.iter().enumerate() {
        budget.charge(0, 1)?;
        let (a, b) = endpoints(ri, i);
        for &(rj, j) in &edges[ei + 1..] {
            let (c, d) = endpoints(rj, j);
            if c.x.min(d.x) > a.x.max(b.x) {
                break;
            }
            budget.charge(0, 1)?;
            if a.y.min(b.y) > c.y.max(d.y) || c.y.min(d.y) > a.y.max(b.y) {
                continue;
            }
            let (ac, ad, ca, cb) = (
                cross(a, b, c),
                cross(a, b, d),
                cross(c, d, a),
                cross(c, d, b),
            );
            if ac == 0
                || ad == 0
                || ca == 0
                || cb == 0
                || ac.signum() == ad.signum()
                || ca.signum() == cb.signum()
            {
                continue;
            }
            // Admission is the bound on the polyline we actually create:
            // an existing endpoint must project strictly inside the receiving
            // segment and be within two ticks of it. Distant endpoints and
            // the distance along either edge to the exact crossing do not
            // bound this replacement; they must not veto a valid local kink.
            let ab2 = (b.x as i128 - a.x as i128).pow(2) + (b.y as i128 - a.y as i128).pow(2);
            let cd2 = (d.x as i128 - c.x as i128).pow(2) + (d.y as i128 - c.y as i128).pow(2);
            let within = |value: i128, length2: i128| {
                value
                    .checked_mul(value)
                    .is_some_and(|square| square <= 4 * length2)
            };
            let before = insertions.len();
            for (ring, edge, p, q, endpoint) in [
                (ri, i, a, b, c),
                (ri, i, a, b, d),
                (rj, j, c, d, a),
                (rj, j, c, d, b),
            ] {
                let vx = q.x as i128 - p.x as i128;
                let vy = q.y as i128 - p.y as i128;
                let length2 = vx * vx + vy * vy;
                let projection = (endpoint.x as i128 - p.x as i128) * vx
                    + (endpoint.y as i128 - p.y as i128) * vy;
                // Strictly interior projection prevents extending an edge;
                // ordered insertions give a Hausdorff bound of two ticks
                // for the complete replacement polyline, not just samples.
                if projection > 0 && projection < length2 && within(cross(p, q, endpoint), length2)
                {
                    budget.charge(256, 1)?;
                    insertions.push(SnapInsertion {
                        ring,
                        edge,
                        original: [p, q],
                        point: endpoint,
                    });
                }
            }
            if insertions.len() == before {
                return Err(error(
                    if ri == rj {
                        "self_intersecting_contour"
                    } else {
                        "touching_contours"
                    },
                    format!(
                        "Generated crossing rings {ri}/{rj} edges {i}/{j}: {:?}->{:?} / {:?}->{:?} has no existing endpoint within two ticks of an interior segment projection; squared cross products {:?}, squared line lengths [{ab2}, {ab2}, {cd2}, {cd2}]",
                        a,
                        b,
                        c,
                        d,
                        [ac, ad, ca, cb].map(|v| v.checked_mul(v))
                    ),
                ));
            }
        }
    }
    budget.charge(
        0,
        (insertions.len() as u64)
            .checked_mul(u64::from(insertions.len().max(1).ilog2()) + 1)
            .ok_or_else(|| error("resource_budget", "Generated insertion sort work overflow"))?,
    )?;
    insertions.sort_unstable_by_key(|s| (s.ring, s.edge, s.point));
    insertions.dedup_by_key(|s| (s.ring, s.edge, s.point));
    budget.checkpoint()?;
    Ok(insertions)
}

fn insert_generated_nodes(
    rings: &[Ring],
    insertions: &[SnapInsertion],
    budget: &mut WorkBudget,
) -> Result<Vec<Ring>> {
    budget.metadata(&rings)?;
    budget.charge(insertions.len() as u64 * 128, insertions.len() as u64)?;
    let mut output = Vec::with_capacity(rings.len());
    let mut cursor = 0;
    for (ri, ring) in rings.iter().enumerate() {
        let mut points = Vec::new();
        for (ei, &a) in ring.points.iter().enumerate() {
            points.push(a);
            let b = ring.points[(ei + 1) % ring.points.len()];
            let first = cursor;
            while cursor < insertions.len()
                && (insertions[cursor].ring, insertions[cursor].edge) == (ri, ei)
            {
                cursor += 1;
            }
            let mut added: Vec<_> = insertions[first..cursor].iter().map(|s| s.point).collect();
            added.sort_unstable_by_key(|p| {
                (p.x as i128 - a.x as i128) * (b.x as i128 - a.x as i128)
                    + (p.y as i128 - a.y as i128) * (b.y as i128 - a.y as i128)
            });
            points.extend(added);
        }
        output.push(Ring { points });
    }
    if cursor != insertions.len() {
        return Err(error(
            "generated_topology",
            "Generated insertion lost its edge identity",
        ));
    }
    Ok(output)
}

// For a proper crossing, signed side values at the edge endpoints have
// opposite signs. Its nearer endpoint is a fraction min(|side|)/sum(|side|)
// of the edge length from the exact rational intersection. Compare its squared
// distance with 4 ticks² without floating arithmetic or overflow-prone products.
#[cfg(test)]
fn intersection_near_endpoint(side_a: i128, side_b: i128, length2: i128) -> Result<bool> {
    if side_a == 0 || side_b == 0 || side_a.signum() == side_b.signum() || length2 <= 0 {
        return Ok(false);
    }
    let a = side_a.unsigned_abs();
    let b = side_b.unsigned_abs();
    let sum = a
        .checked_add(b)
        .ok_or_else(|| error("numeric_overflow", "Crossing parameter sum overflow"))?;
    let near = a.min(b);
    let numerator = near
        .checked_mul(near)
        .ok_or_else(|| error("numeric_overflow", "Crossing parameter square overflow"))?;
    let denominator = sum
        .checked_mul(sum)
        .ok_or_else(|| error("numeric_overflow", "Crossing denominator square overflow"))?;
    Ok(ratio_le(numerator, denominator, 4, length2 as u128))
}

// Continued-fraction comparison keeps every intermediate in u128. Inverting
// the positive remainders reverses order; no multiplied cross products occur.
#[cfg(test)]
fn ratio_le(mut a: u128, mut b: u128, mut c: u128, mut d: u128) -> bool {
    let mut reversed = false;
    loop {
        let (left, right) = (a / b, c / d);
        if left != right {
            return if reversed { left > right } else { left < right };
        }
        let (left, right) = (a % b, c % d);
        if left == 0 || right == 0 {
            return if reversed {
                left >= right
            } else {
                left <= right
            };
        }
        (a, b) = (b, left);
        (c, d) = (d, right);
        reversed = !reversed;
    }
}

fn signed_area2(ring: &Ring) -> Result<i128> {
    ring.points
        .iter()
        .zip(ring.points.iter().cycle().skip(1))
        .try_fold(0i128, |sum, (a, b)| {
            sum.checked_add(a.x as i128 * b.y as i128 - a.y as i128 * b.x as i128)
                .ok_or_else(|| error("numeric_overflow", "Generated signed area overflow"))
        })
}
// Clipper's regularized union may encode two cycles in one closed walk through
// an exact repeated vertex. Splitting at that same vertex preserves every edge
// and signed area; unlike a geometric repair it moves/invents no coordinate.
pub(crate) fn split_generated_walks(
    pending: Vec<Ring>,
    budget: &mut WorkBudget,
) -> Result<(Vec<Ring>, GeneratedTopology)> {
    budget.temporary(|budget| {
        // Empty generated cycles are retained too. Their point-based inner
        // allowance is zero, so cover the minimum four Ring header slots per
        // empty input before any output Vec can grow.
        let empty = pending.iter().filter(|ring| ring.points.is_empty()).count() as u64;
        budget.charge(
            empty
                .checked_mul(4 * std::mem::size_of::<Ring>() as u64)
                .ok_or_else(|| {
                    error("resource_budget", "Generated empty-cycle capacity overflow")
                })?,
            0,
        )?;
        let (rings, topology) = split_generated_walks_inner(pending, budget)?;
        // Noding clones, per-pop maps and replaced walks have died. Keep every
        // returned ring and every topology field, using capacities rather than
        // lengths; the original peak reservations and work are unchanged.
        let retained = generated_ring_capacity(&rings)?
            .checked_add(topology.retained_bytes()?)
            .ok_or_else(|| error("resource_budget", "Generated split capacity overflow"))?;
        Ok(((rings, topology), retained))
    })
}

fn generated_ring_capacity(rings: &Vec<Ring>) -> Result<u64> {
    let headers = (rings.capacity() as u64)
        .checked_mul(std::mem::size_of::<Ring>() as u64)
        .ok_or_else(|| error("resource_budget", "Generated ring capacity overflow"))?;
    rings.iter().try_fold(headers, |sum, ring| {
        (ring.points.capacity() as u64)
            .checked_mul(std::mem::size_of::<Point>() as u64)
            .and_then(|points| sum.checked_add(points))
            .ok_or_else(|| error("resource_budget", "Generated ring capacity overflow"))
    })
}

fn split_generated_walks_inner(
    mut pending: Vec<Ring>,
    budget: &mut WorkBudget,
) -> Result<(Vec<Ring>, GeneratedTopology)> {
    let before = pending.iter().try_fold(0i128, |n, r| {
        n.checked_add(signed_area2(r)?)
            .ok_or_else(|| error("numeric_overflow", "Generated area sum overflow"))
    })?;
    let mut rings = Vec::new();
    let mut topology = GeneratedTopology::default();
    for ring in &mut pending {
        *ring = node_existing_vertices(ring, &mut topology, budget)?;
    }
    while let Some(ring) = pending.pop() {
        budget.charge(ring.points.len() as u64 * 64, ring.points.len() as u64)?;
        let mut seen = std::collections::BTreeMap::new();
        let mut split = None;
        for (i, p) in ring.points.iter().enumerate() {
            if let Some(j) = seen.insert(*p, i) {
                split = Some((j, i, *p));
                break;
            }
        }
        if let Some((a, b, point)) = split {
            topology.split_contacts.push(point);
            pending.push(Ring {
                points: ring.points[a..b].to_vec(),
            });
            let points = ring.points[..a]
                .iter()
                .chain(&ring.points[b..])
                .copied()
                .collect();
            pending.push(Ring { points });
        } else if signed_area2(&ring)? == 0 {
            // Zero signed area alone can also mean a crossing figure-eight.
            // Only a genuinely collinear cycle is a zero-area representation.
            let collinear = ring.points.first().is_none_or(|a| {
                ring.points.iter().find(|b| *b != a).is_none_or(|b| {
                    ring.points.iter().all(|c| {
                        (b.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
                            == (b.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
                    })
                })
            });
            if !collinear {
                return Err(error(
                    "self_intersecting_contour",
                    "Non-collinear zero-area generated cycle cannot be discarded",
                ));
            }
            topology.zero_area_cycles.push(ring);
        } else {
            rings.push(ring);
        }
    }
    let after = rings
        .iter()
        .chain(&topology.zero_area_cycles)
        .try_fold(0i128, |n, r| {
            n.checked_add(signed_area2(r)?)
                .ok_or_else(|| error("numeric_overflow", "Generated area sum overflow"))
        })?;
    if before != after {
        return Err(error(
            "generated_topology",
            "Exact contour decomposition changed signed area",
        ));
    }
    Ok((rings, topology))
}

fn node_existing_vertices(
    ring: &Ring,
    topology: &mut GeneratedTopology,
    budget: &mut WorkBudget,
) -> Result<Ring> {
    let n = ring.points.len() as u64;
    budget.charge(
        n.checked_mul(96)
            .ok_or_else(|| error("resource_budget", "Generated node allocation overflow"))?,
        n * (n + 1).ilog2() as u64,
    )?;
    let mut vertices = ring.points.clone();
    vertices.sort();
    vertices.dedup();
    let mut points = Vec::new();
    for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
        points.push(*a);
        let first = vertices.partition_point(|p| p.x < a.x.min(b.x));
        let end = vertices.partition_point(|p| p.x <= a.x.max(b.x));
        let mut interior = Vec::new();
        for p in &vertices[first..end] {
            budget.charge(0, 1)?;
            if p == a || p == b || p.y < a.y.min(b.y) || p.y > a.y.max(b.y) {
                continue;
            }
            if (b.x as i128 - a.x as i128) * (p.y as i128 - a.y as i128)
                != (b.y as i128 - a.y as i128) * (p.x as i128 - a.x as i128)
            {
                continue;
            }
            budget.charge(64, 1)?;
            interior.push(*p);
        }
        interior.sort_by_key(|p| {
            (p.x as i128 - a.x as i128) * (b.x as i128 - a.x as i128)
                + (p.y as i128 - a.y as i128) * (b.y as i128 - a.y as i128)
        });
        topology
            .vertex_on_segment_contacts
            .extend(interior.iter().copied());
        points.extend(interior);
    }
    let result = Ring { points };
    if signed_area2(&result)? != signed_area2(ring)? {
        return Err(error(
            "generated_topology",
            "Exact edge noding changed signed area",
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn b() -> WorkBudget {
        WorkBudget::new(&crate::manufacturing::ResourceBudget {
            memory_bytes: 1024 * 1024,
            wall_time_seconds: 5,
            max_candidates: 1,
            max_input_bytes: 1024,
        })
        .unwrap()
    }

    #[test]
    fn split_scope_releases_scratch_and_retains_all_geometry_records() {
        let ring = |points: &[(i64, i64)]| Ring {
            points: points.iter().map(|&(x, y)| Point { x, y }).collect(),
        };
        let input = vec![
            ring(&[
                (0, 0),
                (2, 0),
                (2, 2),
                (4, 2),
                (4, 4),
                (2, 4),
                (2, 2),
                (0, 2),
            ]),
            ring(&[(0, 0), (2, 0), (3, 0), (2, 0), (2, 2), (0, 2)]),
            ring(&[(10, 0), (16, 0), (16, 6), (13, 3), (13, 0), (10, 3)]),
            ring(&[]),
        ];
        // Independently: joined squares have area 8, the spurred square 4,
        // and the noded lobe 18. Collinear/empty records carry zero area.
        let expected = split_generated_walks_inner(input.clone(), &mut b()).unwrap();
        let mut budget = b();
        let (rings, topology) = split_generated_walks(input, &mut budget).unwrap();
        assert_eq!(rings, expected.0);
        assert_eq!(
            serde_json::to_value(&topology).unwrap(),
            serde_json::to_value(&expected.1).unwrap()
        );
        assert_eq!(rings.len(), 5);
        assert_eq!(
            rings.iter().map(|r| signed_area2(r).unwrap()).sum::<i128>(),
            60
        );
        assert_eq!(topology.split_contacts.len(), 3);
        assert_eq!(
            topology.vertex_on_segment_contacts,
            vec![Point { x: 13, y: 0 }]
        );
        assert_eq!(topology.zero_area_cycles.len(), 2);
        assert!(
            topology
                .zero_area_cycles
                .iter()
                .any(|r| r.points.is_empty())
        );
        assert!(
            topology
                .zero_area_cycles
                .iter()
                .all(|r| signed_area2(r).unwrap() == 0)
        );
        assert!(topology.recomposed_walks.is_empty());
        assert!(topology.snapped_contacts.is_empty());
        assert!(topology.orientation_corrections.is_empty());
        assert_eq!(topology.added_error_bound_mm, 0.);

        assert_eq!(rings.len() + topology.zero_area_cycles.len(), 7);

        // An empty-only input still retains its cycle header. A point-only
        // allowance would reserve zero and reject this valid topology record.
        let mut empty_budget = b();
        let (empty, report) = split_generated_walks(vec![ring(&[])], &mut empty_budget).unwrap();
        assert!(empty.is_empty());
        assert_eq!(report.zero_area_cycles.len(), 1);
        assert!(report.zero_area_cycles[0].points.is_empty());
    }

    #[test]
    fn crossing_scope_releases_edge_indexes_and_retains_insertions() {
        // Retained near-parallel generated crossing: both existing endpoints
        // lie within two ticks of the other edge; no coordinate is invented.
        let point = |x, y| Point { x, y };
        let (a, b, c, d) = (
            point(108085, 336596),
            point(98624, 355393),
            point(98718, 355208),
            point(107709, 337343),
        );
        let input = vec![Ring {
            points: vec![a, b, c, d],
        }];
        let tuples = |values: &[SnapInsertion]| {
            values
                .iter()
                .map(|s| (s.ring, s.edge, s.original, s.point))
                .collect::<Vec<_>>()
        };
        let expected = crossing_insertions_inner(&input, &mut self::b()).unwrap();
        let mut budget = self::b();
        let insertions = crossing_insertions(&input, &mut budget).unwrap();
        assert_eq!(tuples(&insertions), tuples(&expected));
        assert_eq!(
            tuples(&insertions),
            vec![(0, 0, [a, b], c), (0, 0, [a, b], d)]
        );
        assert_eq!(input[0].points, vec![a, b, c, d]);
        assert_eq!(insertions.len(), 2);
    }

    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/fslicer/planar/cross-ring-regression.rs"));

    #[test]
    fn cross_ring_broad_intersections_and_exhaustion_remain_explicit_failures() {
        let ring = |points: &[(i64, i64)]| Ring {
            points: points.iter().map(|&(x, y)| Point { x, y }).collect(),
        };
        let input = vec![
            ring(&[(0, 0), (100, 0), (100, 100), (0, 100)]),
            ring(&[(50, 50), (150, 50), (150, 150), (50, 150)]),
        ];
        let saved = input.clone();
        let failure = crossing_insertions(&input, &mut b()).err().unwrap();
        assert_eq!(failure.code, "touching_contours");
        assert!(
            failure
                .message
                .contains("no existing endpoint within two ticks")
        );
        assert_eq!(
            normalize_generated_rings(input.clone(), &AccuracyPolicy::default(), 0.001, &mut b())
                .unwrap_err()
                .code,
            "touching_contours"
        );
        assert_eq!(input, saved);
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(
            crossing_insertions(&input, &mut cancelled)
                .err()
                .unwrap()
                .code,
            "cancelled"
        );
        assert_eq!(input, saved);
    }

    #[test]
    fn normalization_scopes_preserve_errors_cancellation_and_consumed_work() {
        let crossing = Ring {
            points: [(0, 0), (100, 100), (0, 100), (100, 0)]
                .map(|(x, y)| Point { x, y })
                .to_vec(),
        };
        for split in [false, true] {
            let mut budget = b();
            let failure = if split {
                split_generated_walks(vec![crossing.clone()], &mut budget).unwrap_err()
            } else {
                crossing_insertions(&[crossing.clone()], &mut budget)
                    .err()
                    .unwrap()
            };
            assert_eq!(failure.code, "self_intersecting_contour");

            let mut cancelled = b();
            cancelled.cancel();
            let failure = if split {
                split_generated_walks(vec![crossing.clone()], &mut cancelled).unwrap_err()
            } else {
                crossing_insertions(&[crossing.clone()], &mut cancelled)
                    .err()
                    .unwrap()
            };
            assert_eq!(failure.code, "cancelled");
            assert_eq!(cancelled.checkpoint().unwrap_err().code, "cancelled");
        }
    }

    #[test]
    fn generated_orientation_witness_distinguishes_isolated_and_nested_winding() {
        let pt = |x, y| Point { x, y };
        let cw = Ring {
            points: vec![pt(0, 0), pt(0, 100), pt(100, 100), pt(100, 0)],
        };
        let alone = orientation_witness(std::slice::from_ref(&cw), &mut b()).unwrap();
        let alone: serde_json::Value = serde_json::from_str(&alone).unwrap();
        assert_eq!(alone["depth"], 0);
        assert_eq!(alone["signed_area2_ticks"], "-20000");
        assert_eq!(alone["cw_rings"], 1);
        assert_eq!(alone["ccw_rings"], 0);
        assert_eq!(alone["ring"], serde_json::to_value(&cw).unwrap());
        assert!(alone["parents"].as_array().unwrap().is_empty());
        // Isolated generated CW output is now canonicalized by exact NonZero
        // equivalence. The source API still rejects precisely the same bytes.
        let accuracy = AccuracyPolicy::default();
        let (canonical, report) =
            normalize_generated_rings(vec![cw.clone()], &accuracy, 0.001, &mut b()).unwrap();
        assert_eq!(report.orientation_corrections.len(), 1);
        assert_eq!(report.orientation_corrections[0].original, cw);
        assert!(canonical.contains_point(pt(50, 50)));
        assert!(
            (canonical.area_mm2(&accuracy).unwrap() - 10000. * accuracy.quantum_mm.powi(2)).abs()
                < 1e-15
        );
        assert_eq!(
            PolygonSet::from_rings(vec![cw.clone()], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "contour_orientation"
        );
        let mut outer = cw.clone();
        outer.points.reverse();
        let inner = Ring {
            points: vec![pt(20, 20), pt(80, 20), pt(80, 80), pt(20, 80)],
        };
        let nested = orientation_witness(&[outer.clone(), inner.clone()], &mut b()).unwrap();
        let nested: serde_json::Value = serde_json::from_str(&nested).unwrap();
        assert_eq!(nested["depth"], 1);
        assert_eq!(nested["ring"], serde_json::to_value(&inner).unwrap());
        assert_eq!(
            nested["parents"][0]["ring"],
            serde_json::to_value(&outer).unwrap()
        );
        assert_eq!(nested["signed_area2_ticks"], "7200");
        assert_eq!(nested["ccw_rings"], 2);
        assert_eq!(nested["cw_rings"], 0);
        assert_eq!(
            normalize_generated_rings(
                vec![outer, inner],
                &AccuracyPolicy::default(),
                0.001,
                &mut b()
            )
            .unwrap_err()
            .code,
            "contour_orientation"
        );
    }

    #[test]
    fn large_failure_witness_is_bounded_and_never_presents_samples_as_a_complete_ring() {
        let points = (0..1000)
            .map(|x| Point { x, y: 0 })
            .chain((0..1000).map(|y| Point { x: 1000, y }))
            .chain((1..=1000).rev().map(|x| Point { x, y: 1000 }))
            .chain((1..=1000).rev().map(|y| Point { x: 0, y }))
            .collect();
        let outer = Ring { points };
        let inner = Ring {
            points: vec![
                Point { x: 100, y: 100 },
                Point { x: 200, y: 100 },
                Point { x: 200, y: 200 },
                Point { x: 100, y: 200 },
            ],
        };
        let rings = vec![outer.clone(), inner.clone()];
        let before = rings.clone();
        let text = orientation_witness(&rings, &mut b()).unwrap();
        assert!(text.len() < 4096, "diagnostic was {} bytes", text.len());
        let witness: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(witness["ring"], serde_json::to_value(&inner).unwrap());
        let parent = &witness["parents"][0];
        assert!(parent["ring"].is_null());
        assert_eq!(parent["ring_summary"]["vertex_count"], 4000);
        assert_eq!(parent["ring_summary"]["coordinates_complete"], false);
        assert_eq!(
            parent["ring_summary"]["sample_vertices"]
                .as_array()
                .unwrap()
                .len(),
            8
        );
        assert_eq!(
            parent["ring_summary"]["bounds_ticks"],
            serde_json::json!([[0, 0], [1000, 1000]])
        );
        assert_eq!(witness["omitted_parent_count"], 0);
        let mut changed = outer;
        changed.points[2000].x -= 1;
        let next = diagnostic_ring(&changed, &mut b()).unwrap();
        assert_ne!(
            parent["ring_summary"]["ordered_ticks_sha256"],
            next["ring_summary"]["ordered_ticks_sha256"]
        );
        assert_eq!(rings, before);
    }

    #[test]
    fn retained_excess_orphan_cw_has_exact_nonzero_equivalence_without_area_deletion() {
        // Actual wave12 generated excess-difference witness, unscaled and
        // unreduced. This is retained software output, not physical evidence.
        let pt = |x, y| Point { x, y };
        let original = Ring {
            points: vec![
                pt(322955, 67931),
                pt(324119, 67346),
                pt(342902, 57890),
                pt(342904, 57889),
                pt(342910, 57885),
                pt(324212, 67299),
            ],
        };
        let accuracy = AccuracyPolicy::default();
        assert_eq!(signed_area2(&original).unwrap(), -21876);
        assert_eq!(
            PolygonSet::from_rings(vec![original.clone()], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "contour_orientation"
        );
        let (result, report) = normalize_generated_rings(
            vec![original.clone()],
            &accuracy,
            accuracy.max_boundary_error_mm,
            &mut b(),
        )
        .unwrap();
        assert_eq!(report.orientation_corrections.len(), 1);
        let correction = &report.orientation_corrections[0];
        assert_eq!(correction.original, original);
        assert_eq!(correction.original_signed_area2_ticks, "-21876");
        assert_eq!(correction.normalized_signed_area2_ticks, "21876");
        assert_eq!(correction.boundary_displacement_mm, 0.);
        assert_eq!(correction.nonzero_filled_area_change_mm2, 0.);
        assert_eq!(report.added_error_bound_mm, 0.);
        assert_eq!(
            result.boundary_error_bound_mm,
            accuracy.max_boundary_error_mm
        );
        assert!(report.recomposed_walks.is_empty());
        assert!(report.snapped_contacts.is_empty());
        assert!(report.zero_area_cycles.is_empty());
        assert_eq!(result.regions.len(), 1);
        assert!(result.regions[0].holes.is_empty());
        assert!(
            (result.area_mm2(&accuracy).unwrap() - 10938. * accuracy.quantum_mm.powi(2)).abs()
                < 1e-15
        );
        assert!(result.contains_point(pt(330000, 64385)));
        assert!(result.contains_point(pt(335000, 61868)));
        assert!(!result.contains_point(pt(330000, 64384)));
        assert!(!result.contains_point(pt(335000, 61869)));
        // No source coordinate moved; the simple ring is retained with exactly
        // reversed winding (canonical rotation is representational only).
        let mut before = original.points.clone();
        before.sort();
        let mut after = result.regions[0].outer.points.clone();
        after.sort();
        assert_eq!(before, after);
        assert_eq!(
            PolygonSet::from_rings(vec![original.clone()], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "contour_orientation"
        );
        // The same exact CW ring is a valid hole when it has a parent. It must
        // not be promoted to a filled island by the generated finishing route.
        let outer = Ring {
            points: vec![
                pt(300000, 50000),
                pt(350000, 50000),
                pt(350000, 70000),
                pt(300000, 70000),
            ],
        };
        let (holed, report) =
            normalize_generated_rings(vec![outer, original], &accuracy, 0.001, &mut b()).unwrap();
        assert!(report.orientation_corrections.is_empty());
        assert_eq!(holed.regions.len(), 1);
        assert_eq!(holed.regions[0].holes.len(), 1);
        assert!(!holed.contains_point(pt(330000, 64385)));
    }

    #[test]
    fn vertex_touching_clockwise_root_keeps_exact_nonzero_domain_and_original() {
        let pt = |x, y| Point { x, y };
        let positive = Ring {
            points: vec![pt(0, 0), pt(100, 0), pt(100, 100), pt(0, 100)],
        };
        let clockwise = Ring {
            points: vec![pt(100, 100), pt(100, 200), pt(200, 200), pt(200, 100)],
        };
        let original = vec![positive, clockwise.clone()];
        let accuracy = AccuracyPolicy::default();
        assert!(vertex_contact_disjoint(&original[0], &original[1], &mut b()).unwrap());
        assert_eq!(
            PolygonSet::from_rings(original.clone(), &accuracy, &mut b())
                .unwrap_err()
                .code,
            "touching_contours"
        );
        let (result, report) = normalize_generated_rings(
            original.clone(),
            &accuracy,
            accuracy.max_boundary_error_mm,
            &mut b(),
        )
        .unwrap();
        assert_eq!(result.regions.len(), 2);
        assert!(result.regions.iter().all(|r| r.holes.is_empty()));
        assert_eq!(report.orientation_corrections.len(), 1);
        let correction = &report.orientation_corrections[0];
        assert_eq!(correction.original, clockwise);
        assert_eq!(correction.original_signed_area2_ticks, "-20000");
        assert_eq!(correction.normalized_signed_area2_ticks, "20000");
        assert_eq!(correction.boundary_displacement_mm, 0.);
        assert_eq!(correction.nonzero_filled_area_change_mm2, 0.);
        assert_eq!(report.added_error_bound_mm, 0.);
        assert_eq!(
            result.boundary_error_bound_mm,
            accuracy.max_boundary_error_mm
        );
        assert!(
            (result.area_mm2(&accuracy).unwrap() - 20000. * accuracy.quantum_mm.powi(2)).abs()
                < 1e-15
        );
        // Independent exact winding membership on the original software rings.
        // Interiors are disjoint, so OR agrees with their original NonZero sum.
        for x in (-10..=210).step_by(5) {
            for y in (-10..=210).step_by(5) {
                let point = pt(x, y);
                let before = original
                    .iter()
                    .any(|r| super::super::polygon::contains(r, point) >= 0);
                assert_eq!(result.contains_point(point), before, "{point:?}");
            }
        }
        // Generated qualification does not weaken the source entry point.
        assert_eq!(
            PolygonSet::from_rings(original, &accuracy, &mut b())
                .unwrap_err()
                .code,
            "touching_contours"
        );
    }

    #[test]
    fn enclosure_incident_edges_with_disjoint_generated_lobes_allow_only_orientation_change() {
        let pt = |x, y| Point { x, y };
        // Exact wave21 incident edges A->P and P->B, with an explicitly
        // constructed positive triangle and the retained wave12 CW lobe.
        // The complete wave21 output remains covered by the real enclosure test.
        let positive = Ring {
            points: vec![pt(317543, 70655), pt(317543, 70654), pt(322955, 67931)],
        };
        let clockwise = Ring {
            points: vec![
                pt(322955, 67931),
                pt(324119, 67346),
                pt(342902, 57890),
                pt(342904, 57889),
                pt(342910, 57885),
                pt(324212, 67299),
            ],
        };
        assert_eq!(signed_area2(&positive).unwrap(), 5412);
        assert_eq!(signed_area2(&clockwise).unwrap(), -21876);
        assert!(vertex_contact_disjoint(&positive, &clockwise, &mut b()).unwrap());
        let accuracy = AccuracyPolicy::default();
        let (result, report) = normalize_generated_rings(
            vec![positive, clockwise.clone()],
            &accuracy,
            0.001,
            &mut b(),
        )
        .unwrap();
        assert_eq!(result.regions.len(), 2);
        assert_eq!(report.orientation_corrections.len(), 1);
        assert_eq!(report.orientation_corrections[0].original, clockwise);
        assert_eq!(report.added_error_bound_mm, 0.);
        assert!(
            (result.area_mm2(&accuracy).unwrap()
                - (5412. + 21876.) / 2. * accuracy.quantum_mm.powi(2))
            .abs()
                < 1e-15
        );
    }

    #[test]
    fn all_vertices_on_parent_boundary_do_not_turn_an_interior_chord_hole_into_a_root() {
        let pt = |x, y| Point { x, y };
        let outer = Ring {
            points: vec![pt(0, 0), pt(4, 0), pt(6, 3), pt(4, 6), pt(0, 6), pt(-2, 3)],
        };
        let hole = Ring {
            points: vec![pt(0, 0), pt(0, 6), pt(6, 3)],
        };
        assert!(signed_area2(&outer).unwrap() > 0);
        assert!(signed_area2(&hole).unwrap() < 0);
        assert!(
            hole.points
                .iter()
                .all(|&p| super::super::polygon::contains(&outer, p) == 0)
        );
        // In particular the slanted chord midpoint has y=4.5, so no integer
        // rounding may substitute for this exact interior witness.
        assert_eq!(
            midpoint_side(&outer, hole.points[1], hole.points[2], &mut b()).unwrap(),
            1
        );
        assert!(!vertex_contact_disjoint(&outer, &hole, &mut b()).unwrap());
        let original = vec![outer, hole];
        assert_eq!(
            generated_containment(&original, &mut b()).unwrap().1,
            vec![None, Some(0)]
        );
        let mut candidate = original.clone();
        assert!(
            canonicalize_isolated_clockwise(&mut candidate, &mut b())
                .unwrap()
                .is_empty()
        );
        assert_eq!(candidate, original);
        assert_eq!(
            normalize_generated_rings(original, &AccuracyPolicy::default(), 0.001, &mut b())
                .unwrap_err()
                .code,
            "touching_contours"
        );
    }

    #[test]
    fn clockwise_contact_correction_refuses_shared_edges_and_overlapping_interiors() {
        let pt = |x, y| Point { x, y };
        let square = Ring {
            points: vec![pt(0, 0), pt(100, 0), pt(100, 100), pt(0, 100)],
        };
        let diamond = Ring {
            points: vec![pt(0, 0), pt(2, -2), pt(4, 0), pt(2, 2)],
        };
        let mut crossing_diamond = Ring {
            points: vec![pt(0, 0), pt(2, -1), pt(4, 0), pt(2, 3)],
        };
        crossing_diamond.points.reverse();
        for (positive, other) in [
            (
                square.clone(),
                Ring {
                    points: vec![pt(100, 0), pt(100, 100), pt(200, 100), pt(200, 0)],
                },
            ),
            (
                square.clone(),
                Ring {
                    points: vec![pt(50, 50), pt(50, 150), pt(150, 150), pt(150, 50)],
                },
            ),
            // Only shared vertices, but alternating interior/exterior arcs.
            // Neither bounding box encloses the other; no first-point or
            // parent-only rule can establish disjoint interiors here.
            (diamond, crossing_diamond),
        ] {
            assert!(!vertex_contact_disjoint(&positive, &other, &mut b()).unwrap());
            let original = vec![positive, other];
            let mut candidate = original.clone();
            assert!(
                canonicalize_isolated_clockwise(&mut candidate, &mut b())
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(candidate, original);
            assert_eq!(
                normalize_generated_rings(original, &AccuracyPolicy::default(), 0.001, &mut b())
                    .unwrap_err()
                    .code,
                "touching_contours"
            );
        }
        let mut cancelled = b();
        cancelled.cancel();
        assert_eq!(
            vertex_contact_disjoint(&square, &square, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn nested_clockwise_rings_are_not_reversed_to_invent_a_hole() {
        let pt = |x, y| Point { x, y };
        let outer = Ring {
            points: vec![pt(0, 0), pt(0, 100), pt(100, 100), pt(100, 0)],
        };
        let inner = Ring {
            points: vec![pt(20, 20), pt(20, 80), pt(80, 80), pt(80, 20)],
        };
        assert!(signed_area2(&outer).unwrap() < 0 && signed_area2(&inner).unwrap() < 0);
        // Their accumulated winding is -2 in the inner domain. Reversing only
        // the parent would make it zero, inventing a void. This narrow repair
        // refuses that configuration instead of pretending depth is fill state.
        let accuracy = AccuracyPolicy::default();
        let failure = normalize_generated_rings(
            vec![outer.clone(), inner.clone()],
            &accuracy,
            0.001,
            &mut b(),
        )
        .unwrap_err();
        assert_eq!(failure.code, "contour_orientation");
        assert!(failure.message.contains("orientation witness"));
        let mut rings = vec![outer.clone(), inner.clone()];
        assert!(
            canonicalize_isolated_clockwise(&mut rings, &mut b())
                .unwrap()
                .is_empty()
        );
        assert_eq!(rings, vec![outer, inner]);
    }

    #[test]
    fn residual_boolean_crossing_normalizes_only_generated_output_and_retains_original() {
        // Exact wave9 residual-difference edge witness with an explicit positive
        // rectangular lobe. This software fixture does not replace the real mesh.
        let a = Point {
            x: 28280,
            y: 11581566,
        };
        let b0 = Point {
            x: 34877,
            y: 11601538,
        };
        let c = Point {
            x: 35074,
            y: 11602134,
        };
        let d = Point {
            x: 28312,
            y: 11581665,
        };
        let e = Point {
            x: 100000,
            y: 11601538,
        };
        let f = Point {
            x: 100000,
            y: 11650000,
        };
        let g = Point {
            x: 35074,
            y: 11650000,
        };
        let original = Ring {
            points: vec![a, b0, e, f, g, c, d],
        };
        let accuracy = AccuracyPolicy::default();
        assert_eq!(
            PolygonSet::from_rings(vec![original.clone()], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
        // Exact squared lateral distances are below one tick squared.
        assert!(ratio_le(195_972_001, 442_401_193, 1, 1));
        assert!(ratio_le(5_022_081, 464_704_605, 1, 1));
        let (result, report) =
            normalize_generated_rings(vec![original.clone()], &accuracy, 0.001, &mut b()).unwrap();
        assert_eq!(report.recomposed_walks[0], vec![original.clone()]);
        assert!(
            report
                .snapped_contacts
                .iter()
                .any(|s| s.edge == [a, b0] && s.endpoint == d)
        );
        assert!(
            report
                .snapped_contacts
                .iter()
                .any(|s| s.edge == [c, d] && s.endpoint == b0)
        );
        assert!(!report.zero_area_cycles.is_empty());
        assert!(result.contains_point(Point {
            x: 50000,
            y: 11625000
        }));
        assert!(!result.contains_point(Point {
            x: 100001,
            y: 11625000
        }));
        // After exact splitting, the retained lobe is a rectangle minus the
        // small triangle cut from its lower-left corner, derived independently.
        let expected_ticks2 = (100000_i64 - b0.x) * (11650000_i64 - b0.y)
            - (c.x - b0.x) * (11650000_i64 - c.y)
            - (c.x - b0.x) * (c.y - b0.y) / 2;
        assert!(
            (result.area_mm2(&accuracy).unwrap()
                - expected_ticks2 as f64 * accuracy.quantum_mm.powi(2))
            .abs()
                < 1e-12
        );
        assert_eq!(report.recomposed_walks.len(), 1);
        assert!((report.added_error_bound_mm - 4. * accuracy.quantum_mm).abs() < 1e-15);
        assert_eq!(
            result.boundary_error_bound_mm,
            0.001 + report.added_error_bound_mm
        );
        // No global ingestion policy or original coordinate was changed.
        assert_eq!(
            PolygonSet::from_rings(vec![original], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
    }

    #[test]
    fn generated_finishing_rejects_invalid_error_and_coordinate_before_predicates() {
        let accuracy = AccuracyPolicy::default();
        for invalid in [
            f64::NAN,
            f64::INFINITY,
            -0.001,
            accuracy.max_boundary_error_mm * 2.,
        ] {
            assert_eq!(
                normalize_generated_rings(vec![], &accuracy, invalid, &mut b())
                    .unwrap_err()
                    .code,
                "numeric_uncertainty"
            );
        }
        let invalid = Ring {
            points: vec![Point { x: i64::MAX, y: 0 }],
        };
        assert_eq!(
            normalize_generated_rings(vec![invalid], &accuracy, 0., &mut b())
                .unwrap_err()
                .code,
            "coordinate_range"
        );
    }

    #[test]
    fn generated_microcrossing_recomposition_is_retained_bounded_and_not_source_repair() {
        let accuracy = AccuracyPolicy::default();
        let pt = |x, y| Point { x, y };
        // Explicit generated-walk fixture: the two near-horizontal edges
        // cross within two ticks, attached to a substantial positive region.
        let ring = Ring {
            points: vec![
                pt(0, 0),
                pt(1000, 1),
                pt(1000, 1000),
                pt(0, 1000),
                pt(0, 2),
                pt(900, 0),
            ],
        };
        assert!(has_micro_crossing(std::slice::from_ref(&ring), &mut b()).unwrap());
        let (result, report) =
            normalize_generated_rings(vec![ring.clone()], &accuracy, 0.001, &mut b()).unwrap();
        assert!(result.contains_point(pt(500, 500)));
        assert!(result.area_mm2(&accuracy).unwrap() > 0.00009);
        assert_eq!(report.recomposed_walks[0], vec![ring.clone()]);
        assert!(report.recomposed_walks.len() <= 2);
        assert_eq!(
            result.boundary_error_bound_mm,
            0.001 + report.recomposed_walks.len() as f64 * 4. * accuracy.quantum_mm
        );
        assert_eq!(
            normalize_generated_rings(
                vec![ring.clone()],
                &accuracy,
                accuracy.max_boundary_error_mm,
                &mut b()
            )
            .unwrap_err()
            .code,
            "numeric_uncertainty"
        );
        let mut broad = ring;
        broad.points[4].y = 100;
        broad.points[5].y = -10;
        // Exact clamped endpoint-to-segment squared distances for the crossing
        // pair (0->1, 4->5). Every candidate is genuinely outside two ticks.
        let pairs = [(0, 1, 4), (0, 1, 5), (4, 5, 0), (4, 5, 1)];
        let expected = [
            (10_000_000_000_i128, 1_000_001_i128),
            (118_810_000, 1_000_001),
            (8_100_000_000, 822_100),
            (10_121, 1),
        ];
        for ((start, end, candidate), exact) in pairs.into_iter().zip(expected) {
            let (a, b0, p) = (
                broad.points[start],
                broad.points[end],
                broad.points[candidate],
            );
            let vx = (b0.x - a.x) as i128;
            let vy = (b0.y - a.y) as i128;
            let px = (p.x - a.x) as i128;
            let py = (p.y - a.y) as i128;
            let len2 = vx * vx + vy * vy;
            let projection = px * vx + py * vy;
            let distance2 = if projection <= 0 {
                (px * px + py * py, 1)
            } else if projection >= len2 {
                ((px - vx).pow(2) + (py - vy).pow(2), 1)
            } else {
                ((vx * py - vy * px).pow(2), len2)
            };
            assert_eq!(distance2, exact);
            assert!(distance2.0 > 4 * distance2.1);
        }
        assert_eq!(
            normalize_generated_rings(vec![broad], &accuracy, 0.001, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
    }
    #[test]
    fn formerly_mislabelled_broad_fixture_has_bounded_kink_but_remains_invalid_source() {
        // These are the original adverse fixture's exact coordinates. The last
        // endpoint is only 0.9 tick from edge 0, so its generated-only correction
        // meets the same replacement-polyline bound as the real wave10 witness.
        let pt = |x, y| Point { x, y };
        let original = Ring {
            points: vec![
                pt(0, 0),
                pt(1000, 1),
                pt(1000, 1000),
                pt(0, 1000),
                pt(0, 100),
                pt(900, 0),
            ],
        };
        let accuracy = AccuracyPolicy::default();
        assert_eq!(
            PolygonSet::from_rings(vec![original.clone()], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
        let (result, report) =
            normalize_generated_rings(vec![original.clone()], &accuracy, 0.001, &mut b()).unwrap();
        assert_eq!(report.recomposed_walks, vec![vec![original.clone()]]);
        assert_eq!(report.snapped_contacts.len(), 1);
        assert_eq!(report.snapped_contacts[0].edge, [pt(0, 0), pt(1000, 1)]);
        assert_eq!(report.snapped_contacts[0].endpoint, pt(900, 0));
        assert!(result.contains_point(pt(500, 500)));
        assert!(!result.contains_point(pt(1001, 500)));
        assert!(
            (result.area_mm2(&accuracy).unwrap() - 954_950. * accuracy.quantum_mm.powi(2)).abs()
                < 1e-15
        );
        assert!((report.added_error_bound_mm - 4. * accuracy.quantum_mm).abs() < 1e-15);
        assert_eq!(report.zero_area_cycles.len(), 1);
        assert_eq!(
            PolygonSet::from_rings(vec![original], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
    }

    #[test]
    fn retained_enclosure_endpoint_crossing_uses_exact_local_distance() {
        // Exact wave7 generated-union witness, not a replacement source mesh.
        let a = Point {
            x: 108085,
            y: 336596,
        };
        let b0 = Point {
            x: 98624,
            y: 355393,
        };
        let c = Point {
            x: 107710,
            y: 337341,
        };
        let d0 = Point {
            x: 110836,
            y: 331822,
        };
        // Intersection-C = (1344180,-2373170)/6544163 ticks, so squared
        // distance is 7438755721300/42826069370569 (< 1 tick²).
        assert!(ratio_le(7_438_755_721_300, 42_826_069_370_569, 1, 1));
        assert!(intersection_near_endpoint(430, -6_543_733, 40_231_237).unwrap());
        let ring = Ring {
            points: vec![a, b0, c, d0],
        };
        assert!(has_micro_crossing(std::slice::from_ref(&ring), &mut b()).unwrap());
        let accuracy = AccuracyPolicy::default();
        let (result, report) =
            normalize_generated_rings(vec![ring.clone()], &accuracy, 0.001, &mut b()).unwrap();
        assert_eq!(report.recomposed_walks[0], vec![ring]);
        assert!((0.000012..0.000014).contains(&result.area_mm2(&accuracy).unwrap()));
        assert!(result.boundary_error_bound_mm <= 0.001 + 8. * accuracy.quantum_mm);
        assert!(
            report
                .snapped_contacts
                .iter()
                .any(|s| s.endpoint == c && s.edge == [a, b0])
        );
        // A full crossing far from both endpoints remains outside this rule.
        assert!(!intersection_near_endpoint(100, -100, 10_000).unwrap());
        // Exercise exact fraction comparison near u128's limit as well as its
        // inclusive two-tick boundary, without converting anything to f64.
        assert!(ratio_le(u128::MAX - 1, u128::MAX, u128::MAX - 2, u128::MAX - 1) == false);
        assert!(intersection_near_endpoint(2, -8, 100).unwrap());
        assert!(!intersection_near_endpoint(3, -7, 100).unwrap());
    }
    #[test]
    fn residual_angular_crossing_admits_only_the_bounded_interior_endpoint_kink() {
        // Exact wave10 residual Boolean pair. Only A is eligible for insertion:
        // distant endpoints and the along-edge crossing distance are irrelevant
        // to the proven Hausdorff tube of replacement C->A->D.
        let a = Point {
            x: 22772614,
            y: 261502,
        };
        let b0 = Point {
            x: 22758850,
            y: 254799,
        };
        let c = Point {
            x: 22772399,
            y: 261394,
        };
        let d = Point {
            x: 22775435,
            y: 262922,
        };
        let original = Ring {
            points: vec![a, b0, c, d],
        };
        let accuracy = AccuracyPolicy::default();
        assert_eq!(
            PolygonSet::from_rings(vec![original.clone()], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
        let vx = (d.x - c.x) as i128;
        let vy = (d.y - c.y) as i128;
        let px = (a.x - c.x) as i128;
        let py = (a.y - c.y) as i128;
        let projection = px * vx + py * vy;
        let length2 = vx * vx + vy * vy;
        let distance_numerator = (vx * py - vy * px).pow(2);
        assert_eq!(projection, 817_764);
        assert_eq!(length2, 11_552_080);
        assert_eq!(distance_numerator, 399_424);
        assert!(projection > 0 && projection < length2);
        assert!(distance_numerator < length2); // Even the one-tick bound holds.
        let insertions = crossing_insertions(std::slice::from_ref(&original), &mut b()).unwrap();
        assert_eq!(insertions.len(), 1);
        assert_eq!(insertions[0].original, [c, d]);
        assert_eq!(insertions[0].point, a);
        let adjusted =
            insert_generated_nodes(std::slice::from_ref(&original), &insertions, &mut b()).unwrap();
        assert_eq!(adjusted[0].points, vec![a, b0, c, a, d]);
        let (result, report) =
            normalize_generated_rings(vec![original.clone()], &accuracy, 0.001, &mut b()).unwrap();
        assert_eq!(report.recomposed_walks, vec![vec![original.clone()]]);
        assert_eq!(report.snapped_contacts.len(), 1);
        assert_eq!(report.snapped_contacts[0].edge, [c, d]);
        assert_eq!(report.snapped_contacts[0].endpoint, a);
        assert_eq!(report.zero_area_cycles.len(), 1);
        assert_eq!(result.regions.len(), 1);
        assert!(result.regions[0].holes.is_empty());
        let mut points = result.regions[0].outer.points.clone();
        points.sort();
        let mut triangle = vec![a, b0, c];
        triangle.sort();
        assert_eq!(points, triangle);
        assert!(
            (result.area_mm2(&accuracy).unwrap() - 45_367. * accuracy.quantum_mm.powi(2) / 2.)
                .abs()
                < 1e-15
        );
        assert!((report.added_error_bound_mm - 4. * accuracy.quantum_mm).abs() < 1e-15);
        assert_eq!(
            PolygonSet::from_rings(vec![original], &accuracy, &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
    }

    #[test]
    fn retained_near_parallel_generated_overlap_is_noded_without_moving_endpoints() {
        let a = Point {
            x: 108085,
            y: 336596,
        };
        let b0 = Point {
            x: 98624,
            y: 355393,
        };
        let c = Point {
            x: 98718,
            y: 355208,
        };
        let d0 = Point {
            x: 107709,
            y: 337343,
        };
        let original = Ring {
            points: vec![a, b0, c, d0],
        };
        let saved = original.clone();
        let inserts = crossing_insertions(std::slice::from_ref(&original), &mut b()).unwrap();
        assert!(inserts.iter().any(|s| s.edge == 0 && s.point == c));
        assert!(inserts.iter().any(|s| s.edge == 0 && s.point == d0));
        let noded =
            insert_generated_nodes(std::slice::from_ref(&original), &inserts, &mut b()).unwrap();
        assert_eq!(noded[0].points, vec![a, d0, c, b0, c, d0]);
        assert_eq!(original, saved);
        // Both inserted points are within the original two-tick tube. Splitting
        // the exact opposite-directed overlap keeps the resulting zero-area
        // walks as diagnostics; it does not silently delete an input source.
        let cross = |p: Point| {
            (b0.x - a.x) as i128 * (p.y - a.y) as i128 - (b0.y - a.y) as i128 * (p.x - a.x) as i128
        };
        let len2 = (b0.x - a.x) as i128 * (b0.x - a.x) as i128
            + (b0.y - a.y) as i128 * (b0.y - a.y) as i128;
        assert!(cross(c).pow(2) <= 4 * len2 && cross(d0).pow(2) <= 4 * len2);
        let area = signed_area2(&noded[0]).unwrap();
        let (rings, report) = split_generated_walks(noded, &mut b()).unwrap();
        assert!(!report.zero_area_cycles.is_empty());
        assert_eq!(
            rings
                .iter()
                .chain(report.zero_area_cycles.iter())
                .map(|r| signed_area2(r).unwrap())
                .sum::<i128>(),
            area
        );
    }

    #[test]
    fn exact_sweep_contact_decomposition_preserves_edges_area_and_zero_cycles() {
        let p = |x, y| Point { x, y };
        // Two positive squares meeting at exactly one vertex, encoded as a walk.
        let original = Ring {
            points: vec![
                p(0, 0),
                p(2, 0),
                p(2, 2),
                p(4, 2),
                p(4, 4),
                p(2, 4),
                p(2, 2),
                p(0, 2),
            ],
        };
        let expected = signed_area2(&original).unwrap();
        let (rings, report) = split_generated_walks(vec![original.clone()], &mut b()).unwrap();
        assert_eq!(rings.len(), 2);
        assert_eq!(report.split_contacts, vec![p(2, 2)]);
        assert_eq!(
            rings.iter().map(|r| signed_area2(r).unwrap()).sum::<i128>(),
            expected
        );
        let edges = |rings: &[Ring]| {
            let mut e = rings
                .iter()
                .flat_map(|r| {
                    r.points
                        .iter()
                        .copied()
                        .zip(r.points.iter().copied().cycle().skip(1))
                })
                .collect::<Vec<_>>();
            e.sort();
            e
        };
        assert_eq!(edges(&rings), edges(&[original]));
        let spur = Ring {
            points: vec![p(0, 0), p(2, 0), p(3, 0), p(2, 0), p(2, 2), p(0, 2)],
        };
        let (rings, report) = split_generated_walks(vec![spur], &mut b()).unwrap();
        assert_eq!(rings.len(), 1);
        assert_eq!(report.zero_area_cycles.len(), 1);
        assert_eq!(signed_area2(&report.zero_area_cycles[0]).unwrap(), 0);
        // Actual crossings without repeated vertices are not normalized away.
        let bow = Ring {
            points: vec![p(0, 0), p(4, 3), p(0, 4), p(3, 0)],
        };
        let (rings, report) = split_generated_walks(vec![bow.clone()], &mut b()).unwrap();
        assert_eq!(rings, vec![bow]);
        assert!(report.split_contacts.is_empty());
        let crossing_zero = Ring {
            points: vec![p(0, 0), p(2, 2), p(0, 2), p(2, 0)],
        };
        assert_eq!(
            split_generated_walks(vec![crossing_zero], &mut b())
                .unwrap_err()
                .code,
            "self_intersecting_contour"
        );
    }

    #[test]
    fn vertex_on_segment_is_noded_exactly_without_erasing_either_lobe() {
        let p = |x, y| Point { x, y };
        let original = Ring {
            points: vec![p(0, 0), p(6, 0), p(6, 6), p(3, 3), p(3, 0), p(0, 3)],
        };
        let (rings, report) = split_generated_walks(vec![original.clone()], &mut b()).unwrap();
        assert_eq!(report.vertex_on_segment_contacts, vec![p(3, 0)]);
        assert_eq!(report.split_contacts, vec![p(3, 0)]);
        assert_eq!(rings.len(), 2);
        assert!(report.zero_area_cycles.is_empty());
        assert_eq!(
            rings.iter().map(|r| signed_area2(r).unwrap()).sum::<i128>(),
            signed_area2(&original).unwrap()
        );
        let length = |r: &Ring| {
            r.points
                .iter()
                .zip(r.points.iter().cycle().skip(1))
                .map(|(a, b)| ((b.x - a.x) as f64).hypot((b.y - a.y) as f64))
                .sum::<f64>()
        };
        assert!((rings.iter().map(length).sum::<f64>() - length(&original)).abs() < 1e-12);
        let polygons = PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut b()).unwrap();
        assert_eq!(polygons.regions.len(), 2);
        assert!(polygons.contains_point(p(1, 1)));
        assert!(polygons.contains_point(p(5, 2)));
        assert!(!polygons.contains_point(p(1, 4)));
    }
}

#[cfg(test)]
mod sibling_hole_contact_tests {
    use super::*;
    use std::collections::BTreeMap;
    fn budget() -> WorkBudget {
        WorkBudget::new(&crate::manufacturing::ResourceBudget {
            memory_bytes: 512 * 1024 * 1024,
            wall_time_seconds: 60,
            max_input_bytes: 8 * 1024 * 1024,
            max_candidates: 1,
        })
        .unwrap()
    }
    fn ring(ps: &[(i64, i64)]) -> Ring {
        Ring {
            points: ps.iter().map(|&(x, y)| Point { x, y }).collect(),
        }
    }
    fn rect(x: i64, y: i64, w: i64, h: i64) -> Ring {
        ring(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
    }
    fn cw(mut r: Ring) -> Ring {
        r.points.reverse();
        r
    }
    fn siblings(dx: i64) -> Vec<Ring> {
        vec![
            rect(dx, 0, 1000, 1000),
            cw(rect(dx + 200, 200, 200, 200)),
            cw(rect(dx + 400, 400, 200, 200)),
        ]
    }
    fn edges<'a>(rings: impl Iterator<Item = &'a Ring>) -> BTreeMap<(Point, Point), usize> {
        let mut result = BTreeMap::new();
        for r in rings {
            for (&a, &b) in r.points.iter().zip(r.points.iter().cycle().skip(1)) {
                *result.entry((a, b)).or_default() += 1;
            }
        }
        result
    }
    // Independent integer winding evaluation; probes below are strictly away
    // from boundaries, so neither source containment nor area alone supplies proof.
    fn winding<'a>(rings: impl Iterator<Item = &'a Ring>, p: Point) -> i64 {
        let mut n = 0;
        for r in rings {
            for (&a, &b) in r.points.iter().zip(r.points.iter().cycle().skip(1)) {
                let cross = (b.x as i128 - a.x as i128) * (p.y as i128 - a.y as i128)
                    - (b.y as i128 - a.y as i128) * (p.x as i128 - a.x as i128);
                if a.y <= p.y && p.y < b.y && cross > 0 {
                    n += 1;
                }
                if b.y <= p.y && p.y < a.y && cross < 0 {
                    n -= 1;
                }
            }
        }
        n
    }
    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/src/fslicer/planar/sibling-holes-regression.rs"));

    #[test]
    fn generated_sibling_contact_reopens_offsets_and_subsets_with_rederived_contacts() {
        let accuracy = AccuracyPolicy::default();
        let mut rings = siblings(0);
        rings.extend(siblings(2000));
        rings.push(rect(4000, 0, 1000, 1000));
        let (result, _) =
            normalize_generated_rings(rings, &accuracy, 0.001, &mut budget()).unwrap();
        assert_eq!(
            result.generated_hole_contacts,
            vec![Point { x: 400, y: 400 }, Point { x: 2400, y: 400 }]
        );
        for (i, expected) in [
            (0, vec![Point { x: 400, y: 400 }]),
            (1, vec![Point { x: 2400, y: 400 }]),
            (2, vec![]),
        ] {
            let subset = result.select_region(i, &accuracy, &mut budget()).unwrap();
            assert_eq!(subset.generated_hole_contacts, expected);
            subset.validate(&accuracy, &mut budget()).unwrap();
            assert_eq!(
                subset.boundary_error_bound_mm,
                result.boundary_error_bound_mm
            );
        }
        let offset = result
            .offset(
                -10. * accuracy.quantum_mm,
                super::super::OffsetJoin::Miter { limit: 2. },
                &accuracy,
                &mut budget(),
            )
            .unwrap();
        for p in [
            Point { x: 300, y: 300 },
            Point { x: 500, y: 500 },
            Point { x: 2300, y: 300 },
            Point { x: 2500, y: 500 },
        ] {
            assert!(!offset.polygons.contains_point(p));
        }
        assert!(offset.polygons.contains_point(Point { x: 100, y: 100 }));
        assert!(offset.polygons.area_mm2(&accuracy).unwrap() < result.area_mm2(&accuracy).unwrap());
        let mut forged = result.clone();
        forged
            .generated_hole_contacts
            .push(Point { x: 700, y: 700 });
        forged.generated_hole_contacts.sort();
        assert_eq!(
            forged.validate(&accuracy, &mut budget()).unwrap_err().code,
            "generated_contact_mismatch"
        );
        let mut untagged = result.clone();
        untagged.generated_hole_contacts.clear();
        assert_eq!(
            untagged
                .validate(&accuracy, &mut budget())
                .unwrap_err()
                .code,
            "touching_contours"
        );
        let mut cancelled = budget();
        cancelled.cancel();
        assert_eq!(
            result.validate(&accuracy, &mut cancelled).unwrap_err().code,
            "cancelled"
        );
    }
    #[test]
    fn exact_collinear_contact_vertex_and_original_walk_storage_survive_reopening() {
        let accuracy = AccuracyPolicy::default();
        let left = cw(ring(&[
            (200, 200),
            (400, 200),
            (400, 300),
            (400, 400),
            (200, 400),
        ]));
        let right = cw(ring(&[(400, 300), (500, 250), (500, 350)]));
        let rings = vec![rect(0, 0, 1000, 1000), left, right];
        let (result, report) =
            normalize_generated_rings(rings.clone(), &accuracy, 0.001, &mut budget()).unwrap();
        assert_eq!(
            result.generated_hole_contacts,
            vec![Point { x: 400, y: 300 }]
        );
        assert_eq!(edges(result.rings()), edges(rings.iter()));
        assert!(result.regions[0].holes.iter().any(|r| r.points.len() == 5));
        result.validate(&accuracy, &mut budget()).unwrap();
        assert_eq!(report.exact_hole_contact_walks.len(), 2);
        let only_records = GeneratedTopology {
            exact_hole_contact_walks: report.exact_hole_contact_walks.clone(),
            ..Default::default()
        };
        let expected = (only_records.exact_hole_contact_walks.capacity()
            * std::mem::size_of::<Ring>()
            + only_records
                .exact_hole_contact_walks
                .iter()
                .map(|r| r.points.capacity() * std::mem::size_of::<Point>())
                .sum::<usize>()) as u64;
        assert_eq!(only_records.retained_bytes().unwrap(), expected);
        assert_eq!(
            PolygonSet::from_rings(rings, &accuracy, &mut budget())
                .unwrap_err()
                .code,
            "touching_contours"
        );
    }
    #[test]
    fn generated_island_touching_its_hole_keeps_edges_winding_and_strict_source_boundary() {
        let accuracy = AccuracyPolicy::default();
        let rings = vec![
            rect(0, 0, 1000, 1000),
            cw(ring(&[
                (200, 200),
                (800, 200),
                (800, 800),
                (200, 800),
                (200, 500),
            ])),
            ring(&[(200, 500), (400, 400), (400, 600)]),
        ];
        assert_eq!(
            PolygonSet::from_rings(rings.clone(), &accuracy, &mut budget())
                .unwrap_err()
                .code,
            "touching_contours"
        );
        for reversed in [false, true] {
            let mut input = rings.clone();
            if reversed {
                input.reverse();
            }
            let (out, report) =
                normalize_generated_rings(input, &accuracy, 0.001, &mut budget()).unwrap();
            assert_eq!(out.regions.len(), 2);
            assert_eq!(out.generated_hole_contacts, vec![Point { x: 200, y: 500 }]);
            assert_eq!(out.boundary_error_bound_mm, 0.001);
            assert_eq!(report.added_error_bound_mm, 0.);
            assert_eq!(edges(rings.iter()), edges(out.rings()));
            assert_eq!(report.exact_hole_contact_walks.len(), 2);
            for point in [
                Point { x: 100, y: 500 },
                Point { x: 250, y: 500 },
                Point { x: 500, y: 500 },
                Point { x: 250, y: 250 },
            ] {
                assert_eq!(winding(rings.iter(), point), winding(out.rings(), point));
                assert_eq!(out.contains_point(point), winding(rings.iter(), point) != 0);
            }
            let reopened: PolygonSet =
                serde_json::from_slice(&serde_json::to_vec(&out).unwrap()).unwrap();
            reopened.validate(&accuracy, &mut budget()).unwrap();
            let mut forged = reopened.clone();
            forged.generated_hole_contacts.clear();
            assert_eq!(
                forged.validate(&accuracy, &mut budget()).unwrap_err().code,
                "touching_contours"
            );
            for i in 0..out.regions.len() {
                let selected = out.select_region(i, &accuracy, &mut budget()).unwrap();
                selected.validate(&accuracy, &mut budget()).unwrap();
            }
        }
        // Shared edges, opposite containment, and repeated island/hole contacts
        // that disconnect the empty region remain refused.
        for island in [
            rect(200, 400, 200, 200),
            ring(&[(200, 500), (500, 200), (500, 800)]),
        ] {
            assert!(
                normalize_generated_rings(
                    vec![rings[0].clone(), rings[1].clone(), island],
                    &accuracy,
                    0.001,
                    &mut budget()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn generated_contact_marker_cannot_admit_shared_edges_crossings_nested_or_outer_contacts() {
        let accuracy = AccuracyPolicy::default();
        let cases = vec![
            // Adjacent clockwise holes share a whole edge.
            vec![
                rect(-10, -10, 40, 40),
                cw(rect(0, 0, 4, 4)),
                cw(rect(4, 0, 4, 4)),
            ],
            // These diamonds cross through shared vertices without a proper
            // interior-edge crossing; both directions' open arcs are required.
            vec![
                rect(-10, -10, 40, 40),
                cw(ring(&[(0, 0), (2, -2), (4, 0), (2, 2)])),
                cw(ring(&[(0, 0), (2, -1), (4, 0), (2, 3)])),
            ],
            // Two ordinary proper crossings.
            vec![
                rect(-10, -10, 40, 40),
                cw(rect(0, 0, 5, 5)),
                cw(rect(3, 3, 5, 5)),
            ],
            // Hole touching its outer boundary is not a sibling-hole contact.
            vec![rect(0, 0, 20, 20), cw(ring(&[(0, 10), (4, 8), (4, 12)]))],
            // A clockwise ring inside another clockwise ring would alter NonZero filling.
            vec![
                rect(-10, -10, 40, 40),
                cw(rect(0, 0, 10, 10)),
                cw(rect(2, 2, 4, 4)),
            ],
            // Every triangle vertex is on the outer hexagon; rational edge
            // interiors establish containment, not a fictitious separate root.
            vec![
                ring(&[(0, 0), (4, 0), (6, 3), (4, 6), (0, 6), (-2, 3)]),
                ring(&[(0, 0), (0, 6), (6, 3)]),
            ],
        ];
        for rings in cases {
            for reverse in [false, true] {
                let mut rs = rings.clone();
                if reverse {
                    rs.reverse();
                }
                let e = PolygonSet::from_generated_rings(rs, &accuracy, &mut budget()).unwrap_err();
                assert!(
                    matches!(e.code.as_str(), "touching_contours" | "contour_orientation"),
                    "{e}"
                );
            }
        }
        let mut forged =
            PolygonSet::from_rings(vec![rect(-10, -10, 40, 40)], &accuracy, &mut budget()).unwrap();
        forged.regions[0].holes = vec![
            cw(ring(&[(0, 0), (2, -2), (4, 0), (2, 2)])),
            cw(ring(&[(0, 0), (2, -1), (4, 0), (2, 3)])),
        ];
        forged.generated_hole_contacts = vec![Point { x: 0, y: 0 }, Point { x: 4, y: 0 }];
        assert_eq!(
            forged.validate(&accuracy, &mut budget()).unwrap_err().code,
            "touching_contours"
        );
    }
    #[test]
    fn generated_containment_index_matches_exhaustive_candidates_on_nested_and_straddling_rings() {
        let mut rings = vec![
            rect(-20, -20, 100, 100),
            rect(0, 0, 10, 10),
            rect(5, 5, 10, 10),
            ring(&[(0, 0), (2, -2), (4, 0), (2, 2)]),
            ring(&[(0, 0), (2, -1), (4, 0), (2, 3)]),
        ];
        rings.extend((0..64).map(|i| rect(200 + 20 * i, 0, 8, 8)));
        let areas = rings
            .iter()
            .map(|r| signed_area2(r).unwrap())
            .collect::<Vec<_>>();
        let mut parents: Vec<Option<usize>> = vec![None; rings.len()];
        for i in 0..rings.len() {
            for j in 0..rings.len() {
                if i != j
                    && areas[j].abs() > areas[i].abs()
                    && super::super::polygon::containment_side(&rings[i], &rings[j], &mut budget())
                        .unwrap()
                        > 0
                    && parents[i].is_none_or(|k| areas[j].abs() < areas[k].abs())
                {
                    parents[i] = Some(j);
                }
            }
        }
        assert_eq!(
            generated_containment(&rings, &mut budget()).unwrap(),
            (areas, parents)
        );
    }

    #[test]
    fn two_hole_multipoint_and_three_hole_cycles_cannot_hide_disconnected_material() {
        let accuracy = AccuracyPolicy::default();
        // The two concave holes have disjoint interiors and touch only at
        // (0,0)/(6,0), enclosing the material hexagon between their facing arcs.
        let multipoint = vec![
            cw(ring(&[(0, 0), (0, -4), (6, -4), (6, 0), (4, -2), (2, -2)])),
            cw(ring(&[(0, 0), (2, 2), (4, 2), (6, 0), (6, 4), (0, 4)])),
        ];
        // Three triangular holes enclose a material triangle. Every pair is
        // otherwise interior-disjoint and has precisely one shared endpoint.
        let cycle = vec![
            cw(ring(&[(0, 0), (3, -3), (6, 0)])),
            cw(ring(&[(6, 0), (9, 6), (3, 6)])),
            cw(ring(&[(3, 6), (-3, 6), (0, 0)])),
        ];
        for (holes, contacts, enclosed) in [
            (
                multipoint,
                vec![Point { x: 0, y: 0 }, Point { x: 6, y: 0 }],
                Point { x: 3, y: 0 },
            ),
            (
                cycle,
                vec![
                    Point { x: 0, y: 0 },
                    Point { x: 3, y: 6 },
                    Point { x: 6, y: 0 },
                ],
                Point { x: 3, y: 2 },
            ),
        ] {
            for i in 0..holes.len() {
                for j in i + 1..holes.len() {
                    assert!(
                        vertex_contact_disjoint(&holes[i], &holes[j], &mut budget()).unwrap(),
                        "the new connectivity gate, not an older crossing gate, must reject this example"
                    );
                }
            }
            let outer = rect(-10, -10, 30, 30);
            let mut rings = vec![outer.clone()];
            rings.extend(holes.clone());
            assert_eq!(
                winding(rings.iter(), enclosed),
                1,
                "hidden enclosed material exists"
            );
            for reverse in [false, true] {
                let mut ordered = rings.clone();
                if reverse {
                    ordered.reverse();
                }
                let failure = PolygonSet::from_generated_rings(ordered, &accuracy, &mut budget())
                    .unwrap_err();
                assert_eq!(failure.code, "touching_contours");
                assert!(failure.message.contains("incidence cycle"), "{failure}");
            }
            let mut forged = PolygonSet::from_rings(vec![outer], &accuracy, &mut budget()).unwrap();
            forged.regions[0].holes = holes;
            forged.generated_hole_contacts = contacts;
            let failure = forged.validate(&accuracy, &mut budget()).unwrap_err();
            assert_eq!(failure.code, "touching_contours");
            assert!(failure.message.contains("incidence cycle"), "{failure}");
        }
    }
    #[test]
    fn four_holes_at_one_exact_point_form_an_admissible_incidence_star() {
        let accuracy = AccuracyPolicy::default();
        let rings = vec![
            rect(-10, -10, 20, 20),
            cw(ring(&[(0, 0), (4, 1), (1, 4)])),
            cw(ring(&[(0, 0), (-1, 4), (-4, 1)])),
            cw(ring(&[(0, 0), (-4, -1), (-1, -4)])),
            cw(ring(&[(0, 0), (1, -4), (4, -1)])),
        ];
        let result =
            PolygonSet::from_generated_rings(rings.clone(), &accuracy, &mut budget()).unwrap();
        assert_eq!(result.regions.len(), 1);
        assert_eq!(result.regions[0].holes.len(), 4);
        assert_eq!(result.generated_hole_contacts, vec![Point { x: 0, y: 0 }]);
        assert_eq!(edges(result.rings()), edges(rings.iter()));
        assert!(result.contains_point(Point { x: 0, y: 3 }));
        assert!(!result.contains_point(Point { x: 2, y: 2 }));
        result.validate(&accuracy, &mut budget()).unwrap();
        let reopened: PolygonSet =
            serde_json::from_slice(&serde_json::to_vec(&result).unwrap()).unwrap();
        reopened.validate(&accuracy, &mut budget()).unwrap();
        assert_eq!(result, reopened);
        assert_eq!(
            result
                .validate_source(&accuracy, &mut budget())
                .unwrap_err()
                .code,
            "source_generated_contacts"
        );
        assert_eq!(
            PolygonSet::from_rings(rings, &accuracy, &mut budget())
                .unwrap_err()
                .code,
            "touching_contours"
        );
    }
}
