//! I5 parity, determinism and speed checks for FS04 sectioning.
//!
//! `tests/fixtures/fslicer_planar/section-parity-pre-i5.json` holds the sha256
//! of every fixture section's ring geometry (`polygons.regions`) as produced by
//! the pre-I5 sectioning (commit 71e7478), recorded before any I5 edit took
//! effect. Under the default 0.005 mm boundary ceiling the sections must stay
//! byte-identical to it. The development-part harness (ignored by default) reads
//! the FS00 inputs from a measurement work directory.
use std::{collections::BTreeMap, fs, path::PathBuf, time::Instant};
use threedp_rs::{evidence, manufacturing::*, planar::*};

type Tri = [[f64; 3]; 3];

fn resources() -> ResourceBudget {
    ResourceBudget {
        memory_bytes: 128 * 1024 * 1024 * 1024,
        max_input_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 1200,
        max_candidates: 1,
    }
}
fn budget() -> WorkBudget {
    WorkBudget::new(&resources()).unwrap()
}
fn object(path: &std::path::Path) -> ManufacturingObject {
    ManufacturingObject {
        id: "model".into(),
        instance_id: "model-1".into(),
        role: ObjectRole::FinishedModel,
        geometry: Geometry {
            artifact: evidence::artifact(path).unwrap(),
            units: "mm".into(),
            source_to_part: IDENTITY,
            part_to_plate: IDENTITY,
        },
        material_id: "pla".into(),
        pin_contacts: vec![],
    }
}
fn write_ascii(path: &std::path::Path, triangles: &[Tri]) {
    let mut text = "solid analytic\n".to_string();
    for t in triangles {
        text.push_str("facet normal 0 0 0\nouter loop\n");
        for v in t {
            text.push_str(&format!("vertex {} {} {}\n", v[0], v[1], v[2]));
        }
        text.push_str("endloop\nendfacet\n");
    }
    text.push_str("endsolid analytic\n");
    fs::write(path, text).unwrap();
}
fn cube(lo: [f64; 3], hi: [f64; 3]) -> Vec<Tri> {
    let v = [
        [lo[0], lo[1], lo[2]],
        [hi[0], lo[1], lo[2]],
        [hi[0], hi[1], lo[2]],
        [lo[0], hi[1], lo[2]],
        [lo[0], lo[1], hi[2]],
        [hi[0], lo[1], hi[2]],
        [hi[0], hi[1], hi[2]],
        [lo[0], hi[1], hi[2]],
    ];
    [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ]
    .map(|f| f.map(|i| v[i]))
    .to_vec()
}
fn cylinder(n: usize, radius: f64, h: f64) -> Vec<Tri> {
    let mut tris = Vec::new();
    for i in 0..n {
        let a = i as f64 * std::f64::consts::TAU / n as f64;
        let c = (i + 1) as f64 * std::f64::consts::TAU / n as f64;
        let p = [radius * a.cos(), radius * a.sin(), 0.];
        let q = [radius * c.cos(), radius * c.sin(), 0.];
        let (pt, qt) = ([p[0], p[1], h], [q[0], q[1], h]);
        tris.extend([
            [p, q, qt],
            [p, qt, pt],
            [[0., 0., 0.], q, p],
            [[0., 0., h], pt, qt],
        ]);
    }
    for t in &mut tris {
        for v in t {
            if v[1].abs() < 1e-12 {
                v[1] = 0.;
            }
        }
    }
    tris
}
fn octahedron() -> Vec<Tri> {
    let e = [[2., 0., 0.], [0., 2., 0.], [-2., 0., 0.], [0., -2., 0.]];
    let mut faces = vec![];
    for i in 0..4 {
        let j = (i + 1) % 4;
        faces.push([e[i], e[j], [0., 0., 2.]]);
        faces.push([e[j], e[i], [0., 0., -2.]]);
    }
    faces
}
fn plane(z: f64, p: &AccuracyPolicy) -> Vec<LayerSlab> {
    let q = Quantizer::new(p).unwrap();
    let t = q.tick(z).unwrap();
    vec![LayerSlab {
        index: 0,
        bottom: t - 1,
        section: t,
        top: t + 1,
        requested_bottom_mm: q.mm(t - 1),
        requested_top_mm: q.mm(t + 1),
        final_sliver: false,
        source_top_mm: None,
        top_quantization_delta_mm: 0.,
    }]
}
fn regions_sha256(s: &LayerSection) -> String {
    evidence::digest_bytes(&serde_json::to_vec(&s.polygons.regions).unwrap())
}

