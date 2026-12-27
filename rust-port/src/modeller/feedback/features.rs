//! Exported-face to named-feature table, and point-evidence mapping through nearest faces.
use super::mesh::{FaceIndex, Tri};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Serialize)]
pub struct FeatureInfo {
    pub id: String,
    pub name: String,
    pub protect: bool,
    pub fragile: bool,
    /// Why the feature counts as fragile: "kind:fragile" (declared on the feature) and/or
    /// "cli:--fragile".
    pub fragile_basis: Vec<String>,
    pub kind: Option<String>,
    pub faces: u64,
}

pub struct FeatureTable {
    pub features: Vec<FeatureInfo>,
    /// Features whose export mapping is unresolved (no exported face identity).
    pub unresolved: Vec<Value>,
    /// Face -> combination index (0 = no feature).
    face_combo: Vec<u32>,
    combos: Vec<Vec<u16>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Share {
    pub id: String,
    pub name: String,
    pub share: f64,
    pub fragile: bool,
    pub protect: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Mapping {
    pub features: Vec<Share>,
    /// Evidence mapped to exported faces that belong to no named feature.
    pub unnamed_share: f64,
    /// Evidence with no exported face within the search radius.
    pub unmapped_share: f64,
    pub evidence_points: usize,
    pub max_face_distance_mm: Option<f64>,
    /// A few exported face indices the evidence mapped to (lowest first).
    pub faces: Vec<u32>,
}
impl Mapping {
    pub fn fragile(&self) -> bool {
        self.features.iter().any(|f| f.fragile && f.share > 0.0)
    }
}

pub fn r4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

impl FeatureTable {
    /// `features`: (info, sorted half-open exported face runs).
    pub fn new(face_count: usize, features: Vec<(FeatureInfo, Vec<[u64; 2]>)>, unresolved: Vec<Value>) -> Result<Self, String> {
        if features.len() > u16::MAX as usize {
            return Err("too many features".into());
        }
        let mut face_combo = vec![0u32; face_count];
        let mut combos: Vec<Vec<u16>> = vec![Vec::new()];
        let mut lookup: HashMap<Vec<u16>, u32> = HashMap::new();
        lookup.insert(Vec::new(), 0);
        let mut infos = Vec::with_capacity(features.len());
        for (fi, (info, runs)) in features.into_iter().enumerate() {
            // Combination transitions for this feature, computed once per source combination.
            let mut step: HashMap<u32, u32> = HashMap::new();
            for [a, b] in runs {
                if b as usize > face_count || a > b {
                    return Err(format!("feature {} run [{a},{b}) outside {face_count} exported faces", info.id));
                }
                for f in a as usize..b as usize {
                    let current = face_combo[f];
                    let next = match step.get(&current) {
                        Some(&n) => n,
                        None => {
                            let mut set = combos[current as usize].clone();
                            set.push(fi as u16);
                            let n = match lookup.get(&set) {
                                Some(&i) => i,
                                None => {
                                    let i = combos.len() as u32;
                                    combos.push(set.clone());
                                    lookup.insert(set, i);
                                    i
                                }
                            };
                            step.insert(current, n);
                            n
                        }
                    };
                    face_combo[f] = next;
                }
            }
            infos.push(info);
        }
        Ok(Self {
            features: infos,
            unresolved,
            face_combo,
            combos,
        })
    }

    pub fn features_of(&self, face: u32) -> &[u16] {
        &self.combos[self.face_combo[face as usize] as usize]
    }

    /// Weighted shares over faces (weights e.g. area or sample count).
    pub fn shares_of_faces(&self, faces: &[(u32, f64)]) -> Mapping {
        let total: f64 = faces.iter().map(|(_, w)| *w).sum();
        let mut by: BTreeMap<u16, f64> = BTreeMap::new();
        let mut unnamed = 0.0;
        for &(f, w) in faces {
            let set = self.features_of(f);
            if set.is_empty() {
                unnamed += w;
            }
            for &i in set {
                *by.entry(i).or_default() += w;
            }
        }
        let mut sample: Vec<u32> = faces.iter().map(|(f, _)| *f).collect();
        sample.sort_unstable();
        sample.dedup();
        sample.truncate(16);
        self.finish(by, unnamed, 0.0, total, faces.len(), None, sample)
    }

    /// Map evidence points (plate frame) through the nearest exported face within `radius`.
    pub fn shares_of_points(&self, tris: &[Tri], index: &FaceIndex, points: &[[f64; 3]], radius: f64) -> Mapping {
        let mut by: BTreeMap<u16, f64> = BTreeMap::new();
        let mut unnamed = 0.0;
        let mut unmapped = 0.0;
        let mut worst: Option<f64> = None;
        let mut faces = Vec::new();
        for &p in points {
            match index.nearest(tris, p, radius) {
                None => unmapped += 1.0,
                Some((f, d)) => {
                    worst = Some(worst.map_or(d, |w: f64| w.max(d)));
                    faces.push(f);
                    let set = self.features_of(f);
                    if set.is_empty() {
                        unnamed += 1.0;
                    }
                    for &i in set {
                        *by.entry(i).or_default() += 1.0;
                    }
                }
            }
        }
        faces.sort_unstable();
        faces.dedup();
        faces.truncate(16);
        self.finish(by, unnamed, unmapped, points.len() as f64, points.len(), worst, faces)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(&self, by: BTreeMap<u16, f64>, unnamed: f64, unmapped: f64, total: f64, points: usize, worst: Option<f64>, faces: Vec<u32>) -> Mapping {
        let mut features: Vec<Share> = by
            .into_iter()
            .map(|(i, w)| {
                let info = &self.features[i as usize];
                Share {
                    id: info.id.clone(),
                    name: info.name.clone(),
                    share: if total > 0.0 { r4(w / total) } else { 0.0 },
                    fragile: info.fragile,
                    protect: info.protect,
                }
            })
            .collect();
        features.sort_by(|a, b| b.share.total_cmp(&a.share).then_with(|| a.id.cmp(&b.id)));
        Mapping {
            features,
            unnamed_share: if total > 0.0 { r4(unnamed / total) } else { 0.0 },
            unmapped_share: if total > 0.0 { r4(unmapped / total) } else { 0.0 },
            evidence_points: points,
            max_face_distance_mm: worst.map(r4),
            faces,
        }
    }

    pub fn describe(&self) -> Value {
        json!({"features": self.features, "unresolved": self.unresolved})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, fragile: bool) -> FeatureInfo {
        FeatureInfo {
            id: id.into(),
            name: format!("name-{id}"),
            protect: false,
            fragile,
            fragile_basis: vec![],
            kind: None,
            faces: 0,
        }
    }

    #[test]
    fn overlapping_features_share_faces_and_unnamed_is_separate() {
        let t = FeatureTable::new(
            10,
            vec![(info("f0001", false), vec![[0, 4]]), (info("f0002", true), vec![[2, 6]])],
            vec![],
        )
        .unwrap();
        assert_eq!(t.features_of(3), &[0, 1]);
        assert!(t.features_of(8).is_empty());
        let m = t.shares_of_faces(&[(1, 1.0), (3, 1.0), (5, 1.0), (9, 1.0)]);
        // Equal shares order by id: faces 1,3 are in f0001, faces 3,5 in f0002.
        assert_eq!(m.features[0].id, "f0001");
        assert_eq!(m.features[1].id, "f0002");
        assert_eq!(m.features[0].share, 0.5);
        assert_eq!(m.features[1].share, 0.5);
        assert_eq!(m.unnamed_share, 0.25);
        assert!(m.fragile());
        let m = t.shares_of_faces(&[(4, 3.0), (0, 1.0)]);
        assert_eq!((m.features[0].id.as_str(), m.features[0].share), ("f0002", 0.75));
        assert!(FeatureTable::new(3, vec![(info("x", false), vec![[2, 5]])], vec![]).is_err());
    }
}
