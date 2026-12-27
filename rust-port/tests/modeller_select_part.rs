//! X1: part-level selection of named anatomy, and located truncation of box/distance cuts.
//!
//! The analytic model is authored here, not read back from the implementation: a 40 mm cube
//! whose +Z face carries a cylindrical horn (r 3, h 12) and whose +X face carries a cone ear
//! (base r 4, h 10). Every face of the cube is a polar grid around its centre (or around the
//! protrusion's base ring), so the protrusions share their base ring vertices with the cube and
//! the expected protrusion faces are known exactly from construction.
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use threedp_rs::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
use threedp_rs::modeller::select::{self, Connectivity, PartProfile, Query, SelectLimits, SelectOptions};
use threedp_rs::modeller::spatial::FaceRef;

type P = [f64; 3];

struct Builder {
    positions: Vec<P>,
    index: HashMap<[i64; 3], u32>,
    triangles: Vec<[u32; 3]>,
}

impl Builder {
    fn new() -> Self {
        Self { positions: Vec::new(), index: HashMap::new(), triangles: Vec::new() }
    }
    /// Weld by position (1e-9 mm grid) so shared rings and cube edges are one vertex.
    fn vertex(&mut self, p: P) -> u32 {
        let key = p.map(|x| (x * 1e9).round() as i64);
        if let Some(&i) = self.index.get(&key) {
            return i;
        }
        let i = self.positions.len() as u32;
        self.positions.push(p);
        self.index.insert(key, i);
        i
    }
    fn tri(&mut self, a: u32, b: u32, c: u32) -> usize {
        self.triangles.push([a, b, c]);
        self.triangles.len() - 1
    }
}

const R: f64 = 20.0;
const N: usize = 32; // rays per face (multiple of 8, so the square's corners are rays)
const M: usize = 8; // rings per face

struct Frame {
    n: P,
    u: P,
    v: P,
}
fn at(f: &Frame, u: f64, v: f64, w: f64) -> P {
    std::array::from_fn(|k| f.n[k] * (R + w) + f.u[k] * u + f.v[k] * v)
}
fn ray(k: usize) -> (f64, f64) {
    let t = 2.0 * std::f64::consts::PI * (k % N) as f64 / N as f64;
    (t.cos(), t.sin())
}
/// Square boundary point on ray k (exact at the corners and edge midpoints).
fn boundary(k: usize) -> (f64, f64) {
    let (c, s) = ray(k);
    let m = c.abs().max(s.abs());
    let snap = |x: f64| if (x.abs() - 1.0).abs() < 1e-12 { x.signum() } else if x.abs() < 1e-12 { 0.0 } else { x };
    (snap(c / m) * R, snap(s / m) * R)
}

/// One cube face as a polar grid; `hole` = Some(r) leaves a circular opening of radius r and
/// returns its ring vertices (ray order).
fn face(b: &mut Builder, f: &Frame, hole: Option<f64>) -> Vec<u32> {
    let mut rings: Vec<Vec<u32>> = Vec::new();
    let inner = |k: usize, j: usize, hole: Option<f64>| -> (f64, f64) {
        let (bu, bv) = boundary(k);
        let (cu, cv) = ray(k);
        let (hu, hv) = match hole {
            Some(r) => (r * cu, r * cv),
            None => (0.0, 0.0),
        };
        let t = j as f64 / M as f64;
        (hu + t * (bu - hu), hv + t * (bv - hv))
    };
    let first = if hole.is_some() { 0 } else { 1 };
    for j in first..=M {
        let ring: Vec<u32> = (0..N)
            .map(|k| {
                let (u, v) = inner(k, j, hole);
                b.vertex(at(f, u, v, 0.0))
            })
            .collect();
        rings.push(ring);
    }
    if hole.is_none() {
        let c = b.vertex(at(f, 0.0, 0.0, 0.0));
        for k in 0..N {
            b.tri(c, rings[0][k], rings[0][(k + 1) % N]);
        }
    }
    for j in 0..rings.len() - 1 {
        for k in 0..N {
            let k1 = (k + 1) % N;
            let (a, bb, c, d) = (rings[j][k], rings[j + 1][k], rings[j + 1][k1], rings[j][k1]);
            b.tri(a, bb, c);
            b.tri(a, c, d);
        }
    }
    rings[0].clone()
}

/// A tube from the base ring (radius r0) up to height h, ending in a cap (r1 > 0) or an apex.
fn protrusion(b: &mut Builder, f: &Frame, base: &[u32], r0: f64, r1: f64, h: f64, rows: usize) -> BTreeSet<usize> {
    let mut faces = BTreeSet::new();
    let mut prev: Vec<u32> = base.to_vec();
    for i in 1..=rows {
        let t = i as f64 / rows as f64;
        let r = r0 + t * (r1 - r0);
        if r <= 0.0 {
            let apex = b.vertex(at(f, 0.0, 0.0, h));
            for k in 0..N {
                faces.insert(b.tri(prev[k], prev[(k + 1) % N], apex));
            }
            return faces;
        }
        let ring: Vec<u32> = (0..N)
            .map(|k| {
                let (c, s) = ray(k);
                b.vertex(at(f, r * c, r * s, t * h))
            })
            .collect();
        for k in 0..N {
            let k1 = (k + 1) % N;
            faces.insert(b.tri(prev[k], prev[k1], ring[k1]));
            faces.insert(b.tri(prev[k], ring[k1], ring[k]));
        }
        prev = ring;
    }
    let cap = b.vertex(at(f, 0.0, 0.0, h));
    for k in 0..N {
        faces.insert(b.tri(cap, prev[k], prev[(k + 1) % N]));
    }
    faces
}

