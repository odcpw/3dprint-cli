//! Thin-wall screening of the exact exported triangles with the existing FM09 thickness
//! kernel. The export mesh becomes a one-object asset whose face i is exported triangle i,
//! so every probe face is directly a feature-map face.
use crate::modeller::measure::artefact::{self, ArtefactRule, Exit, Witness};
use crate::modeller::measure::thickness::{
    RayStatus, SampleHandle, ScreenMode, ThicknessOptions, screen_thickness,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use crate::modeller::measure::{MeasureLimits, Work};
use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject, ModelResult};
use crate::modeller::select::{Connectivity, FaceSet};
use crate::modeller::spatial::{FaceRef, SpatialIndex, SpatialLimits};
use serde_json::{Value, json};

use super::mesh::Tri;

pub struct ThinPolicy {
    pub threshold_mm: f64,
    pub probe_mm: f64,
    pub agreement_tolerance_mm: f64,
    pub max_samples: usize,
    pub max_component_queries: usize,
    pub max_elapsed_ms: u64,
    pub artefact: ArtefactRule,
}

#[derive(Clone, Debug)]
pub struct ThinSample {
    pub face: u32,
    pub point: [f64; 3],
    pub estimate_mm: f64,
    /// FM09 `consistent`: every available estimator agreed.
    pub consistent: bool,
    /// Exported triangle the probe left the material through.
    pub exit_face: Option<u32>,
    /// Crease, coincident-sheet or self-contact witness (see `measure::artefact`).
    pub artefact: Option<Witness>,
}

fn key(p: [f64; 3]) -> [u64; 3] {
    p.map(|c| (c + 0.0).to_bits())
}

/// Two-ring test on the exported triangle soup by exact positions, for the listed
/// (probe face, exit face) pairs only: one pass collects the faces incident to the probe
/// faces' vertices; the exit face is in the two-ring when it shares a vertex with the probe
/// face or with one of those incident faces.
pub fn two_ring_pairs(tris: &[Tri], pairs: &[(u32, u32)]) -> Vec<bool> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let interest: HashSet<[u64; 3]> = pairs
        .iter()
        .flat_map(|&(o, _)| tris[o as usize].iter().map(|p| key(*p)))
        .collect();
    let mut incident: HashMap<[u64; 3], Vec<u32>> = HashMap::with_capacity(interest.len());
    for (i, t) in tris.iter().enumerate() {
        for p in t {
            let k = key(*p);
            if interest.contains(&k) {
                incident.entry(k).or_default().push(i as u32);
            }
        }
    }
    pairs
        .iter()
        .map(|&(o, h)| {
            let theirs: Vec<[u64; 3]> = tris[h as usize].iter().map(|p| key(*p)).collect();
            let shares = |f: u32| tris[f as usize].iter().any(|p| theirs.contains(&key(*p)));
            shares(o)
                || tris[o as usize].iter().any(|p| {
                    incident.get(&key(*p)).is_some_and(|faces| faces.iter().any(|&f| shares(f)))
                })
        })
        .collect()
}

pub struct ThinScreen {
    pub below: Vec<ThinSample>,
    pub report: Value,
}

pub fn export_asset(tris: &[Tri]) -> ModelAsset {
    let mut positions = Vec::with_capacity(tris.len() * 3);
    let mut triangles = Vec::with_capacity(tris.len());
    for (i, t) in tris.iter().enumerate() {
        positions.extend_from_slice(t);
        let b = 3 * i as u32;
        triangles.push([b, b + 1, b + 2]);
    }
    let faces = triangles.len();
    ModelAsset {
        meshes: vec![Mesh {
            id: "export".into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; faces],
        }],
        objects: vec![ModelObject {
            id: "export".into(),
            name: "export".into(),
            mesh: 0,
            transform: IDENTITY,
        }],
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    }
}

