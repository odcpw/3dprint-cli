// Real immutable manufacturing/profile/source fixture shared by the public
// geometry checks and crate-private aggregate source-read regression.
use super::{d, evidence, f, fill, m, p};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

pub(super) struct Case {
    pub(super) dir: PathBuf,
    pub(super) frozen: m::FrozenPlan,
    pub(super) span: f64,
    pub(super) bridge_layer: u32,
}
impl Drop for Case {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Bridge evidence retained at {}", self.dir.display());
        } else {
            fs::remove_dir_all(&self.dir).unwrap();
        }
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn copy(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &dst.join(e.file_name()));
        } else {
            fs::copy(e.path(), dst.join(e.file_name())).unwrap();
        }
    }
}
fn write(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}
pub(super) fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_input_bytes: 1024 * 1024,
        max_candidates: 1,
    })
    .unwrap()
}
pub(super) fn resources() -> m::ResourceBudget {
    m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_input_bytes: 1024 * 1024,
        max_candidates: 1,
    }
}

// Explicit union boundary of two pillars and one roof: shared internal faces
// are omitted by occupancy, not left as interpenetrating boxes. No engine/mock.
fn analytic_bridge(span: f64, right_pillar: bool) -> String {
    let xs = [0., 4., 4. + span, 8. + span];
    let ys = [0., 6.];
    let zs = [0., 0.52, 0.68];
    let occupied = |x: i32, z: i32| {
        (0..3).contains(&x) && (0..2).contains(&z) && (x != 1 || z == 1) && (right_pillar || x != 2)
    };
    let mut out = String::from("solid analytic_bridge\n");
    for x in 0..3 {
        for z in 0..2 {
            if !occupied(x, z) {
                continue;
            }
            let (a, b) = (xs[x as usize], xs[x as usize + 1]);
            let (c, d) = (ys[0], ys[1]);
            let (e, g) = (zs[z as usize], zs[z as usize + 1]);
            let faces = [
                (
                    !occupied(x - 1, z),
                    [[a, c, e], [a, c, g], [a, d, g], [a, d, e]],
                ),
                (
                    !occupied(x + 1, z),
                    [[b, c, e], [b, d, e], [b, d, g], [b, c, g]],
                ),
                (true, [[a, c, e], [b, c, e], [b, c, g], [a, c, g]]),
                (true, [[a, d, e], [a, d, g], [b, d, g], [b, d, e]]),
                (
                    !occupied(x, z - 1),
                    [[a, c, e], [a, d, e], [b, d, e], [b, c, e]],
                ),
                (
                    !occupied(x, z + 1),
                    [[a, c, g], [b, c, g], [b, d, g], [a, d, g]],
                ),
            ];
            for (exterior, q) in faces {
                if exterior {
                    for tri in [[0, 1, 2], [0, 2, 3]] {
                        out.push_str("facet normal 0 0 0\nouter loop\n");
                        for i in tri {
                            writeln!(out, "vertex {} {} {}", q[i][0], q[i][1], q[i][2]).unwrap();
                        }
                        out.push_str("endloop\nendfacet\n");
                    }
                }
            }
        }
    }
    out.push_str("endsolid analytic_bridge\n");
    out
}
pub(super) fn fixture(span: f64, retained: bool) -> Case {
    fixture_with_right_pillar(span, retained, true)
}

pub(super) fn fixture_without_right_pillar(span: f64) -> Case {
    fixture_with_right_pillar(span, false, false)
}