struct Analytic {
    positions: Vec<P>,
    triangles: Vec<[u32; 3]>,
    horn: BTreeSet<usize>,
    ear: BTreeSet<usize>,
    horn_cap: usize,
    ear_apex: usize,
    bottom_centre: usize,
    beside_horn: usize,
}

fn analytic() -> Analytic {
    let mut b = Builder::new();
    let top = Frame { n: [0.0, 0.0, 1.0], u: [1.0, 0.0, 0.0], v: [0.0, 1.0, 0.0] };
    let bottom = Frame { n: [0.0, 0.0, -1.0], u: [1.0, 0.0, 0.0], v: [0.0, -1.0, 0.0] };
    let px = Frame { n: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], v: [0.0, 0.0, 1.0] };
    let nx = Frame { n: [-1.0, 0.0, 0.0], u: [0.0, 0.0, 1.0], v: [0.0, 1.0, 0.0] };
    let py = Frame { n: [0.0, 1.0, 0.0], u: [0.0, 0.0, 1.0], v: [1.0, 0.0, 0.0] };
    let ny = Frame { n: [0.0, -1.0, 0.0], u: [1.0, 0.0, 0.0], v: [0.0, 0.0, 1.0] };
    let top_first = b.triangles.len();
    let horn_ring = face(&mut b, &top, Some(3.0));
    let beside_horn = top_first; // first quad of the first ring: touches the horn base ring
    let bottom_first = b.triangles.len();
    face(&mut b, &bottom, None);
    let bottom_centre = bottom_first; // a fan triangle at the bottom face's centre
    let ear_ring = face(&mut b, &px, Some(4.0));
    face(&mut b, &nx, None);
    face(&mut b, &py, None);
    face(&mut b, &ny, None);
    let horn = protrusion(&mut b, &top, &horn_ring, 3.0, 3.0, 12.0, 12);
    let ear = protrusion(&mut b, &px, &ear_ring, 4.0, 0.0, 10.0, 10);
    let horn_cap = *horn.iter().max().unwrap(); // last cap triangle
    let ear_apex = *ear.iter().max().unwrap(); // last apex triangle
    Analytic {
        positions: b.positions,
        triangles: b.triangles,
        horn,
        ear,
        horn_cap,
        ear_apex,
        bottom_centre,
        beside_horn,
    }
}

fn asset(a: &Analytic) -> ModelAsset {
    let n = a.triangles.len();
    ModelAsset {
        meshes: vec![Mesh {
            id: "m".into(),
            positions: a.positions.clone(),
            triangles: a.triangles.clone(),
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }],
        objects: vec![ModelObject { id: "o".into(), name: "o".into(), mesh: 0, transform: IDENTITY }],
        materials: Vec::new(),
        textures: Vec::new(),
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: Vec::new(),
    }
}

fn face_ref(f: usize) -> FaceRef {
    FaceRef { object: 0, mesh: 0, face: f }
}
fn part(seed: usize) -> Query {
    Query::Part { seed: face_ref(seed), connectivity: Connectivity::ExactPosition, choose: None, profile: None }
}
fn members(sel: &select::Selection) -> BTreeSet<usize> {
    sel.set.faces().iter().map(|f| f.face).collect()
}

#[test]
fn analytic_model_is_closed_and_welded() {
    let a = analytic();
    // Every edge is used exactly twice: one closed manifold surface.
    let mut uses: HashMap<(u32, u32), u32> = HashMap::new();
    for t in &a.triangles {
        for k in 0..3 {
            let (x, y) = (t[k], t[(k + 1) % 3]);
            *uses.entry((x.min(y), x.max(y))).or_default() += 1;
        }
    }
    assert!(uses.values().all(|&c| c == 2), "open or non-manifold analytic mesh");
    assert_eq!(a.horn.len(), N * 2 * 12 + N);
    assert_eq!(a.ear.len(), N * 2 * 9 + N);
}

#[test]
fn part_from_the_horn_tip_is_exactly_the_cylinder() {
    let a = analytic();
    let sel = select::select(&asset(&a), &part(a.horn_cap), &SelectOptions::default()).unwrap();
    assert_eq!(members(&sel), a.horn, "horn part differs from the authored cylinder faces");
    let report = &sel.report.parts[0];
    assert_eq!(report.status, "part");
    let chosen = &report.candidates[report.chosen.unwrap()];
    // The neck is the base ring: perimeter of the 32-gon of radius 3 at the top face (z = 20).
    let ring = 2.0 * 32.0 * 3.0 * (std::f64::consts::PI / 32.0).sin();
    assert!((chosen.neck.perimeter_mm - ring).abs() < 1e-6, "{}", chosen.neck.perimeter_mm);
    assert!((chosen.neck.centroid_mm[2] - R).abs() < 1e-9);
    assert!(chosen.contains_seed && !chosen.seed_at_junction);
    // Its natural neck: the selection boundary has no geometric cut.
    let boundary = sel.report.boundary.as_ref().unwrap();
    assert_eq!(boundary.cut_edges, 0);
    assert_eq!(boundary.boundary_edges, N as u64);
}