/// Deterministic sample faces: every face of the prioritized (fragile) set first, strided
/// to half the budget, then a uniform stride over all faces for the rest.
pub fn sample_faces(face_count: usize, priority: &[u32], max: usize) -> (Vec<u32>, String) {
    let mut chosen = Vec::with_capacity(max.min(face_count));
    let mut taken = vec![false; face_count];
    let half = if priority.is_empty() { 0 } else { max / 2 };
    let pstride = priority.len().div_ceil(half.max(1)).max(1);
    for &f in priority.iter().step_by(pstride).take(half) {
        if !taken[f as usize] {
            taken[f as usize] = true;
            chosen.push(f);
        }
    }
    let rest = max - chosen.len();
    let stride = face_count.div_ceil(rest.max(1)).max(1);
    for f in (0..face_count).step_by(stride) {
        if chosen.len() >= max {
            break;
        }
        if !taken[f] {
            taken[f] = true;
            chosen.push(f as u32);
        }
    }
    chosen.sort_unstable();
    let label = format!(
        "fragile faces stride {pstride} (up to {half}), then all faces stride {stride}; {} of {face_count} faces",
        chosen.len()
    );
    (chosen, label)
}

pub fn screen(tris: &[Tri], faces: &[u32], label: String, policy: &ThinPolicy) -> ModelResult<ThinScreen> {
    let asset = export_asset(tris);
    let limits = MeasureLimits {
        max_bytes: 8 * 1024 * 1024 * 1024,
        max_work_steps: 4_000_000_000,
        max_elapsed_ms: policy.max_elapsed_ms.max(1),
        max_samples: faces.len().max(1),
        max_examples: 32,
        cancellation: None,
    };
    let mut work = Work::new(&limits)?;
    let spatial = SpatialLimits {
        max_triangles: tris.len().max(1),
        max_bytes: 4 * 1024 * 1024 * 1024,
        max_nodes: tris.len().max(1024) * 2,
        max_candidate_tests: u64::MAX / 4,
        max_node_visits: u64::MAX / 4,
        max_elapsed_ms: policy.max_elapsed_ms.max(1),
        ..SpatialLimits::default()
    };
    let index = SpatialIndex::build(&asset, &spatial)?;
    let refs: Vec<FaceRef> = faces
        .iter()
        .map(|&f| FaceRef {
            object: 0,
            mesh: 0,
            face: f as usize,
        })
        .collect();
    let selection = FaceSet::from_sorted_unique(&asset, refs.clone())?;
    let options = ThicknessOptions {
        mode: ScreenMode::Thickness,
        max_distance_mm: policy.probe_mm,
        agreement_tolerance_mm: policy.agreement_tolerance_mm,
        min_thickness_mm: Some(policy.threshold_mm),
        min_clearance_mm: None,
        samples: Some(
            refs.iter()
                .map(|&face| SampleHandle {
                    face,
                    barycentric: None,
                })
                .collect(),
        ),
        connectivity: Connectivity::ExactPosition,
        numeric_tolerance_mm: None,
        max_hits_per_ray: 64,
        max_section_checks: 4,
        max_component_queries: policy.max_component_queries,
    };
    let report = screen_thickness(&asset, &index, &selection, &options, &mut work)?;
    let mut below = Vec::new();
    for s in &report.samples {
        let Some(m) = &s.thickness else { continue };
        let accepted = matches!(m.status, RayStatus::SameWall | RayStatus::NestedWall);
        let Some(estimate) = m.estimate_mm.or(m.ray_mm) else {
            continue;
        };
        if accepted && estimate < policy.threshold_mm {
            below.push((
                ThinSample {
                    face: s.face.face as u32,
                    point: s.point_mm,
                    estimate_mm: estimate,
                    consistent: m.consistent,
                    exit_face: m.hit_face.map(|f| f.face as u32),
                    artefact: None,
                },
                m.opposing_cos,
                m.status == RayStatus::NestedWall || m.same_component == Some(false),
            ));
        }
    }
    // Artefact classification of the near-zero hits only.
    let near: Vec<usize> = (0..below.len())
        .filter(|&i| below[i].0.estimate_mm < policy.artefact.max_mm && below[i].0.exit_face.is_some())
        .collect();
    let pairs: Vec<(u32, u32)> = near.iter().map(|&i| (below[i].0.face, below[i].0.exit_face.unwrap())).collect();
    let rings = two_ring_pairs(tris, &pairs);
    for (&i, ring) in near.iter().zip(rings) {
        let (sample, cos, other) = &mut below[i];
        sample.artefact = artefact::classify(
            &Exit { thickness_mm: sample.estimate_mm, opposing_cos: *cos, other_shell: *other, in_two_ring: ring },
            &policy.artefact,
        );
    }
    let below: Vec<ThinSample> = below.into_iter().map(|(s, _, _)| s).collect();
    let mut witnesses: BTreeMap<&str, usize> = BTreeMap::new();
    for s in &below {
        if let Some(w) = s.artefact {
            *witnesses.entry(w.name()).or_default() += 1;
        }
    }
    let summary = report.thickness.clone();
    Ok(ThinScreen {
        report: json!({
            "kernel": report.schema, "method": report.method, "sampling": label,
            "samples_measured": report.samples_measured, "threshold_mm": policy.threshold_mm,
            "probe_mm": policy.probe_mm, "agreement_tolerance_mm": policy.agreement_tolerance_mm,
            "precision_insufficient": report.precision_insufficient,
            "status_counts": summary.as_ref().map(|s| json!(s.status_counts)),
            "consistent": summary.as_ref().map(|s| s.consistent),
            "sampled_min_consistent_mm": summary.as_ref().and_then(|s| s.sampled_min_consistent_mm),
            "below_threshold_samples": below.len(),
            "below_threshold_consistent": below.iter().filter(|s| s.consistent).count(),
            "below_artefact_floor": near.len(),
            "artefact_witnesses": witnesses,
            "artefact_rule": policy.artefact.describe(),
            "certified_global_minimum": report.certified_global_minimum,
            "component_queries": report.component_queries,
            "shells_checked": report.shells_checked,
        }),
        below,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_is_deterministic_bounded_and_prioritized() {
        let (a, _) = sample_faces(1000, &[5, 6, 7], 10);
        let (b, _) = sample_faces(1000, &[5, 6, 7], 10);
        assert_eq!(a, b);
        assert!(a.len() <= 10);
        for f in [5, 6, 7] {
            assert!(a.contains(&f), "fragile face {f} must be sampled");
        }
        let (all, _) = sample_faces(8, &[], 100);
        assert_eq!(all, (0..8).collect::<Vec<u32>>());
    }

    #[test]
    fn two_ring_on_the_soup_follows_exact_positions() {
        // A fan of unit triangles around the origin plus a far triangle.
        let o = [0.0, 0.0, 0.0];
        let p = |x: f64, y: f64| [x, y, 0.0];
        let tris: Vec<Tri> = vec![
            [o, p(1.0, 0.0), p(0.0, 1.0)],            // 0
            [o, p(0.0, 1.0), p(-1.0, 0.0)],           // 1 shares a vertex with 0
            [p(1.0, 0.0), p(2.0, 0.0), p(1.5, 1.0)],  // 2 shares (1,0) with 0
            [p(2.0, 0.0), p(3.0, 0.0), p(2.5, 1.0)],  // 3 shares (2,0) with 2 only
            [p(9.0, 9.0), p(10.0, 9.0), p(9.0, 10.0)], // 4 far away
            [p(1.0, 0.0 + 1e-12), p(5.0, 5.0), p(6.0, 5.0)], // 5 almost touches 0: not exact
        ];
        let got = two_ring_pairs(&tris, &[(0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (1, 3)]);
        assert_eq!(got, [true, true, true, false, false, false]);
        assert!(two_ring_pairs(&tris, &[]).is_empty());
    }
}