fn fixture_with_right_pillar(span: f64, retained: bool, right_pillar: bool) -> Case {
    let dir = std::env::temp_dir().join(format!("fs06-bridge-{}", uuid::Uuid::new_v4()));
    copy(&root().join("src/manufacturing/example"), &dir);
    let repo = root().parent().unwrap().to_path_buf();
    let mesh = dir.join("cad/bridge.stl");
    let (height, count, bridge_layer) = if retained {
        assert_eq!(span, 12.);
        let input =
            evidence::artifact(&repo.join("assets/fslicer/fixtures/bridge-12mm.stl"))
                .unwrap();
        assert_eq!(
            input.sha256,
            "7e1ca40d3fb60082ead6422012fbb5c7c8c884315cb2e6f974c73cbac1bfb0c0"
        );
        fs::copy(input.path, &mesh).unwrap();
        (8., 50, 37)
    } else {
        fs::write(&mesh, analytic_bridge(span, right_pillar)).unwrap();
        (0.68, 4, 3)
    };
    let mut placement = m::IDENTITY;
    placement[0][3] = 100.;
    placement[1][3] = 100.;
    let geometry = m::Geometry {
        artifact: evidence::artifact(&mesh).unwrap(),
        units: "mm".into(),
        source_to_part: m::IDENTITY,
        part_to_plate: placement,
    };
    let raw = fs::read_to_string(dir.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let text = "Retain both pillars and complete bridge roof; nominal geometry only.";
    brief["name"] = json!("anchored-bridge");
    brief["intent"] = json!(text);
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    brief["requirements"] = json!([{"id":"bridge-intent","text":text,"kind":"functional","verify":"source-bound nominal geometry; process pending"}]);
    for (key, value) in [("x_mm", span + 8.), ("y_mm", 6.), ("z_mm", height)] {
        brief["envelope"][key]["value"] = json!(value);
    }
    fs::write(
        dir.join("brief/brief.md"),
        format!(
            "# Analytic bridge\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&dir.join("brief/brief.md")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(dir.join("cad/opening.cad-part.json")).unwrap()).unwrap();
    cad["brief"] = json!(brief);
    cad["source"] = json!(geometry.artifact);
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":geometry.artifact}]);
    write(&dir.join("cad/opening.cad-part.json"), &cad);
    let mut r: m::PlanRequest =
        serde_json::from_slice(&fs::read(dir.join("request.json")).unwrap()).unwrap();
    r.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&dir.join("cad/opening.cad-part.json")).unwrap(),
        export_index: 0,
    };
    r.finished_target.geometry = geometry.clone();
    r.finished_target.assembly_datums.clear();
    r.objects.truncate(1);
    r.objects[0].geometry = geometry.clone();
    r.objects[0].pin_contacts.clear();
    r.features = vec![m::Feature {
        id: "model-volume".into(),
        object_id: "model".into(),
        description: text.into(),
        lineage: vec![geometry.artifact.sha256.clone()],
        mapping: m::FeatureMapping::Direct {
            geometry: geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: [0., 0., 0.],
                max_mm: [8. + span, 6., height],
            },
        },
    }];
    r.requirements = vec![m::Requirement {
        id: "bridge-intent".into(),
        purpose: text.into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["model-volume".into()],
        stage: m::AcceptanceStage::AfterRemoval,
        criterion: m::Criterion::Qualitative {
            criterion: text.into(),
        },
        evidence_method: "source-bound nominal geometry; process pending".into(),
        origin: m::RequirementOrigin {
            document: brief,
            pointer: "/requirements/0".into(),
            conversation: "analytic-software-bridge".into(),
        },
        qualification: None,
    }];
    r.design_freedom.clear();
    r.machine.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    r.process.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    r.material.profile =
        evidence::artifact(&repo.join("profiles/qidi-q2/filament-generic-pla.json")).unwrap();
    let lr = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    r.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: lr(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: lr(m::LayerProfile::Process, "/layer_height"),
        minimum_height: lr(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: lr(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    r.slabs.count = count;
    r.resources = resources();
    Case {
        frozen: m::freeze(&dir, r).unwrap(),
        dir,
        span,
        bridge_layer,
    }
}
fn path(c: &Case, slab: &p::LayerSlab, id: String, xy: Vec<[f64; 2]>) -> d::NativePath {
    let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
    let z = q.mm(slab.top);
    let h = q.mm(slab.top - slab.bottom);
    let points: Vec<_> = xy.into_iter().map(|[x, y]| d::PointMm([x, y, z])).collect();
    let length = points
        .windows(2)
        .map(|s| (s[1].0[0] - s[0].0[0]).hypot(s[1].0[1] - s[0].0[1]))
        .sum::<f64>();
    let bead = d::DesiredBead {
        width_mm: 0.32,
        height_mm: h,
        cross_section: d::CrossSection::RoundedRectangle,
    };
    let memberships = vec![
        vec![d::FeatureMembership {
            feature_id: "model-volume".into(),
            start_fraction: 0.,
            end_fraction: 1.
        }];
        points.len() - 1
    ];
    d::NativePath {
        id,
        object_id: "model".into(),
        material_id: c.frozen.candidate().objects()[0].material_id.clone(),
        tool: 0,
        role: d::ExtrusionRole::Model,
        stratum: d::Stratum {
            id: format!("layer:{}", slab.index),
            top_z_mm: z,
            height_mm: h,
        },
        desired_volume_mm3: length * d::bead_area(&bead).unwrap(),
        bead,
        points,
        memberships,
    }
}
fn rectangle_paths(
    c: &Case,
    slab: &p::LayerSlab,
    lo: f64,
    hi: f64,
    label: &str,
) -> Vec<d::NativePath> {
    let mut paths = vec![path(
        c,
        slab,
        format!("{label}:{}:wall", slab.index),
        vec![
            [lo + 0.16, 100.16],
            [hi - 0.16, 100.16],
            [hi - 0.16, 105.84],
            [lo + 0.16, 105.84],
            [lo + 0.16, 100.16],
        ],
    )];
    // Explicit analytic intended rows. 0.28 pitch <=0.32 nominal footprint;
    // all overlap/volume is retained, not described as physical solid material.
    let n = ((hi - lo - 0.88) / 0.28).ceil() as usize;

    for i in 0..=n {
        let x = (lo + 0.44 + i as f64 * 0.28).min(hi - 0.44);
        paths.push(path(
            c,
            slab,
            format!("{label}:{}:row:{i}", slab.index),
            vec![[x, 100.16], [x, 105.84]],
        ));
    }
    paths
}
pub(super) fn previous(
    c: &Case,
    missing_right: bool,
    unrooted: bool,
) -> (d::DepositionPlan, f::FoundationReport, p::SectionedPlan) {
    let accuracy = p::AccuracyPolicy::default();
    let sections = p::section_plan(&c.frozen, &accuracy, &mut budget()).unwrap();
    assert!(sections.layer_policy.is_some());
    assert_eq!(
        sections.slabs.len(),
        if c.bridge_layer == 3 { 4 } else { 50 }
    );
    let mut paths = BTreeMap::new();
    for slab in sections.slabs.iter().filter(|s| s.index < c.bridge_layer) {
        if unrooted && slab.index + 1 != c.bridge_layer {
            continue;
        }
        for (label, lo, hi) in [
            ("left", 100., 104.),
            ("right", 104. + c.span, 108. + c.span),
        ] {
            if missing_right && label == "right" {
                continue;
            }
            for p in rectangle_paths(c, slab, lo, hi, label) {
                paths.insert(p.id.clone(), p);
            }
        }
    }
    let intent = d::DepositionPlan::new(&c.frozen, paths, vec![], &d::Limits::default()).unwrap();
    let ids = intent.paths.keys().cloned().collect::<Vec<_>>();
    let report = f::classify(
        &intent,
        &ids,
        &accuracy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    (intent, report, sections)
}

// The same frozen analytical pillar/roof source, with only actual diagonal
// model deposition on each prior slab. Rebuild identity and roots for every
// variant; no rectangle path or cached foundation can supply these anchors.
pub(super) fn diagonal_previous(
    c: &Case,
    missing_right: bool,
    finite_left: bool,
) -> (d::DepositionPlan, f::FoundationReport, p::SectionedPlan) {
    assert_eq!(c.span, 8.);
    assert_eq!(c.bridge_layer, 3);
    let accuracy = p::AccuracyPolicy::default();
    let sections = p::section_plan(&c.frozen, &accuracy, &mut budget()).unwrap();
    assert_eq!(sections.slabs.len(), 4);
    let left = if finite_left {
        vec![[102.98, 102.99], [103.18, 103.01]]
    } else {
        vec![[100.2, 102.76], [103.8, 103.06]]
    };
    let right = vec![[112.2, 103.06], [115.8, 102.76]];
    let mut paths = BTreeMap::new();
    for slab in sections.slabs.iter().filter(|s| s.index < c.bridge_layer) {
        let l = path(
            c,
            slab,
            format!("diagonal:left:{}", slab.index),
            left.clone(),
        );
        assert!(paths.insert(l.id.clone(), l).is_none());
        if !missing_right {
            let r = path(
                c,
                slab,
                format!("diagonal:right:{}", slab.index),
                right.clone(),
            );
            assert!(paths.insert(r.id.clone(), r).is_none());
        }
    }
    let intent = d::DepositionPlan::new(&c.frozen, paths, vec![], &d::Limits::default()).unwrap();
    let ids = intent.paths.keys().cloned().collect::<Vec<_>>();
    let report = f::classify(
        &intent,
        &ids,
        &accuracy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    (intent, report, sections)
}
pub(super) fn polygon(lo: [f64; 2], hi: [f64; 2]) -> p::PolygonSet {
    let a = p::AccuracyPolicy::default();
    let q = p::Quantizer::new(&a).unwrap();
    p::PolygonSet::from_rings(
        vec![p::Ring {
            points: vec![
                q.point(lo).unwrap(),
                q.point([hi[0], lo[1]]).unwrap(),
                q.point(hi).unwrap(),
                q.point([lo[0], hi[1]]).unwrap(),
            ],
        }],
        &a,
        &mut budget(),
    )
    .unwrap()
}
pub(super) fn policy() -> fill::BridgePolicy {
    fill::BridgePolicy {
        diameter_mm: 0.16,
        nozzle_diameter_mm: 0.4,
        spacing_mm: 0.15777,
        phase_mm: 100.16,
        arc_tolerance_mm: 0.001,
        tool: 0,
        accuracy: p::AccuracyPolicy::default(),
    }
}
pub(super) fn generate(
    c: &Case,
    intent: &d::DepositionPlan,
    report: &f::FoundationReport,
) -> fill::BridgeResult {
    fill::generate_bridges(
        intent,
        report,
        "model",
        c.bridge_layer,
        &polygon([103., 100.], [105. + c.span, 106.]),
        &policy(),
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
}
pub(super) fn whole_intent(
    c: &Case,
    previous: &d::DepositionPlan,
    sections: &p::SectionedPlan,
    bridge: &fill::BridgeResult,
) -> d::DepositionPlan {
    // Partition the ordinary pillar fill at the bridge target, retaining only
    // a radius/2 endpoint seam. This is explicit analytic fixture geometry, not
    // a captured flow or physical overlap recommendation. Its footprint overlap
    // is bounded separately below; line volume includes every retained path.
    let mut all = previous.paths.clone();
    for slab in sections.slabs.iter().filter(|s| s.index >= c.bridge_layer) {
        let rects = if slab.index == c.bridge_layer {
            vec![
                ("left", 100., 103. + bridge.policy.diameter_mm / 4.),
                (
                    "right",
                    105. + c.span - bridge.policy.diameter_mm / 4.,
                    108. + c.span,
                ),
            ]
        } else {
            vec![("roof", 100., 108. + c.span)]
        };
        for (name, lo, hi) in rects {
            for p in rectangle_paths(c, slab, lo, hi, name) {
                assert!(all.insert(p.id.clone(), p).is_none());
            }
        }
    }
    for path in bridge.paths.iter().chain(&bridge.junction_paths) {
        assert!(all.insert(path.id.clone(), path.clone()).is_none());
    }
    d::DepositionPlan::new(
        &c.frozen,
        all,
        bridge.dependencies.clone(),
        &d::Limits::default(),
    )
    .unwrap()
}