#[test]
fn part_from_the_cone_tip_is_exactly_the_cone() {
    let a = analytic();
    let sel = select::select(&asset(&a), &part(a.ear_apex), &SelectOptions::default()).unwrap();
    assert_eq!(members(&sel), a.ear, "ear part differs from the authored cone faces");
    let neck = &sel.report.parts[0].candidates[0].neck;
    assert!((neck.centroid_mm[0] - R).abs() < 1e-9, "{:?}", neck.centroid_mm);
}

#[test]
fn a_seed_on_the_flat_body_returns_no_part() {
    let a = analytic();
    let err = select::select(&asset(&a), &part(a.bottom_centre), &SelectOptions::default()).unwrap_err();
    assert_eq!(err.code, "selection_part_none", "{err:?}");
    assert_eq!(err.exit_code, 1);
    let details = err.details.unwrap();
    assert_eq!(details["part"]["status"], "none");
    // The parts it can see are listed, none of them contains the seed.
    for c in details["part"]["candidates"].as_array().unwrap() {
        assert_eq!(c["contains_seed"], false, "{c}");
    }
}

#[test]
fn a_seed_at_the_horn_junction_returns_alternatives_not_a_choice() {
    let a = analytic();
    let err = select::select(&asset(&a), &part(a.beside_horn), &SelectOptions::default()).unwrap_err();
    assert_eq!(err.code, "selection_part_ambiguous", "{err:?}");
    assert_eq!(err.exit_code, 2);
    let details = err.details.unwrap();
    let candidates = details["part"]["candidates"].as_array().unwrap();
    assert!(!candidates.is_empty());
    assert_eq!(details["part"]["chosen"], Value::Null);
    // The horn is among the alternatives, flagged as a junction the seed touches and not
    // containing it: its (unrefined, level-curve) neck lies at the horn base, r 3 around z = 20.
    let rank = candidates
        .iter()
        .position(|c| {
            let n = &c["neck"]["centroid_mm"];
            c["seed_at_junction"] == true
                && c["contains_seed"] == false
                && (n[2].as_f64().unwrap() - R).abs() < 3.0
                && n[0].as_f64().unwrap().hypot(n[1].as_f64().unwrap()) < 3.0
        })
        .unwrap_or_else(|| panic!("horn alternative missing: {}", details["part"]));
    // Choosing that ranked alternative explicitly selects exactly the horn.
    let chosen = Query::Part { seed: face_ref(a.beside_horn), connectivity: Connectivity::ExactPosition, choose: Some(rank), profile: None };
    let sel = select::select(&asset(&a), &chosen, &SelectOptions::default()).unwrap();
    assert_eq!(members(&sel), a.horn);
    assert_eq!(sel.report.parts[0].chosen_by, "choose");
}

/// A strip from ring `a` to ring `b` (same ray order), oriented as `protrusion` orients its walls,
/// so a strip continuing a strip keeps one consistent orientation.
fn strip(b: &mut Builder, a: &[u32], next: &[u32], faces: &mut BTreeSet<usize>) {
    for k in 0..N {
        let k1 = (k + 1) % N;
        faces.insert(b.tri(a[k], a[k1], next[k1]));
        faces.insert(b.tri(a[k], next[k1], next[k]));
    }
}
fn ring_at(b: &mut Builder, f: &Frame, r: f64, w: f64) -> Vec<u32> {
    (0..N)
        .map(|k| {
            let (c, s) = ray(k);
            b.vertex(at(f, r * c, r * s, w))
        })
        .collect()
}

/// A 40 mm cube whose +Y face carries a cup ear: an outer wall rising from the base ring (r 6)
/// to 6 mm, a flat rim to r 5, an inner wall narrowing to r 1.5 at 1.5 mm and a floor.
/// The cup is as wide as it is tall and hollow, like a rolled ear: from its rim,
/// level curves reach the base on the near side while the far rim is still unswept.
struct Cup {
    positions: Vec<P>,
    triangles: Vec<[u32; 3]>,
    cup: BTreeSet<usize>,
    rim: usize,
    bottom_centre: usize,
}

fn cup_model() -> Cup {
    let mut b = Builder::new();
    let top = Frame { n: [0.0, 0.0, 1.0], u: [1.0, 0.0, 0.0], v: [0.0, 1.0, 0.0] };
    let bottom = Frame { n: [0.0, 0.0, -1.0], u: [1.0, 0.0, 0.0], v: [0.0, -1.0, 0.0] };
    let px = Frame { n: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], v: [0.0, 0.0, 1.0] };
    let nx = Frame { n: [-1.0, 0.0, 0.0], u: [0.0, 0.0, 1.0], v: [0.0, 1.0, 0.0] };
    let py = Frame { n: [0.0, 1.0, 0.0], u: [0.0, 0.0, 1.0], v: [1.0, 0.0, 0.0] };
    let ny = Frame { n: [0.0, -1.0, 0.0], u: [1.0, 0.0, 0.0], v: [0.0, 0.0, 1.0] };
    face(&mut b, &top, None);
    let bottom_first = b.triangles.len();
    face(&mut b, &bottom, None);
    face(&mut b, &px, None);
    face(&mut b, &nx, None);
    let base = face(&mut b, &py, Some(6.0));
    face(&mut b, &ny, None);
    let mut cup = BTreeSet::new();
    let mut prev = base;
    for i in 1..=6 {
        let t = i as f64 / 6.0;
        let next = ring_at(&mut b, &py, 6.0, 6.0 * t);
        strip(&mut b, &prev, &next, &mut cup);
        prev = next;
    }
    let rim = b.triangles.len();
    let inner_top = ring_at(&mut b, &py, 5.0, 6.0);
    strip(&mut b, &prev, &inner_top, &mut cup);
    prev = inner_top;
    for i in 1..=6 {
        let t = i as f64 / 6.0;
        let next = ring_at(&mut b, &py, 5.0 - 3.5 * t, 6.0 - 4.5 * t);
        strip(&mut b, &prev, &next, &mut cup);
        prev = next;
    }
    let centre = b.vertex(at(&py, 0.0, 0.0, 1.5));
    for k in 0..N {
        cup.insert(b.tri(centre, prev[k], prev[(k + 1) % N]));
    }
    Cup { positions: b.positions, triangles: b.triangles, cup, rim, bottom_centre: bottom_first }
}