/// The fixture set of the pre-I5 recording: (name, object, planes). The knob
/// fixture is supplied separately when private regressions are enabled.
struct Fixtures {
    dir: PathBuf,
    items: Vec<(String, ManufacturingObject, Vec<Vec<LayerSlab>>)>,
}
impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn fixtures() -> Fixtures {
    let dir = std::env::temp_dir().join(format!("fs04-parity-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let p = AccuracyPolicy::default();
    let mut items = vec![];
    let analytic: Vec<(&str, Vec<Tri>, Vec<f64>)> = vec![
        (
            "box",
            cube([0., 0., 0.], [10., 5., 2.]),
            vec![0., 0.5, 1., 1.99999, 2.],
        ),
        (
            "cavity",
            {
                let mut t = cube([0., 0., 0.], [10., 10., 4.]);
                let mut c = cube([3., 3., 1.], [7., 7., 3.]);
                for f in &mut c {
                    f.swap(1, 2);
                }
                t.extend(c);
                t
            },
            vec![0.5, 1., 2., 3., 3.5],
        ),
        ("cylinder96", cylinder(96, 8., 2.), vec![0., 0.73, 1., 1.5]),
        ("cube342", cube([0., 0., 0.], [3., 4., 2.]), vec![0.71, 1.]),
        ("octahedron", octahedron(), vec![-1., 0., 1., 0.5]),
    ];
    for (name, tris, zs) in analytic {
        let path = dir.join(format!("{name}.stl"));
        write_ascii(&path, &tris);
        items.push((
            name.to_string(),
            object(&path),
            zs.iter().map(|&z| plane(z, &p)).collect(),
        ));
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/fslicer/planar/fixtures");
    #[cfg(threedp_private_regressions)]
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/parity-fixture-expression.rs"));
    let pins = root.join("designed-pins.3mf");
    let model = object(&pins);
    let mut pin = object(&pins);
    pin.id = "designed_pins".into();
    pin.instance_id = "pin-1".into();
    pin.role = ObjectRole::SacrificialPin;
    let zs = [5.7, 6.2].map(|z| plane(z, &p)).to_vec();
    items.push(("pins3mf_model".into(), model, zs.clone()));
    items.push(("pins3mf_pin".into(), pin, zs));
    Fixtures { dir, items }
}

#[test]
fn fixture_sections_are_byte_identical_to_the_pre_i5_sectioning() {
    #[cfg(threedp_private_regressions)]
    let record = PathBuf::from(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/fixtures/fslicer_planar/section-parity-pre-i5.json"));
    #[cfg(not(threedp_private_regressions))]
    let record = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fslicer_planar/section-parity-pre-i5.json");
    let recorded: serde_json::Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    let p = AccuracyPolicy::default();
    assert_eq!(SectionOptions::strict_for(&p).simplify_deviation_mm, 0.);
    let set = fixtures();
    let mut compared = 0;
    for (name, obj, slab_sets) in &set.items {
        let expected = recorded["fixtures"][name.as_str()].as_array().unwrap();
        let mut b = budget();
        let mesh = load_object(obj, &[], &p, &mut b).unwrap();
        let mut layers = vec![];
        for slabs in slab_sets {
            layers.extend(section_mesh(&mesh, slabs, &p, &mut b).unwrap());
        }
        assert_eq!(layers.len(), expected.len(), "{name}");
        for (layer, want) in layers.iter().zip(expected) {
            assert_eq!(layer.slab.section, want["section_tick"].as_i64().unwrap());
            assert_eq!(
                regions_sha256(layer),
                want["regions_sha256"].as_str().unwrap(),
                "{name} section tick {}",
                layer.slab.section
            );
            compared += 1;
        }
    }
    assert_eq!(compared, if cfg!(threedp_private_regressions) { 78 } else { 24 });
}

/// Sections, repairs, continuity and simplification summaries must not depend
/// on the worker count (each slab writes only its own result).
#[test]
fn sections_are_byte_identical_across_one_two_and_eight_threads() {
    let set = fixtures();
    let wide = AccuracyPolicy {
        max_boundary_error_mm: 0.02,
        ..AccuracyPolicy::default()
    };
    for (policy, options) in [
        (
            AccuracyPolicy::default(),
            SectionOptions::strict_for(&AccuracyPolicy::default()),
        ),
        (wide.clone(), SectionOptions::default()),
    ] {
        for (name, obj, slab_sets) in &set.items {
            let mut b = budget();
            let mesh = load_object(obj, &[], &policy, &mut b).unwrap();
            let mut digests = vec![];
            for threads in [1, 2, 8] {
                let options = SectionOptions {
                    threads: Some(threads),
                    ..options.clone()
                };
                let mut all = vec![];
                for slabs in slab_sets {
                    let report =
                        section_mesh_with(&mesh, slabs, &policy, &options, &mut b).unwrap();
                    assert_eq!(report.profile.threads, threads);
                    all.push(serde_json::json!({
                        "layers": report.layers,
                        "repairs": report.repairs,
                        "continuity": report.continuity,
                        "simplification": report.simplification,
                    }));
                }
                digests.push(evidence::digest_bytes(&serde_json::to_vec(&all).unwrap()));
            }
            assert_eq!(digests[0], digests[1], "{name}: 1 vs 2 threads");
            assert_eq!(digests[0], digests[2], "{name}: 1 vs 8 threads");
        }
    }
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/parity-regression.rs"));

fn part_request(ws: &std::path::Path) -> PlanRequest {
    let mut request: PlanRequest =
        serde_json::from_slice(&fs::read(ws.join("request.json")).unwrap()).unwrap();
    for o in &mut request.objects {
        o.geometry.artifact.path = ws.join(&o.geometry.artifact.path);
    }
    for f in &mut request.features {
        if let FeatureMapping::Direct { geometry, .. } = &mut f.mapping {
            geometry.artifact.path = ws.join(&geometry.artifact.path);
        }
    }
    for prof in [
        &mut request.machine,
        &mut request.process,
        &mut request.material,
    ] {
        prof.profile.path = ws.join(&prof.profile.path);
    }
    request
}

/// FS00 development parts (inputs outside the repository): run with
///   FSLICER_PARITY_WORK=<dir with ws-<part>/request.json>
///   FSLICER_PARITY_BEFORE=<pre-I5 parity JSON> FSLICER_PARITY_OUT=<report>
///   [FSLICER_PARITY_PARTS=knob-q2,...] cargo test --test planar_section_parity -- --ignored
/// Records tolerant admission and load time (first load in this process),
/// strict exact sections compared with the pre-I5 hashes, sectioning time at
/// 1/2/8 threads exact and at 0.012 mm, byte-identity across thread counts,
/// repairs, simplification and continuity counts.
#[test]
#[ignore]
fn development_parts_parity_speed_and_determinism() {
    let work = PathBuf::from(std::env::var("FSLICER_PARITY_WORK").unwrap());
    let before: serde_json::Value =
        serde_json::from_slice(&fs::read(std::env::var("FSLICER_PARITY_BEFORE").unwrap()).unwrap())
            .unwrap();
    let parts = std::env::var("FSLICER_PARITY_PARTS").expect("name the input parts explicitly");
    let exact = AccuracyPolicy::default();
    let wide = AccuracyPolicy {
        max_boundary_error_mm: 0.02,
        ..AccuracyPolicy::default()
    };
    let mut out = BTreeMap::new();
    for part in parts.split(',') {
        let request = part_request(&work.join(format!("ws-{part}")));
        let obj = request.objects[0].clone();
        let mut b = budget();
        let started = Instant::now();
        let mesh =
            load_object_with(&obj, &request.features, &exact, Admission::Tolerant, &mut b).unwrap();
        let load_s = started.elapsed().as_secs_f64();
        let resolved = resolve_layer_policy(
            &request.machine,
            &request.process,
            request.layer_policy.as_ref().unwrap(),
            &mut b,
        )
        .unwrap();
        let slabs = profiled_slabs(
            &request.slabs,
            mesh.bounds_mm[1][2],
            &resolved,
            &exact,
            &mut b,
        )
        .unwrap()
        .slabs;
        let mut runs = BTreeMap::new();
        let mut digests: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut exact_layers = None;
        for (label, policy, repair, simplify) in [
            ("strict_exact", &exact, false, 0.),
            ("tolerant_exact", &exact, true, 0.),
            ("tolerant_0.005", &wide, true, 0.005),
            ("tolerant_0.012", &wide, true, DONOR_RESOLUTION_MM),
        ] {
            for threads in [1usize, 2, 8] {
                let options = SectionOptions {
                    simplify_deviation_mm: simplify,
                    repair,
                    threads: Some(threads),
                    ..SectionOptions::default()
                };
                let t = Instant::now();
                let result = section_mesh_with(&mesh, &slabs, policy, &options, &mut b);
                let wall_s = t.elapsed().as_secs_f64();
                let entry = match result {
                    Ok(report) => {
                        let digest = evidence::digest_bytes(
                            &serde_json::to_vec(&serde_json::json!({
                                "layers": report.layers,
                                "repairs": report.repairs,
                                "continuity": report.continuity,
                                "simplification": report.simplification,
                            }))
                            .unwrap(),
                        );
                        digests.entry(label.into()).or_default().push(digest);
                        if label == "strict_exact" && threads == 1 {
                            exact_layers = Some(
                                report
                                    .layers
                                    .iter()
                                    .map(|l| (l.slab.index, l.slab.section, regions_sha256(l)))
                                    .collect::<Vec<_>>(),
                            );
                        }
                        serde_json::json!({
                            "wall_s": wall_s,
                            "profile": report.profile,
                            "repairs": report.repairs.len(),
                            "repair_kinds": report.repairs.iter().fold(BTreeMap::<&str, usize>::new(), |mut m, r| { *m.entry(r.kind).or_default() += 1; m }),
                            "continuity_links": report.continuity.len(),
                            "simplification": report.simplification,
                            "layers": report.layers.len(),
                        })
                    }
                    Err(e) => serde_json::json!({"wall_s": wall_s, "error": e}),
                };
                runs.insert(format!("{label}/threads={threads}"), entry);
            }
        }
        let identical_across_threads = digests
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.len() == 3 && v.windows(2).all(|w| w[0] == w[1]),
                )
            })
            .collect::<BTreeMap<_, _>>();
        // Strict exact vs the pre-I5 per-layer hashes (where pre-I5 sectioned).
        let mut parity =
            serde_json::json!({"compared": 0, "identical": 0, "differing": [], "new_layers": []});
        if let (Some(layers), Some(old)) = (
            &exact_layers,
            before[format!("part_{part}")]["layers"].as_array(),
        ) {
            let old = old
                .iter()
                .map(|l| {
                    (
                        (
                            l["index"].as_u64().unwrap() as u32,
                            l["section_tick"].as_i64().unwrap(),
                        ),
                        l["regions_sha256"].as_str().unwrap().to_string(),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let (mut compared, mut identical, mut differing, mut new) = (0, 0, vec![], vec![]);
            for (index, tick, hash) in layers {
                match old.get(&(*index, *tick)) {
                    Some(h) => {
                        compared += 1;
                        if h == hash {
                            identical += 1;
                        } else {
                            differing.push(serde_json::json!([index, tick]));
                        }
                    }
                    None => new.push(serde_json::json!([index, tick])),
                }
            }
            parity = serde_json::json!({"compared": compared, "identical": identical, "differing": differing, "new_layers": new});
        }
        out.insert(
            part.to_string(),
            serde_json::json!({
                "faces": mesh.triangles().len(),
                "load_s": load_s,
                "admission": mesh.admission,
                "layers": slabs.len(),
                "runs": runs,
                "identical_across_threads_1_2_8": identical_across_threads,
                "strict_exact_vs_pre_i5": parity,
            }),
        );
    }
    fs::write(
        std::env::var("FSLICER_PARITY_OUT").unwrap(),
        serde_json::to_vec_pretty(&out).unwrap(),
    )
    .unwrap();
}