fn cup_asset(c: &Cup) -> ModelAsset {
    asset(&Analytic {
        positions: c.positions.clone(),
        triangles: c.triangles.clone(),
        horn: BTreeSet::new(),
        ear: BTreeSet::new(),
        horn_cap: 0,
        ear_apex: 0,
        bottom_centre: c.bottom_centre,
        beside_horn: 0,
    })
}

fn part_with(seed: usize, edit: impl FnOnce(&mut PartProfile)) -> Query {
    let mut profile = PartProfile::default_profile();
    edit(&mut profile);
    Query::Part { seed: face_ref(seed), connectivity: Connectivity::ExactPosition, choose: None, profile: Some(Box::new(profile)) }
}

#[test]
fn a_cup_ear_whose_level_curves_never_neck_is_found_by_refined_probes() {
    let c = cup_model();
    let a = cup_asset(&c);
    let sel = select::select(&a, &part(c.rim), &SelectOptions::default()).unwrap();
    assert_eq!(members(&sel), c.cup, "cup part differs from the authored cup faces");
    let report = &sel.report.parts[0];
    let chosen = &report.candidates[report.chosen.unwrap()];
    // Found by a probe: the seed sweep's level curves formed no neck, a refined probe did.
    assert_eq!(report.sweeps[0].necks, 0);
    let probes = report.sweeps[0].probes.as_ref().unwrap();
    assert!(probes.rows.iter().any(|r| r.neck), "{probes:?}");
    // That probe part was then settled from its apex (the cup floor), where the level curves
    // do form a neck at the base ring.
    let settle = report.settle.as_ref().expect("settled");
    assert!(settle.match_overlap.unwrap() >= 0.5, "{settle:?}");
    assert_eq!(chosen.origin, "settled");
    // The neck is the base ring: the 32-gon of radius 6 on the +Y face (y = 20).
    let ring = 2.0 * 32.0 * 6.0 * (std::f64::consts::PI / 32.0).sin();
    assert!((chosen.neck.perimeter_mm - ring).abs() < 1e-6, "{}", chosen.neck.perimeter_mm);
    assert!((chosen.neck.centroid_mm[1] - R).abs() < 1e-9, "{:?}", chosen.neck.centroid_mm);
    assert_eq!(sel.report.boundary.as_ref().unwrap().cut_edges, 0);
}

#[test]
fn with_probes_disabled_the_cup_ear_is_not_a_part() {
    // Planted negative: the same seed without the probe fallback finds no part (the level
    // curves alone cannot see this protrusion), so the positive above is the probes' doing.
    let c = cup_model();
    let q = part_with(c.rim, |p| p.probe.enabled = false);
    let err = select::select(&cup_asset(&c), &q, &SelectOptions::default()).unwrap_err();
    assert_eq!(err.code, "selection_part_none", "{err:?}");
    let details = err.details.unwrap();
    assert!(details["part"]["sweeps"][0]["probes"].is_null(), "{}", details["part"]["sweeps"][0]);
}

#[test]
fn probes_find_no_part_on_the_flat_body_of_the_cup_model() {
    // Planted negative: the probes run (no level-curve part contains the seed) and reject every
    // refined cut on the plain face.
    let c = cup_model();
    let err = select::select(&cup_asset(&c), &part(c.bottom_centre), &SelectOptions::default()).unwrap_err();
    assert_eq!(err.code, "selection_part_none", "{err:?}");
    let details = err.details.unwrap();
    let probes = &details["part"]["sweeps"][0]["probes"];
    let rows = probes["rows"].as_array().unwrap();
    assert!(!rows.is_empty(), "{probes}");
    assert!(rows.iter().all(|r| r["neck"] == false), "{probes}");
}

#[test]
fn part_queries_work_within_their_own_bound_and_other_queries_keep_theirs() {
    let a = analytic();
    let tight = SelectOptions {
        limits: SelectLimits { max_work_steps: 10_000, ..SelectLimits::default() },
        ..SelectOptions::default()
    };
    // A part query works within max_part_work_steps, not max_work_steps.
    let sel = select::select(&asset(&a), &part(a.horn_cap), &tight).unwrap();
    assert_eq!(members(&sel), a.horn);
    // A grow still stops on max_work_steps (the larger part bound does not widen it).
    let grow: Query = serde_json::from_value(json!({"kind":"grow","seeds":[face_ref(a.horn_cap)],
        "connectivity":"exact_position","max_distance_mm":100.0,"require_single_component":true})).unwrap();
    let err = select::select(&asset(&a), &grow, &tight).unwrap_err();
    assert_eq!((err.code.as_str(), err.field.as_deref()), ("selection_budget_exceeded", Some("max_work_steps")));
    // And a part query stops on its own bound, named in the refusal.
    let part_tight = SelectOptions {
        limits: SelectLimits { max_part_work_steps: 10_000, ..SelectLimits::default() },
        ..SelectOptions::default()
    };
    let err = select::select(&asset(&a), &part(a.horn_cap), &part_tight).unwrap_err();
    assert_eq!((err.code.as_str(), err.field.as_deref()), ("selection_budget_exceeded", Some("max_part_work_steps")));
    assert_eq!(SelectLimits::default().max_work_steps, 200_000_000);
}

fn grow_within(a: &Analytic, z_hi: f64) -> Query {
    serde_json::from_value(json!({"kind":"grow","seeds":[face_ref(a.horn_cap)],"connectivity":"exact_position",
        "max_distance_mm":100.0,"require_single_component":true,
        "within":{"kind":"bounds","frame":"world","lo_mm":[-5.0,-5.0,26.0],"hi_mm":[5.0,5.0,z_hi],"rule":"all_corners"}}))
    .unwrap()
}

#[test]
fn a_box_cut_through_the_horn_is_reported_with_its_location() {
    let a = analytic();
    let sel = select::select(&asset(&a), &grow_within(&a, 40.0), &SelectOptions::default()).unwrap();
    let growth = &sel.report.growth[0];
    assert!(growth.within_truncated, "{growth:?}");
    assert!(!growth.distance_truncated);
    let cut = growth.cuts.iter().find(|c| c.kind == "within").unwrap();
    // The box floor z = 26 falls on the ring at z = 26 (rows are 1 mm): the cut is that ring.
    assert_eq!(cut.cut_edges, N as u64);
    assert_eq!(cut.faces_on_cut, N as u64 * 1, "{cut:?}");
    let c = cut.centroid_mm.unwrap();
    assert!((c[2] - 26.0).abs() < 1e-9 && c[0].abs() < 1e-9 && c[1].abs() < 1e-9, "{c:?}");
    let boundary = sel.report.boundary.as_ref().unwrap();
    assert_eq!(boundary.cut_edges, N as u64);
    assert_eq!(boundary.natural_edges, 0);
    // Planted control: a box holding the whole horn and some cube top truncates nowhere on the
    // horn, and a part query has a natural boundary only.
    let whole = select::select(&asset(&a), &part(a.horn_cap), &SelectOptions::default()).unwrap();
    assert_eq!(whole.report.boundary.as_ref().unwrap().cut_edges, 0);
}

#[test]
fn a_distance_limited_grow_reports_a_distance_cut() {
    let a = analytic();
    let q: Query = serde_json::from_value(json!({"kind":"grow","seeds":[face_ref(a.horn_cap)],
        "connectivity":"exact_position","max_distance_mm":4.0,"require_single_component":true})).unwrap();
    let sel = select::select(&asset(&a), &q, &SelectOptions::default()).unwrap();
    let growth = &sel.report.growth[0];
    assert!(growth.distance_truncated && !growth.within_truncated, "{growth:?}");
    let boundary = sel.report.boundary.as_ref().unwrap();
    assert!(boundary.cut_edges > 0 && boundary.cuts.iter().all(|c| c.kind == "distance"));
}

// ------------------------------------------------------------------ settling: same part from any tip seed

/// Smooth bump: 1 at `centre`, falling to 0 at `centre +- half` (cos^2 window).
fn bump(z: f64, centre: f64, half: f64) -> f64 {
    let u = (z - centre) / half;
    if u.abs() >= 1.0 { 0.0 } else { (std::f64::consts::FRAC_PI_2 * u).cos().powi(2) }
}

/// A 40 mm cube whose +Z face carries a grooved horn: a cone from the base ring (r 4) to an apex
/// 16 mm up, with a 12% groove 6 mm up and a 7% groove 1.6 mm up (a spiral horn's grooves, seen
/// as rings). From the tip, the level-curve score has its lowest minimum at the upper groove and
/// only the root flares, so a sweep from the tip cuts at the upper groove: the upper horn.
struct Grooved {
    positions: Vec<P>,
    triangles: Vec<[u32; 3]>,
    horn: BTreeSet<usize>,
    /// Faces 1 mm or more above the upper groove's middle ring (z > 7 mm over the cube top).
    upper: BTreeSet<usize>,
    apex_mm: P,
}

const GROOVED_ROWS: usize = 64;

fn grooved_model() -> Grooved {
    let mut b = Builder::new();
    let top = Frame { n: [0.0, 0.0, 1.0], u: [1.0, 0.0, 0.0], v: [0.0, 1.0, 0.0] };
    let bottom = Frame { n: [0.0, 0.0, -1.0], u: [1.0, 0.0, 0.0], v: [0.0, -1.0, 0.0] };
    let px = Frame { n: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], v: [0.0, 0.0, 1.0] };
    let nx = Frame { n: [-1.0, 0.0, 0.0], u: [0.0, 0.0, 1.0], v: [0.0, 1.0, 0.0] };
    let py = Frame { n: [0.0, 1.0, 0.0], u: [0.0, 0.0, 1.0], v: [1.0, 0.0, 0.0] };
    let ny = Frame { n: [0.0, -1.0, 0.0], u: [1.0, 0.0, 0.0], v: [0.0, 0.0, 1.0] };
    let base = face(&mut b, &top, Some(4.0));
    face(&mut b, &bottom, None);
    face(&mut b, &px, None);
    face(&mut b, &nx, None);
    face(&mut b, &py, None);
    face(&mut b, &ny, None);
    let h = 16.0;
    let radius = |z: f64| 4.0 * (1.0 - z / h) * (1.0 - 0.12 * bump(z, 6.0, 0.8) - 0.07 * bump(z, 1.6, 0.8));
    let mut horn = BTreeSet::new();
    let mut upper = BTreeSet::new();
    let mut prev = base;
    for i in 1..GROOVED_ROWS {
        let z = h * i as f64 / GROOVED_ROWS as f64;
        let next = ring_at(&mut b, &top, radius(z), z);
        let first = b.triangles.len();
        strip(&mut b, &prev, &next, &mut horn);
        if z > 7.0 + 1e-9 {
            upper.extend(first..b.triangles.len());
        }
        prev = next;
    }
    let apex = b.vertex(at(&top, 0.0, 0.0, h));
    for k in 0..N {
        let f = b.tri(prev[k], prev[(k + 1) % N], apex);
        horn.insert(f);
        upper.insert(f);
    }
    Grooved { positions: b.positions, triangles: b.triangles, horn, upper, apex_mm: at(&top, 0.0, 0.0, h) }
}

fn grooved_asset(m: &Grooved) -> ModelAsset {
    asset(&Analytic {
        positions: m.positions.clone(),
        triangles: m.triangles.clone(),
        horn: BTreeSet::new(),
        ear: BTreeSet::new(),
        horn_cap: 0,
        ear_apex: 0,
        bottom_centre: 0,
        beside_horn: 0,
    })
}

/// Every face whose centroid lies within `radius` mm of `p`.
fn faces_near(positions: &[P], triangles: &[[u32; 3]], p: P, radius: f64) -> Vec<usize> {
    (0..triangles.len())
        .filter(|&f| {
            let c: P = std::array::from_fn(|k| triangles[f].iter().map(|&v| positions[v as usize][k]).sum::<f64>() / 3.0);
            (0..3).map(|k| (c[k] - p[k]).powi(2)).sum::<f64>().sqrt() <= radius
        })
        .collect()
}

#[test]
fn grooved_model_is_closed() {
    let m = grooved_model();
    let mut uses: HashMap<(u32, u32), u32> = HashMap::new();
    for t in &m.triangles {
        for k in 0..3 {
            let (x, y) = (t[k], t[(k + 1) % 3]);
            *uses.entry((x.min(y), x.max(y))).or_default() += 1;
        }
    }
    assert!(uses.values().all(|&c| c == 2), "open or non-manifold grooved mesh");
    assert_eq!(m.horn.len(), N * 2 * (GROOVED_ROWS - 1) + N);
    assert!(m.upper.len() * 5 < m.horn.len() * 3 && !m.upper.is_empty());
}

#[test]
fn every_seed_near_the_tip_of_a_grooved_horn_gets_the_whole_horn() {
    let m = grooved_model();
    let a = grooved_asset(&m);
    let seeds = faces_near(&m.positions, &m.triangles, m.apex_mm, 2.0);
    assert!(seeds.len() >= 2 * N, "{} seeds", seeds.len());
    // Every fifth face within 2 mm of the apex, all around and down the tip.
    for &seed in seeds.iter().step_by(5) {
        let sel = select::select(&a, &part(seed), &SelectOptions::default()).unwrap_or_else(|e| panic!("seed {seed}: {e:?}"));
        assert_eq!(members(&sel), m.horn, "seed {seed}: part differs from the authored grooved horn");
        let report = &sel.report.parts[0];
        assert_eq!(report.status, "part");
        let settle = report.settle.as_ref().expect("settled");
        // The canonical sweep found the upper groove and the root; the taper rule chose the root.
        assert!(settle.chain.len() >= 2, "seed {seed}: {settle:?}");
        let chosen = settle.chosen.unwrap();
        assert_eq!(settle.chain[chosen].faces as usize, m.horn.len());
        assert!(settle.chain.iter().any(|r| (r.faces as usize) < m.horn.len()), "{settle:?}");
        assert_eq!(sel.report.boundary.as_ref().unwrap().cut_edges, 0);
    }
}

#[test]
fn without_settling_a_tip_seed_silently_gets_only_the_upper_grooved_horn() {
    // Planted negatives: the seed sweep alone cuts at the upper groove (the X1 defect on the
    // spiral horn), and settling without the taper rule keeps that inner cut too.
    let m = grooved_model();
    let a = grooved_asset(&m);
    let seed = *m.upper.iter().max().unwrap(); // an apex fan triangle
    for (what, q) in [
        ("settle disabled", part_with(seed, |p| p.settle.enabled = false)),
        ("taper disabled", part_with(seed, |p| p.settle.taper = false)),
    ] {
        let sel = select::select(&a, &q, &SelectOptions::default()).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        let got = members(&sel);
        assert!(got.is_subset(&m.horn) && got.len() < m.horn.len(), "{what}: {} of {} horn faces", got.len(), m.horn.len());
        // Everything above the upper groove is in, nothing below the lower groove is.
        assert!(m.upper.is_subset(&got), "{what}");
        assert!(got.len() < m.horn.len() * 3 / 4, "{what}: {} faces", got.len());
        // ... and it is published as a natural part: only settling makes it the whole horn.
        assert_eq!(sel.report.boundary.as_ref().unwrap().cut_edges, 0, "{what}");
    }
}

/// A 40 mm cube whose +Z face carries a mushroom: a stalk (r 1.5, 10 mm) under a cap 8 mm in
/// radius and 1 mm thick. The cap meets the stalk at a cross-section minimum.
struct Mushroom {
    positions: Vec<P>,
    triangles: Vec<[u32; 3]>,
    cap: BTreeSet<usize>,
    stalk: BTreeSet<usize>,
    cap_top: usize,
}

fn mushroom_model() -> Mushroom {
    let mut b = Builder::new();
    let top = Frame { n: [0.0, 0.0, 1.0], u: [1.0, 0.0, 0.0], v: [0.0, 1.0, 0.0] };
    let bottom = Frame { n: [0.0, 0.0, -1.0], u: [1.0, 0.0, 0.0], v: [0.0, -1.0, 0.0] };
    let px = Frame { n: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], v: [0.0, 0.0, 1.0] };
    let nx = Frame { n: [-1.0, 0.0, 0.0], u: [0.0, 0.0, 1.0], v: [0.0, 1.0, 0.0] };
    let py = Frame { n: [0.0, 1.0, 0.0], u: [0.0, 0.0, 1.0], v: [1.0, 0.0, 0.0] };
    let ny = Frame { n: [0.0, -1.0, 0.0], u: [1.0, 0.0, 0.0], v: [0.0, 0.0, 1.0] };
    let base = face(&mut b, &top, Some(1.5));
    face(&mut b, &bottom, None);
    face(&mut b, &px, None);
    face(&mut b, &nx, None);
    face(&mut b, &py, None);
    face(&mut b, &ny, None);
    let mut stalk = BTreeSet::new();
    let mut cap = BTreeSet::new();
    let mut prev = base;
    for i in 1..=10 {
        let next = ring_at(&mut b, &top, 1.5, i as f64);
        strip(&mut b, &prev, &next, &mut stalk);
        prev = next;
    }
    // Underside: out from the stalk to the rim at w = 10, then the rim up to w = 11.
    for i in 1..=8 {
        let next = ring_at(&mut b, &top, 1.5 + 6.5 * i as f64 / 8.0, 10.0);
        strip(&mut b, &prev, &next, &mut cap);
        prev = next;
    }
    let next = ring_at(&mut b, &top, 8.0, 11.0);
    strip(&mut b, &prev, &next, &mut cap);
    prev = next;
    // Top: in from the rim to the centre at w = 11.
    for i in 1..8 {
        let next = ring_at(&mut b, &top, 8.0 * (1.0 - i as f64 / 8.0), 11.0);
        strip(&mut b, &prev, &next, &mut cap);
        prev = next;
    }
    let centre = b.vertex(at(&top, 0.0, 0.0, 11.0));
    let mut cap_top = 0;
    for k in 0..N {
        cap_top = b.tri(prev[k], prev[(k + 1) % N], centre);
        cap.insert(cap_top);
    }
    Mushroom { positions: b.positions, triangles: b.triangles, cap, stalk, cap_top }
}

#[test]
fn a_cap_on_its_stalk_stays_the_cap_the_taper_rule_never_crosses_a_constriction() {
    let m = mushroom_model();
    let a = asset(&Analytic {
        positions: m.positions.clone(),
        triangles: m.triangles.clone(),
        horn: BTreeSet::new(),
        ear: BTreeSet::new(),
        horn_cap: 0,
        ear_apex: 0,
        bottom_centre: 0,
        beside_horn: 0,
    });
    let sel = select::select(&a, &part(m.cap_top), &SelectOptions::default()).unwrap();
    let got = members(&sel);
    // The cap (its neck where it meets the stalk), not the cap with its stalk.
    assert!(m.cap.is_subset(&got), "cap not whole: {} of {}", m.cap.intersection(&got).count(), m.cap.len());
    let stalk_in = m.stalk.intersection(&got).count();
    assert!(stalk_in * 4 < m.stalk.len(), "{stalk_in} of {} stalk faces taken with the cap", m.stalk.len());
    let report = &sel.report.parts[0];
    let settle = report.settle.as_ref().expect("settled");
    assert_ne!(report.chosen_by, "taper_root", "{settle:?}");
    // Planted control: the cap with its whole stalk is a larger candidate, so only the
    // constriction guard keeps the cap.
    assert!(report.candidates.iter().any(|c| {
        c.contains_seed && c.faces as usize >= m.cap.len() + m.stalk.len() * 3 / 4
    }), "{:?}", report.candidates.iter().map(|c| c.faces).collect::<Vec<_>>());
}

// ------------------------------------------------------------------ compiled CLI

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fm-part-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(fs::canonicalize(&p).unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, v: &Value) -> String {
        fs::write(self.0.join(name), serde_json::to_vec_pretty(v).unwrap()).unwrap();
        self.path(name).to_string_lossy().into_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn run(args: &[&str]) -> (i32, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_threedp-rs")).args(args).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let body: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: stdout={} stderr={stderr}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(body["schema"], "3dp/1", "{body}");
    assert!(body.get("errors").is_none());
    let code = out.status.code().unwrap();
    if code != 0 {
        assert!(body["error"].is_object(), "{body}");
        assert!(body["recovery"].as_array().is_some_and(|r| !r.is_empty()), "{body}");
    }
    (code, body)
}

fn write_stl(path: &Path, positions: &[P], triangles: &[[u32; 3]]) {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
    for t in triangles {
        bytes.extend_from_slice(&[0u8; 12]);
        for &i in t {
            for k in 0..3 {
                bytes.extend_from_slice(&(positions[i as usize][k] as f32).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&[0u8; 2]);
    }
    fs::write(path, bytes).unwrap();
}

fn head(doc: &str) -> Value {
    let (code, status) = run(&["model", "status", "--document", doc]);
    assert_eq!(code, 0, "{status}");
    let d = &status["document"];
    json!({"document_id":d["document_id"],"revision":d["revision"],"revision_sha256":d["revision_sha256"]})
}

fn declare(s: &Scratch, doc: &str, name: &str, selection: &Value) -> Value {
    let request = s.write(
        &format!("feature-{name}.json"),
        &json!({"schema":"3dp/model-feature-request/1","expected_parent":head(doc),
            "declaration":{"name":name,"selections":[selection["id"]],"protect":true,"kind":"fragile",
                "constraints":[{"id":format!("{name}-keep"),"purpose":"keep it","class":"hard_geometry","stage":"design",
                    "criterion":{"kind":"qualitative","criterion":"keep it"},"evidence_method":"Exact selected face geometry comparison",
                    "qualification":null,"origin":{"kind":"declaration","conversation":"modeller-select-part-test"}}]}}),
    );
    let (code, body) = run(&["model", "feature", "--document", doc, "--request", &request]);
    assert_eq!(code, 0, "{body}");
    body
}

#[test]
fn cli_part_query_names_the_horn_and_box_cut_features_are_warned_through_prepare() {
    let s = Scratch::new();
    let a = analytic();
    let stl = s.path("cube.stl");
    write_stl(&stl, &a.positions, &a.triangles);
    let doc = s.path("doc");
    let doc = doc.to_str().unwrap();
    let (code, body) = run(&["model", "import", "--source", stl.to_str().unwrap(), "--stl-unit-mm", "1", "--document", doc]);
    assert_eq!(code, 0, "{body}");

    // Part query: published with a natural neck and no boundary warning.
    let request = s.write("part.json", &json!({"schema":"3dp/model-selection-request/1","model":head(doc),
        "query":{"kind":"part","seed":face_ref(a.horn_cap)}}));
    let (code, horn) = run(&["model", "select", "--document", doc, "--request", &request]);
    assert_eq!(code, 0, "{horn}");
    assert_eq!(horn["report"]["faces"].as_u64(), Some(a.horn.len() as u64));
    assert_eq!(horn["report"]["parts"][0]["status"], "part");
    assert_eq!(horn["boundary_warnings"].as_array().unwrap().len(), 0, "{horn}");
    let horn_feature = declare(&s, doc, "horn", &horn["selection"]);
    assert_eq!(horn_feature["boundary_warnings"].as_array().unwrap().len(), 0, "{horn_feature}");
    assert!(horn_feature["warnings"].as_array().unwrap().is_empty());

    // Planted negative: the run-1 pattern, a grow whose box cuts the horn at mid-length.
    let request = s.write("cut.json", &json!({"schema":"3dp/model-selection-request/1","model":head(doc),
        "query":serde_json::to_value(grow_within(&a, 40.0)).unwrap()}));
    let (code, cut) = run(&["model", "select", "--document", doc, "--request", &request]);
    assert_eq!(code, 0, "{cut}");
    assert_eq!(cut["report"]["growth"][0]["within_truncated"], true);
    assert_eq!(cut["boundary_warnings"][0]["code"], "selection_boundary_cut", "{cut}");
    let tip = declare(&s, doc, "horn-tip", &cut["selection"]);
    let warning = &tip["boundary_warnings"][0];
    assert_eq!(warning["code"], "feature_boundary_cut", "{tip}");
    assert_eq!(warning["feature"], "horn-tip");
    let centroid = &warning["cuts"][0]["centroid_mm"];
    assert!((centroid[2].as_f64().unwrap() - 26.0).abs() < 1e-6, "{warning}");
    // ... and the envelope carries it as a warning too.
    assert!(tip["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "feature_boundary_cut"), "{tip}");

    // Prepare (plan only: changes nothing) lists the cut feature under boundary_warnings and
    // the envelope warnings, and not the part-query feature.
    let prepare = s.write("prepare.json", &json!({"schema":"3dp/model-prepare-request/1","request_id":"x1-plan",
        "expected_parent":head(doc),"intent":"keep the horn","target_height_mm":60.0,
        "protect":["horn","horn-tip"],"fragile":["horn"],"min_wall":{"mm":0.8},"base":{"kind":"none"},
        "slice":{"process":"process-0.16-figurine.json","filaments":"filament-pla-white.json"}}));
    let out = s.path("run");
    let (code, plan) = run(&["model", "prepare", "--document", doc, "--request", &prepare, "--output", out.to_str().unwrap(), "--plan-only"]);
    assert_eq!(code, 0, "{plan}");
    let warned: Vec<&str> = plan["boundary_warnings"].as_array().unwrap().iter().map(|w| w["feature"].as_str().unwrap()).collect();
    assert_eq!(warned, ["horn-tip"], "{plan}");
    assert!(plan["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "feature_boundary_cut"));

    // Ambiguous seed: refused (exit 2) with ranked candidates and a select recovery.
    let request = s.write("junction.json", &json!({"schema":"3dp/model-selection-request/1","model":head(doc),
        "query":{"kind":"part","seed":face_ref(a.beside_horn)}}));
    let (code, junction) = run(&["model", "select", "--document", doc, "--request", &request]);
    assert_eq!(code, 2, "{junction}");
    assert_eq!(junction["error"]["code"], "selection_part_ambiguous");
    assert_eq!(junction["published"], false);
    assert!(!junction["part"]["candidates"].as_array().unwrap().is_empty());
    assert_eq!(junction["recovery"][0]["argv"][2], "select");
}
