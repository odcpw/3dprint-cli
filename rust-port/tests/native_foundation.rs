//! Actual nominal native beads bound to the retained FS00 two-object geometry.
//! These analytic paths exercise geometry, not a slicer/firmware/physical print.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, manufacturing as m, native_foundation as f, planar as p, walls,
};

struct Case {
    dir: PathBuf,
    frozen: m::FrozenPlan,
}
impl Drop for Case {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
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
fn write(path: &Path, v: &Value) {
    fs::write(path, serde_json::to_vec_pretty(v).unwrap()).unwrap();
}
fn bind_separate_pin_mesh(pin: &mut m::ManufacturingObject, dir: &Path) {
    // Select the actual retained named object, preserving its triangles. The
    // shared source container is not a distinct sacrificial geometry artifact.
    let source_hash = pin.geometry.artifact.sha256.clone();
    let mesh = p::load_object(pin, &[], &p::AccuracyPolicy::default(), &mut budget()).unwrap();
    assert_eq!(mesh.bounds_mm, [[112., 102., 0.], [114., 106., 5.8]]);
    assert_eq!(mesh.triangles().len(), 12);
    let mut stl = String::from("solid designed_pins\n");
    for face in mesh.triangles() {
        stl.push_str("facet normal 0 0 0\nouter loop\n");
        for &i in face {
            let [x, y, z] = mesh.vertices()[i];
            writeln!(stl, "vertex {x} {y} {z}").unwrap();
        }
        stl.push_str("endloop\nendfacet\n");
    }
    stl.push_str("endsolid designed_pins\n");
    let file = dir.join("cad/designed-pins-only.stl");
    fs::write(&file, stl).unwrap();
    pin.geometry.artifact = evidence::artifact(&file).unwrap();
    assert_ne!(pin.geometry.artifact.sha256, source_hash);
    let reopened = p::load_object(pin, &[], &p::AccuracyPolicy::default(), &mut budget()).unwrap();
    let triangles = |m: &p::SurfaceMesh| {
        m.triangles()
            .iter()
            .map(|f| f.map(|i| m.vertices()[i]))
            .collect::<Vec<_>>()
    };
    assert_eq!(triangles(&reopened), triangles(&mesh));
}
fn fixture(declared_gap: f64) -> Case {
    let dir = std::env::temp_dir().join(format!("fs06-foundation-{}", uuid::Uuid::new_v4()));
    copy(&root().join("src/manufacturing/example"), &dir);
    let repo = root().parent().unwrap().to_path_buf();
    // Preserve the existing, portable retained source bytes. No coverage is
    // inferred from this 3MF or its contact-box declaration.
    let source = evidence::artifact(&root().join("src/fslicer/planar/fixtures/designed-pins.3mf")).unwrap();
    assert_eq!(
        source.sha256,
        "b9aba20b6524d8af676b43633f9c78b01b1c3678814f76710337f216140dbdf0"
    );
    let original: Value = serde_json::from_slice(
        &fs::read(repo.join("assets/fslicer/fixtures/designed-pins.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(original["input"]["sha256"], source.sha256);
    assert_eq!(original["contact"]["source_air_gap_mm"], 0.24);
    fs::copy(&source.path, dir.join("cad/designed-pins.3mf")).unwrap();
    let geometry = m::Geometry {
        artifact: evidence::artifact(&dir.join("cad/designed-pins.3mf")).unwrap(),
        units: "mm".into(),
        source_to_part: m::IDENTITY,
        part_to_plate: m::IDENTITY,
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
    let text = "Preserve authored designed-pin contact geometry.";
    brief["name"] = json!("designed-pin-foundation");
    brief["intent"] = json!(
        "Analytic nominal deposition on the retained FS00 designed-pin geometry; no physical qualification."
    );
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    brief["requirements"] = json!([{"id":"contact-intent","text":text,"kind":"functional","verify":"nominal geometry only; process and physical outcome unresolved"}]);
    for (field, value) in [("x_mm", 16.), ("y_mm", 8.), ("z_mm", 8.04)] {
        brief["envelope"][field]["value"] = json!(value);
        brief["envelope"][field]["derivation"] = json!(
            "FS00 explicit model envelope; analytic software fixture, not a physical measurement."
        );
    }
    fs::write(
        dir.join("brief/brief.md"),
        format!(
            "# FS00 contact fixture\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&dir.join("brief/brief.md")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(dir.join("cad/opening.cad-part.json")).unwrap()).unwrap();
    cad["brief"] = json!(brief);
    cad["source"] =
        json!(evidence::artifact(&repo.join("assets/fslicer/pin_fixture.py")).unwrap());
    cad["exports"] = json!([{"format":"3mf","object_name":"model","file":geometry.artifact}]);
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
    r.objects[0].geometry = geometry.clone();
    let mut pin = m::ManufacturingObject {
        id: "designed_pins".into(),
        instance_id: "pins-1".into(),
        role: m::ObjectRole::SacrificialPin,
        geometry: geometry.clone(),
        material_id: r.material.id.clone(),
        pin_contacts: vec![m::PinContact {
            model_feature: "contact-bottom".into(),
            pin_feature: "pin-tip".into(),
            gap_mm: declared_gap,
            removal_stage: m::AcceptanceStage::AfterRemoval,
        }],
    };
    bind_separate_pin_mesh(&mut pin, &dir);
    let pin_geometry = pin.geometry.clone();
    r.objects.push(pin);
    let feature = |id: &str, object: &str, geometry: &m::Geometry, min, max| m::Feature {
        id: id.into(),
        object_id: object.into(),
        description: "FS00 explicit contact region; no inferred bead coverage".into(),
        lineage: vec![original["input"]["sha256"].as_str().unwrap().into()],
        mapping: m::FeatureMapping::Direct {
            geometry: geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: min,
                max_mm: max,
            },
        },
    };
    r.features = vec![
        feature(
            "contact-bottom",
            "model",
            &geometry,
            [112., 102., 5.9],
            [114., 106., 6.8],
        ),
        feature(
            "pin-tip",
            "designed_pins",
            &pin_geometry,
            [112., 102., 5.79],
            [114., 106., 5.81],
        ),
    ];
    r.requirements = vec![m::Requirement {
        id: "contact-intent".into(),
        purpose: text.into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["contact-bottom".into()],
        stage: m::AcceptanceStage::AfterRemoval,
        criterion: m::Criterion::Qualitative {
            criterion: text.into(),
        },
        evidence_method: "nominal geometry only; process and physical outcome unresolved".into(),
        origin: m::RequirementOrigin {
            document: brief,
            pointer: "/requirements/0".into(),
            conversation: "analytic-software-case".into(),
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
    Case {
        frozen: m::freeze(&dir, r).unwrap(),
        dir,
    }
}
fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_input_bytes: 8 * 1024 * 1024,
        max_candidates: 1,
    })
    .unwrap()
}
fn self_fixture() -> Case {
    let mut c = fixture(0.24);
    let repo = root().parent().unwrap().to_path_buf();
    let source =
        evidence::artifact(&repo.join("assets/fslicer/fixtures/overhang-45deg.stl"))
            .unwrap();
    assert_eq!(
        source.sha256,
        "73094da97fc33e1a5b33491a10b2f8741cd6c63584f01c1f1d3e7e82944c5089"
    );
    let corpus: Value = serde_json::from_slice(
        &fs::read(repo.join("assets/fslicer/corpus-v3.json")).unwrap(),
    )
    .unwrap();
    let case = corpus["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "overhang-45deg")
        .unwrap();
    assert_eq!(case["input"]["sha256"], source.sha256);
    fs::copy(&source.path, c.dir.join("cad/overhang-45deg.stl")).unwrap();
    let mut transform = m::IDENTITY;
    transform[0][3] = 100.;
    transform[1][3] = 100.;
    let geometry = m::Geometry {
        artifact: evidence::artifact(&c.dir.join("cad/overhang-45deg.stl")).unwrap(),
        units: "mm".into(),
        source_to_part: m::IDENTITY,
        part_to_plate: transform,
    };
    let raw = fs::read_to_string(c.dir.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let text = "Retain the FS00 overhang-45deg source geometry.";
    brief["name"] = json!("overhang-45deg-foundation");
    brief["intent"] = json!("Nominal foundation on retained geometry; no physical qualification.");
    brief["requirements"] = json!([{"id":"overhang-intent","text":text,"kind":"functional","verify":"nominal geometry only"}]);
    for (axis, value) in [("x_mm", 20.), ("y_mm", 8.), ("z_mm", 8.)] {
        brief["envelope"][axis]["value"] = json!(value);
    }
    fs::write(
        c.dir.join("brief/brief.md"),
        format!(
            "# Retained FS00 overhang\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&c.dir.join("brief/brief.md")).unwrap();
    let cad_path = c.dir.join("cad/opening.cad-part.json");
    let mut cad: Value = serde_json::from_slice(&fs::read(&cad_path).unwrap()).unwrap();
    cad["brief"] = json!(brief);
    cad["source"] = json!(source);
    cad["notes"] = json!(
        "Retained corpus STL imported unchanged into an analytic software workspace; no CAD regeneration or physical validation."
    );
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":geometry.artifact}]);
    write(&cad_path, &cad);
    let mut request = c.frozen.request().declaration().clone();
    request.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&cad_path).unwrap(),
        export_index: 0,
    };
    request.finished_target.geometry = geometry.clone();
    request.objects.truncate(1);
    request.objects[0].geometry = geometry.clone();
    request.features = vec![m::Feature {
        id: "model-volume".into(),
        object_id: "model".into(),
        description:
            "Whole retained mesh bounds for nominal path attribution, not support coverage".into(),
        lineage: vec![source.sha256],
        mapping: m::FeatureMapping::Direct {
            geometry,
            selector: m::Selector::Bounds {
                min_mm: [-8., 0., 0.],
                max_mm: [12., 8., 8.],
            },
        },
    }];
    let req = &mut request.requirements[0];
    req.id = "overhang-intent".into();
    req.purpose = text.into();
    req.feature_ids = vec!["model-volume".into()];
    req.criterion = m::Criterion::Qualitative {
        criterion: text.into(),
    };
    req.evidence_method = "nominal geometry only".into();
    req.origin.document = brief;
    request.slabs.count = 60;
    c.frozen = m::freeze(&c.dir, request).unwrap();
    c
}
fn model_path(
    id: &str,
    x0: f64,
    x1: f64,
    y: f64,
    z: f64,
    height: f64,
    width: f64,
) -> d::NativePath {
    let mut p = path(id, "model", x0, x1, y, z, height, width);
    p.memberships = vec![vec![member("model-volume")]];
    p
}
fn self_classify(plan: &d::DepositionPlan, ids: &[&str]) -> f::FoundationReport {
    f::classify(
        plan,
        &ids.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
        &p::AccuracyPolicy::default(),
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
}
fn self_overlap<'a>(report: &'a f::FoundationReport, id: &str) -> &'a f::WidthOverlapWitness {
    let model = report.models.iter().find(|m| m.path_id == id).unwrap();
    match &model.classification {
        f::FoundationClass::SelfSupported { overlap } => overlap,
        other => panic!("expected actual width support: {other:?}"),
    }
}

#[test]
fn exact_half_local_width_is_supported_but_smaller_overlap_and_narrow_prior_are_not() {
    for (offset, prior_width, current_width, passes) in [
        (0.2, 0.4, 0.4, true),
        (0.20001, 0.4, 0.4, false),
        (0., 0.2, 0.8, false),
    ] {
        let c = self_fixture();
        let p = plan(
            &c,
            vec![
                model_path("bed", 100.4, 103.6, 103., 0.2, 0.2, prior_width),
                model_path(
                    "overhang",
                    100.8,
                    103.2,
                    103. + offset,
                    0.36,
                    0.16,
                    current_width,
                ),
            ],
        );
        let before = serde_json::to_vec(&p).unwrap();
        let r = self_classify(&p, &["bed", "overhang"]);
        assert!(matches!(
            r.models
                .iter()
                .find(|m| m.path_id == "bed")
                .unwrap()
                .classification,
            f::FoundationClass::BedFounded
        ));
        assert_eq!(r.schema, "3dp/native-foundation/2");
        assert_eq!(
            r.policy.width_definition,
            f::WidthDefinition::EveryCentrelineCenteredDiameter
        );
        assert_eq!(r.policy.minimum_previous_width_overlap_fraction, 0.5);
        assert_eq!(
            r.policy.width_overlap_pointer,
            "/initial_geometric_policy/overhang_min_previous_deposited_width_overlap_fraction"
        );
        let target = r.models.iter().find(|m| m.path_id == "overhang").unwrap();
        if passes {
            let proof = self_overlap(&r, "overhang");
            assert!(proof.proved);
            assert_eq!(proof.spans[0].minimum_width_fraction, 0.5);
            assert_eq!(
                proof.spans[0].method,
                f::WidthProofMethod::ConstantParallelStrip
            );
            assert_eq!(proof.supporting_paths, vec!["bed"]);
            assert!(
                r.dependencies
                    .iter()
                    .any(|d| d.before == "bed" && d.after == "overhang")
            );
        } else {
            assert!(
                matches!(&target.classification,f::FoundationClass::Unsupported{code,..} if code=="insufficient_proved_local_width_overlap")
            );
            assert!(!r.dependencies.iter().any(|d| d.after == "overhang"));
        }
        assert_eq!(serde_json::to_vec(&p).unwrap(), before);
        assert_eq!(
            r.desired_volume_mm3,
            p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
        );
        f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();
    }
}

#[test]
fn swept_disk_width_scope_does_not_claim_outer_endcap_area_or_pin_contact_coverage() {
    let c = self_fixture();
    let p = plan(
        &c,
        vec![
            model_path("bed", 100.4, 103.6, 103., 0.2, 0.2, 0.4),
            model_path("overhang", 100.4, 103.6, 103.16, 0.36, 0.16, 0.4),
        ],
    );
    let r = self_classify(&p, &["overhang"]);
    let proof = self_overlap(&r, "overhang");
    assert_eq!(
        proof.spans[0].method,
        f::WidthProofMethod::SweptDiskDiameterBound
    );
    assert!(
        proof.spans[0].minimum_width_fraction > 0.599999
            && proof.spans[0].minimum_width_fraction <= 0.6
    );
    // Beyond the common endpoint, at x=end+.19, each circular cap has
    // transverse half-width sqrt(.2²-.19²). These slices are disjoint after
    // the .16 shift, despite the valid centreline-diameter width bound.
    let half_cap = (0.2_f64.powi(2) - 0.19_f64.powi(2)).sqrt();
    assert!(2. * half_cap < 0.16);
    let pins = fixture(0.24);
    let mut ps = paths(false);
    let target = ps.iter_mut().find(|p| p.id == "bottom").unwrap();
    *target = path("bottom", "model", 112.4, 113.6, 104.32, 6.24, 0.2, 0.8);
    // Same relative widths/offset (.8/.32) cannot pass the distinct complete
    // footprint contact proof. No diameter witness replaces contact coverage.
    let contact = classify(&plan(&pins, ps));
    rejected(&contact, "insufficient_actual_tip_footprint");
}

#[test]
fn endpoint_and_corner_local_width_deficits_remain_unresolved() {
    let c = self_fixture();
    let p = plan(
        &c,
        vec![
            model_path("bed", 100.4, 103.6, 103., 0.2, 0.2, 0.42),
            model_path("overhang", 100.4, 103.6, 103.2, 0.36, 0.16, 0.42),
        ],
    );
    let r = self_classify(&p, &["overhang"]);
    // Straight-strip transverse overlap exceeds half, but endpoint-centred
    // diameters perpendicular to the displacement have much less support.
    assert!((0.42 - 0.2) / 0.42 > 0.5);
    assert!((0.21_f64.powi(2) - 0.2_f64.powi(2)).sqrt() / 0.21 < 0.5);
    assert!(
        matches!(&r.models[0].classification,f::FoundationClass::Unsupported{code,..} if code=="insufficient_proved_local_width_overlap")
    );
    for (corner_shift, passes) in [(0.1, true), (0.3, false)] {
        let mut bed = model_path("bed", 100.4, 103.6, 103., 0.2, 0.2, 0.4);
        bed.points.push(d::PointMm([103.6, 106., 0.2]));
        bed.memberships.push(vec![member("model-volume")]);
        let mut top = model_path("corner", 100.4, 103.6 + corner_shift, 103., 0.36, 0.16, 0.4);
        top.points.push(d::PointMm([103.6, 106., 0.36]));
        top.memberships.push(vec![member("model-volume")]);
        for path in [&mut bed, &mut top] {
            let area = path.bead.height_mm * (path.bead.width_mm - path.bead.height_mm)
                + std::f64::consts::PI * path.bead.height_mm.powi(2) / 4.;
            path.desired_volume_mm3 = path
                .points
                .windows(2)
                .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
                .sum::<f64>()
                * area;
        }
        let r = self_classify(&plan(&c, vec![bed, top]), &["corner"]);
        if passes {
            assert!(
                self_overlap(&r, "corner")
                    .spans
                    .iter()
                    .all(|s| s.minimum_width_fraction >= 0.5)
            );
        } else {
            assert!(matches!(
                &r.models[0].classification,
                f::FoundationClass::Unsupported { .. }
            ));
        }
    }
}

#[test]
fn disconnected_prior_coverage_and_unrooted_or_vertically_separated_models_do_not_support() {
    let c = self_fixture();
    let p = plan(
        &c,
        vec![
            model_path("bed-left", 100.2, 101.4, 103., 0.2, 0.2, 0.4),
            model_path("bed-right", 102.6, 103.8, 103., 0.2, 0.2, 0.4),
            model_path("overhang", 100.4, 103.6, 103., 0.36, 0.16, 0.4),
        ],
    );
    let r = self_classify(&p, &["overhang"]);
    assert!(
        matches!(&r.models[0].classification,f::FoundationClass::Unsupported{code,..} if code=="insufficient_proved_local_width_overlap")
    );
    assert!(!r.dependencies.iter().any(|d| d.after == "overhang"));
    for (lower_z, upper_z, lower_h) in [(0.36, 0.52, 0.16), (0.2, 0.37, 0.2), (0.16, 0.32, 0.16)] {
        let ps = vec![
            model_path("lower", 100.4, 103.6, 103., lower_z, lower_h, 0.4),
            model_path("upper", 100.8, 103.2, 103., upper_z, 0.16, 0.4),
        ];
        let p = d::DepositionPlan::new(
            &c.frozen,
            ps.into_iter().map(|p| (p.id.clone(), p)).collect(),
            vec![d::Dependency {
                before: "lower".into(),
                after: "upper".into(),
                reason: "caller order does not prove rooting or adjacency".into(),
            }],
            &d::Limits::default(),
        )
        .unwrap();
        let r = self_classify(&p, &["upper"]);
        assert!(
            matches!(&r.models[0].classification,f::FoundationClass::Unsupported{code,..} if code=="no_rooted_previous_model_deposition")
        );
    }
}

#[test]
fn a_row_two_strata_below_cannot_replace_changed_previous_layer_material() {
    let c = self_fixture();
    for (middle_y, supported) in [(103., true), (103.399, false)] {
        let p = plan(
            &c,
            vec![
                model_path("old-row", 100.4, 103.6, 103., 0.2, 0.2, 0.42),
                model_path("middle-bed", 100.4, 103.6, 103.399, 0.2, 0.2, 0.42),
                model_path("middle-row", 100.4, 103.6, middle_y, 0.36, 0.16, 0.42),
                model_path("upper-row", 100.4, 103.6, 103., 0.52, 0.16, 0.44628),
            ],
        );
        let report = self_classify(&p, &["upper-row"]);
        assert!(matches!(
            &report
                .model_roots
                .iter()
                .find(|r| r.path_id == "middle-row")
                .unwrap()
                .root,
            f::ModelRoot::PriorModelDeposition { .. }
        ));
        let upper = &report.models[0].classification;
        if supported {
            assert!(
                matches!(upper, f::FoundationClass::SelfSupported { overlap } if overlap.proved)
            );
            assert!(
                report
                    .dependencies
                    .iter()
                    .any(|edge| { edge.before == "middle-row" && edge.after == "upper-row" })
            );
        } else {
            assert!(matches!(upper, f::FoundationClass::Unsupported { code, .. }
                if code == "insufficient_proved_local_width_overlap"));
            assert!(
                !report
                    .dependencies
                    .iter()
                    .any(|edge| edge.after == "upper-row")
            );
        }
        // The old row remains present at the same XY in both cases; neither
        // its geometry nor a valid root two strata below can skip layer 2.
        assert!(p.paths.contains_key("old-row"));
        f::verify(&report, &p, &d::Limits::default(), &mut budget()).unwrap();
    }
}

#[test]
fn self_support_keeps_bed_exclusions_and_dependency_cycles() {
    let mut c = self_fixture();
    let ps = vec![
        model_path("bed", 100.4, 103.6, 103., 0.2, 0.2, 0.4),
        model_path("overhang", 100.8, 103.2, 103.16, 0.36, 0.16, 0.4),
    ];
    let p = plan(&c, ps.clone());
    let r = self_classify(&p, &["overhang"]);
    assert!(
        matches!(
            &r.models[0].classification,
            f::FoundationClass::SelfSupported { .. }
        ),
        "positive width proof required"
    );
    let reversed = d::DepositionPlan::new(
        &c.frozen,
        p.paths.clone(),
        vec![d::Dependency {
            before: "overhang".into(),
            after: "bed".into(),
            reason: "planted reverse root ordering".into(),
        }],
        &d::Limits::default(),
    )
    .unwrap();
    assert_eq!(
        f::classify(
            &reversed,
            &["overhang".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "foundation_dependency_cycle"
    );
    let mut req = c.frozen.request().declaration().clone();
    req.finished_target.geometry.part_to_plate[0][3] = 5.;
    req.finished_target.geometry.part_to_plate[1][3] = 5.;
    req.objects[0].geometry = req.finished_target.geometry.clone();
    let m::FeatureMapping::Direct { geometry, .. } = &mut req.features[0].mapping else {
        panic!("source feature")
    };
    *geometry = req.finished_target.geometry.clone();
    c.frozen = m::freeze(&c.dir, req).unwrap();
    let mut bed = model_path("excluded", 5.4, 8.6, 8., 0.2, 0.2, 0.4);
    bed.memberships = vec![vec![member("model-volume")]];
    let r = self_classify(&plan(&c, vec![bed]), &["excluded"]);
    assert!(
        matches!(&r.models[0].classification,f::FoundationClass::Unsupported{code,..} if code=="model_outside_bound_bed_domain")
    );
}

#[test]
fn retained_overhang_45deg_complete_section_wall_intent_has_rooted_width_foundations_without_pins()
{
    let mut c = self_fixture();
    let accuracy = p::AccuracyPolicy::default();
    // The retained source is globally inward. Keep that original refusal and
    // target; a deliberately authored fresh orientation-only candidate provides
    // the positive source-to-deposition test. No input vertex or profile moves.
    assert_eq!(
        p::section_plan(&c.frozen, &accuracy, &mut budget())
            .unwrap_err()
            .code,
        "contour_orientation"
    );
    let original_target = c.frozen.request().declaration().finished_target.clone();
    let original_object = c.frozen.candidate().objects()[0].clone();
    let candidate =
        p::prepare_inward_convex_shell_candidate(&original_object, &accuracy, &mut budget())
            .unwrap();
    p::verify_orientation_candidate(&candidate.record, &candidate.stl, &mut budget()).unwrap();
    assert_eq!(candidate.record.triangle_count, 12);
    assert_eq!(candidate.record.maximum_vertex_displacement_mm, 0.);
    let candidate_path = c.dir.join("cad/overhang-explicit-orientation.stl");
    fs::write(&candidate_path, &candidate.stl).unwrap();
    let record_path = c.dir.join("cad/overhang-explicit-orientation.json");
    write(&record_path, &json!(candidate.record));
    let old_cad_path = c.dir.join("cad/opening.cad-part.json");
    let mut new_cad: Value = serde_json::from_slice(&fs::read(&old_cad_path).unwrap()).unwrap();
    new_cad["source"] = json!(evidence::artifact(&record_path).unwrap());
    new_cad["notes"] = json!(
        "Explicit inward convex-shell orientation candidate. Original target and source remain unchanged; source facet i maps to candidate facet i with vertex order [0,2,1]. No positional geometry change."
    );
    new_cad["exports"][0]["file"] = json!(evidence::artifact(&candidate_path).unwrap());
    let new_cad_path = c.dir.join("cad/overhang-orientation.cad-part.json");
    write(&new_cad_path, &new_cad);
    let mut declaration = c.frozen.request().declaration().clone();
    if let m::WorkspaceSource::Engineered { cad, .. } = &mut declaration.source {
        *cad = evidence::artifact(&new_cad_path).unwrap();
    } else {
        panic!("engineered source");
    }
    declaration.objects[0].geometry.artifact = evidence::artifact(&candidate_path).unwrap();
    if let m::FeatureMapping::Direct { geometry, .. } = &mut declaration.features[0].mapping {
        *geometry = declaration.objects[0].geometry.clone();
    } else {
        panic!("exact bounds selector");
    }
    declaration.features[0]
        .lineage
        .push(evidence::artifact(&record_path).unwrap().sha256);
    c.frozen = m::freeze(&c.dir, declaration).unwrap();
    assert_eq!(
        c.frozen.request().declaration().finished_target,
        original_target
    );
    let original_mesh = p::load_object(&original_object, &[], &accuracy, &mut budget()).unwrap();
    let candidate_mesh = p::load_object(
        &c.frozen.candidate().objects()[0],
        &[],
        &accuracy,
        &mut budget(),
    )
    .unwrap();
    for (old, new) in original_mesh
        .triangles()
        .iter()
        .zip(candidate_mesh.triangles())
    {
        let old = old.map(|i| original_mesh.vertices()[i]);
        assert_eq!(
            new.map(|i| candidate_mesh.vertices()[i]),
            [old[0], old[2], old[1]]
        );
    }
    let sections = p::section_plan(&c.frozen, &accuracy, &mut budget()).unwrap();
    assert!(sections.layer_policy.is_some());
    assert_eq!(sections.objects.len(), 1);
    let q = p::Quantizer::new(&accuracy).unwrap();
    assert_eq!(q.mm(sections.slabs.last().unwrap().top), 8.);
    assert_eq!(sections.slabs.len(), 50);
    let policy = walls::WallPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        count: 1,
        spacing_mm: 0.42,
        order: walls::WallOrder::OuterFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: accuracy.clone(),
    };
    let generated = walls::generate_walls(
        &c.frozen,
        &sections,
        &policy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        generated.unresolved.is_empty(),
        "{:?}",
        generated.unresolved
    );
    let intent = generated
        .deposition
        .as_ref()
        .expect("complete actual FS05 native intent");
    assert_eq!(generated.layers.len(), sections.slabs.len());
    assert_eq!(intent.paths.len(), 50);
    assert!(
        intent
            .objects
            .iter()
            .all(|o| o.role == d::ObjectRole::FinishedModel)
    );
    assert!(
        intent
            .paths
            .values()
            .all(|p| p.points.first() == p.points.last() && p.points.len() >= 5)
    );
    let before = serde_json::to_vec(intent).unwrap();
    let ids: Vec<_> = intent.paths.keys().cloned().collect();
    let r = f::classify(
        intent,
        &ids,
        &accuracy,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(r.pins.is_empty());
    assert_eq!(r.model_roots.len(), 50);
    assert_eq!(
        r.models
            .iter()
            .filter(|m| matches!(m.classification, f::FoundationClass::BedFounded))
            .count(),
        1
    );
    assert_eq!(
        r.models
            .iter()
            .filter(|m| matches!(m.classification, f::FoundationClass::SelfSupported { .. }))
            .count(),
        49
    );
    assert!(r.models.iter().all(|m| !matches!(
        m.classification,
        f::FoundationClass::Unsupported { .. }
            | f::FoundationClass::ContactFoundedPendingProcess { .. }
    )));
    assert!(
        r.models
            .iter()
            .filter_map(|m| {
                if let f::FoundationClass::SelfSupported { overlap } = &m.classification {
                    Some(overlap)
                } else {
                    None
                }
            })
            .flat_map(|p| &p.spans)
            .all(|s| s.minimum_width_fraction >= 0.5)
    );
    assert!(
        r.models
            .iter()
            .filter_map(|m| {
                if let f::FoundationClass::SelfSupported { overlap } = &m.classification {
                    Some(overlap)
                } else {
                    None
                }
            })
            .flat_map(|p| &p.spans)
            .any(|s| s.method == f::WidthProofMethod::SweptDiskDiameterBound)
    );
    assert_eq!(
        r.desired_volume_mm3,
        intent
            .paths
            .values()
            .map(|p| p.desired_volume_mm3)
            .sum::<f64>()
    );
    assert_eq!(serde_json::to_vec(intent).unwrap(), before);
    let mut order: Vec<_> = intent.paths.values().collect();
    order.sort_by(|a, b| {
        a.stratum
            .top_z_mm
            .total_cmp(&b.stratum.top_z_mm)
            .then(a.id.cmp(&b.id))
    });
    for pair in order.windows(2) {
        assert!(
            r.dependencies
                .iter()
                .any(|d| d.before == pair[0].id && d.after == pair[1].id)
        );
    }
    let augmented = d::DepositionPlan::new(
        intent.manufacturing.single().unwrap(),
        intent.paths.clone(),
        r.dependencies.clone(),
        &d::Limits::default(),
    )
    .unwrap();
    let order: Vec<_> = order.iter().map(|p| p.id.clone()).collect();
    d::ScheduledPlan::from_native(&augmented, &order, &d::Limits::default()).unwrap();
    let reopened: f::FoundationReport =
        serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
    f::verify(&reopened, intent, &d::Limits::default(), &mut budget()).unwrap();
}
fn member(id: &str) -> d::FeatureMembership {
    d::FeatureMembership {
        feature_id: id.into(),
        start_fraction: 0.,
        end_fraction: 1.,
    }
}
fn path(
    id: &str,
    object: &str,
    x0: f64,
    x1: f64,
    y: f64,
    z: f64,
    height: f64,
    width: f64,
) -> d::NativePath {
    let members = if object == "model" {
        vec![member("contact-bottom")]
    } else if z == 5.8 {
        vec![member("pin-tip")]
    } else {
        vec![]
    };
    d::NativePath {
        id: id.into(),
        object_id: object.into(),
        material_id: "example-polymer".into(),
        tool: 0,
        role: d::ExtrusionRole::Model,
        stratum: d::Stratum {
            id: format!("z-{z}"),
            top_z_mm: z,
            height_mm: height,
        },
        points: vec![d::PointMm([x0, y, z]), d::PointMm([x1, y, z])],
        bead: d::DesiredBead {
            width_mm: width,
            height_mm: height,
            cross_section: d::CrossSection::RoundedRectangle,
        },
        desired_volume_mm3: (x1 - x0).abs()
            * (height * (width - height) + std::f64::consts::PI * height * height / 4.),
        memberships: vec![members],
    }
}
fn paths(taper: bool) -> Vec<d::NativePath> {
    let mut paths = Vec::new();
    // Original FS00 native fixed slab policy: .20 then .16 to 5.80. These are
    // actual positive-length beads, not stored footprints or rooted flags.
    for i in 0..=35 {
        let z = (20 + 16 * i) as f64 / 100.;
        let width = if taper {
            0.8 - 0.1 * i as f64 / 35.
        } else {
            0.8
        };
        paths.push(path(
            &format!("pin-{i:02}"),
            "designed_pins",
            112.4,
            113.6,
            104.,
            z,
            if i == 0 { 0.2 } else { 0.16 },
            width,
        ));
    }
    let mut model = path("bottom", "model", 112.6, 113.4, 104., 6.24, 0.2, 0.4);
    // Gap must use bead height .20, not this independent .16 stratum metadata.
    model.stratum.height_mm = 0.16;
    paths.push(model);
    paths
}
fn plan(c: &Case, paths: Vec<d::NativePath>) -> d::DepositionPlan {
    d::DepositionPlan::new(
        &c.frozen,
        paths.into_iter().map(|p| (p.id.clone(), p)).collect(),
        vec![],
        &d::Limits::default(),
    )
    .unwrap()
}
fn classify(p: &d::DepositionPlan) -> f::FoundationReport {
    f::classify(
        p,
        &["bottom".into()],
        &p::AccuracyPolicy::default(),
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap()
}
fn positive(r: &f::FoundationReport) -> (&f::CoverageWitness, &Vec<f::ContactWitness>) {
    match &r.models[0].classification {
        f::FoundationClass::ContactFoundedPendingProcess { coverage, contacts } => {
            (coverage, contacts)
        }
        other => panic!("expected complete nominal foundation, got {other:?}"),
    }
}
fn rejected(r: &f::FoundationReport, code: &str) {
    assert!(
        matches!(&r.models[0].classification,f::FoundationClass::Unsupported {code:c,..} if c==code),
        "{:?}",
        r.models[0]
    );
    assert!(!r.dependencies.iter().any(|d| d.after == "bottom"));
}

#[test]
fn rooted_vertical_and_tapered_pin_beads_found_complete_model_footprint_with_exact_prerequisites() {
    for taper in [false, true] {
        let c = fixture(0.24);
        let p = plan(&c, paths(taper));
        let before = serde_json::to_vec(&p).unwrap();
        let r = classify(&p);
        let (coverage, contacts) = positive(&r);
        assert_eq!(coverage.status, f::CoverageStatus::Covered);
        assert_eq!(coverage.supporting_paths, vec!["pin-35"]);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].quantized_gap_mm, 0.24);
        assert!((contacts[0].nominal_gap_mm - 0.24).abs() < 1e-12);
        assert_eq!(contacts[0].model_bead_bottom_z_mm, 6.04);
        assert_eq!(contacts[0].pin_top_z_mm, 5.8);
        assert_eq!(r.policy.minimum_gap_mm, 0.16);
        assert_eq!(r.policy.maximum_gap_mm, 0.32);
        assert_eq!(r.pins.len(), 36);
        assert!(matches!(r.pins[0].root, f::PinRoot::BedPlane));
        assert!(
            r.pins[1..]
                .iter()
                .all(|p| matches!(p.root, f::PinRoot::PriorPinDeposition { .. }))
        );
        let mut expected = vec![("pin-35".to_owned(), "bottom".to_owned())];
        expected.extend((1..=35).map(|i| (format!("pin-{:02}", i - 1), format!("pin-{i:02}"))));
        expected.sort();
        let mut actual: Vec<_> = r
            .dependencies
            .iter()
            .map(|d| (d.before.clone(), d.after.clone()))
            .collect();
        actual.sort();
        assert_eq!(actual, expected);
        let mut edges = p.dependencies.clone();
        edges.extend(r.dependencies.clone());
        let ordered = d::DepositionPlan::new(
            p.manufacturing.single().unwrap(),
            p.paths.clone(),
            edges,
            &d::Limits::default(),
        )
        .unwrap();
        let mut order: Vec<_> = (0..=35).map(|i| format!("pin-{i:02}")).collect();
        order.push("bottom".into());
        d::ScheduledPlan::from_native(&ordered, &order, &d::Limits::default()).unwrap();
        order.swap(0, 36);
        assert!(d::ScheduledPlan::from_native(&ordered, &order, &d::Limits::default()).is_err());
        assert_eq!(serde_json::to_vec(&p).unwrap(), before);
        assert_eq!(
            r.desired_volume_mm3,
            p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
        );
        assert_eq!(r.manufacturing_request_sha256, c.frozen.request_sha256());
        assert_eq!(r.candidate_sha256, c.frozen.candidate_sha256());
        assert!(r.pins.iter().all(|w| {
            w.geometry_sha256
                == c.frozen.request().declaration().objects[1]
                    .geometry
                    .artifact
                    .sha256
        }));
    }
}

#[test]
fn actual_overlapping_pin_sweeps_cover_union_interior_but_sparse_tips_do_not_fill_between() {
    for sparse in [false, true] {
        let c = fixture(0.24);
        let mut ps = Vec::new();
        for i in 0..=35 {
            let z = (20 + 16 * i) as f64 / 100.;
            let h = if i == 0 { 0.2 } else { 0.16 };
            let spans = if sparse {
                [(112.3, 112.5), (113.5, 113.7)]
            } else {
                [(112.4, 113.0), (113.0, 113.6)]
            };
            for (j, (a, zx)) in spans.into_iter().enumerate() {
                ps.push(path(
                    &format!("pin-{i:02}-{j}"),
                    "designed_pins",
                    a,
                    zx,
                    104.,
                    z,
                    h,
                    if sparse { 0.4 } else { 0.8 },
                ));
            }
        }
        ps.push(path("bottom", "model", 112.5, 113.5, 104., 6.24, 0.2, 0.3));
        let r = classify(&plan(&c, ps));
        if sparse {
            rejected(&r, "insufficient_actual_tip_footprint");
            let f::FoundationClass::Unsupported {
                coverage: Some(proof),
                ..
            } = &r.models[0].classification
            else {
                panic!("located hole")
            };
            assert_eq!(proof.status, f::CoverageStatus::Uncovered);
            let xy = proof.point_mm.unwrap();
            assert!(
                xy[0] > 112.7 && xy[0] < 113.3,
                "located inside actual missing middle: {xy:?}"
            );
        } else {
            let (proof, contacts) = positive(&r);
            assert!(
                proof.cells_checked > 0,
                "exercise union-area proof, not only single-capsule containment"
            );
            assert_eq!(proof.supporting_paths, vec!["pin-35-0", "pin-35-1"]);
            assert_eq!(contacts.len(), 2);
        }
    }
}

#[test]
fn retained_raw_pin_mesh_and_a_tip_without_earlier_beads_never_establish_rooting() {
    let c = fixture(0.24);
    let mut ps = paths(false);
    ps.retain(|p| p.id == "pin-35" || p.id == "bottom");
    let p = plan(&c, ps);
    let r = classify(&p);
    assert!(
        matches!(&r.pins[0].root,f::PinRoot::Unsupported {code,..} if code=="pin_not_fully_rooted")
    );
    rejected(&r, "no_rooted_tip_at_declared_quantized_gap");
    assert_eq!(p.objects.len(), 2, "raw pin source still bound and present");
}

#[test]
fn shifted_intermediate_pin_layer_breaks_all_later_roots_despite_unchanged_source_box() {
    let c = fixture(0.24);
    let mut ps = paths(false);
    let broken = ps.iter_mut().find(|p| p.id == "pin-17").unwrap();
    for p in &mut broken.points {
        p.0[1] += 1.;
    }
    let r = classify(&plan(&c, ps));
    assert!(
        r.pins[..17]
            .iter()
            .all(|p| !matches!(p.root, f::PinRoot::Unsupported { .. }))
    );
    assert!(
        r.pins[17..]
            .iter()
            .all(|p| matches!(p.root, f::PinRoot::Unsupported { .. }))
    );
    rejected(&r, "no_rooted_tip_at_declared_quantized_gap");
}

#[test]
fn tip_centreline_contact_is_insufficient_for_wider_required_model_footprint() {
    let c = fixture(0.24);
    let mut ps = paths(false);
    let p = ps.iter_mut().find(|p| p.id == "bottom").unwrap();
    p.bead.width_mm = 1.1;
    p.desired_volume_mm3 =
        (p.points[1].0[0] - p.points[0].0[0]) * (0.2 * (1.1 - 0.2) + std::f64::consts::PI * 0.01);
    let r = classify(&plan(&c, ps));
    rejected(&r, "insufficient_actual_tip_footprint");
}

#[test]
fn quantized_gap_limits_and_exact_declared_contact_are_both_enforced() {
    for (declared, actual, passes) in [
        (0.16_f64, 0.16_f64, true),
        (0.32, 0.32, true),
        (0.24, 0.24, true),
        (0., 0., false),
        (0.4, 0.4, false),
        (0.24, 0.2, false),
    ] {
        let c = fixture(declared);
        let mut ps = paths(false);
        let p = ps.iter_mut().find(|p| p.id == "bottom").unwrap();
        let z = (60000. + actual * 10000.).round() / 10000.;
        p.stratum.top_z_mm = z;
        for v in &mut p.points {
            v.0[2] = z;
        }
        let r = classify(&plan(&c, ps));
        assert_eq!(r.models[0].candidate_contacts[0].quantized_gap_mm, actual);
        if passes {
            positive(&r);
        } else {
            rejected(&r, "no_rooted_tip_at_declared_quantized_gap");
        }
    }
}

#[test]
fn altered_reports_and_stale_paths_cannot_replace_rederived_nominal_coverage() {
    let c = fixture(0.24);
    let p = plan(&c, paths(false));
    let r = classify(&p);
    let reopened: f::FoundationReport =
        serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
    assert_eq!(reopened, r);
    f::verify(&reopened, &p, &d::Limits::default(), &mut budget()).unwrap();
    let mut stale = p.clone();
    stale.paths.get_mut("pin-35").unwrap().points[0].0[1] += 0.1;
    assert_eq!(
        f::classify(
            &stale,
            &["bottom".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "stale_hash"
    );
}

#[test]
fn contradictory_source_dependencies_are_not_silently_reordered_into_a_success() {
    let c = fixture(0.24);
    let p = plan(&c, paths(false));
    let p = d::DepositionPlan::new(
        p.manufacturing.single().unwrap(),
        p.paths.clone(),
        vec![d::Dependency {
            before: "bottom".into(),
            after: "pin-00".into(),
            reason: "planted reversed requirement".into(),
        }],
        &d::Limits::default(),
    )
    .unwrap();
    assert_eq!(
        f::classify(
            &p,
            &["bottom".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "foundation_dependency_cycle"
    );
}

#[test]
fn buried_declared_tip_cannot_certify_gap_occupied_by_direct_or_transitive_predecessor() {
    for transitive in [false, true] {
        let c = fixture(0.24);
        let mut ps = paths(false);
        let extra = path(
            "pin-36",
            "designed_pins",
            112.4,
            113.6,
            104.,
            5.96,
            0.16,
            0.8,
        );
        assert!(extra.memberships.iter().all(Vec::is_empty));
        ps.push(extra);
        let edges = if transitive {
            // A spatially disjoint native model visit carries the ordering
            // relation. Its source selector and actual volume remain validated.
            ps.push(path("relay", "model", 112.6, 113.4, 105., 6.24, 0.2, 0.4));
            vec![
                d::Dependency {
                    before: "pin-36".into(),
                    after: "relay".into(),
                    reason: "actual prior pin deposition".into(),
                },
                d::Dependency {
                    before: "relay".into(),
                    after: "bottom".into(),
                    reason: "explicit later model visit".into(),
                },
            ]
        } else {
            vec![d::Dependency {
                before: "pin-36".into(),
                after: "bottom".into(),
                reason: "actual prior pin deposition".into(),
            }]
        };
        let p = d::DepositionPlan::new(
            &c.frozen,
            ps.into_iter().map(|p| (p.id.clone(), p)).collect(),
            edges.clone(),
            &d::Limits::default(),
        )
        .unwrap();
        let before = serde_json::to_vec(&p).unwrap();
        let r = classify(&p);
        let pin = r.pins.iter().find(|p| p.path_id == "pin-36").unwrap();
        assert!(matches!(pin.root, f::PinRoot::PriorPinDeposition { .. }));
        assert_eq!(pin.bead_bottom_z_mm, 5.8);
        assert!(matches!(&r.models[0].classification,
            f::FoundationClass::Unsupported { code, .. } if code == "prior_material_in_declared_contact_gap"));
        let obstruction = r.models[0].gap_obstruction.as_ref().unwrap();
        assert_eq!(obstruction.obstructing_path, "pin-36");
        assert_eq!(obstruction.obstructing_object, "designed_pins");
        assert_eq!(obstruction.obstructing_span, 0);
        assert_eq!(
            obstruction.order_provenance,
            f::GapOrderProvenance::CallerPredecessor
        );
        assert_eq!(obstruction.required_span, 0);
        assert_eq!(obstruction.declared_tip_path, "pin-35");
        assert_eq!(obstruction.declared_tip_top_z_mm, 5.8);
        assert_eq!(obstruction.obstructing_top_z_mm, 5.96);
        assert_eq!(obstruction.model_bead_bottom_z_mm, 6.04);
        assert_eq!(obstruction.quantized_clearance_mm, 0.08);
        assert!(obstruction.quantized_clearance_mm < r.policy.minimum_gap_mm);
        assert!((112.4..=113.6).contains(&obstruction.point_mm[0]));
        assert_eq!(obstruction.point_mm[1], 104.);
        assert!(
            r.models[0]
                .candidate_contacts
                .iter()
                .any(|c| c.pin_path == "pin-35" && c.quantized_gap_mm == 0.24)
        );
        for edge in edges {
            assert!(r.dependencies.contains(&edge));
        }
        assert_eq!(serde_json::to_vec(&p).unwrap(), before);
        assert_eq!(
            r.desired_volume_mm3,
            p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
        );
        f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();
    }
}

#[test]
fn taller_rooted_pin_checks_actual_sweep_edges_but_disjoint_material_preserves_contact() {
    for (y, obstructed) in [(104.5, true), (105., false)] {
        let c = fixture(0.24);
        let mut ps = paths(false);
        // Root the *actual* extra group from the bed. Its .8 mm bead edge
        // intersects the model's .4 mm bead at y104.5, but not at y105.
        for i in 0..=36 {
            ps.push(path(
                &format!("side-{i:02}"),
                "designed_pins",
                112.4,
                113.6,
                y,
                (20 + 16 * i) as f64 / 100.,
                if i == 0 { 0.2 } else { 0.16 },
                0.8,
            ));
        }
        let p = d::DepositionPlan::new(
            &c.frozen,
            ps.into_iter().map(|p| (p.id.clone(), p)).collect(),
            vec![d::Dependency {
                before: "side-36".into(),
                after: "bottom".into(),
                reason: "actual prior separate pin column".into(),
            }],
            &d::Limits::default(),
        )
        .unwrap();
        let r = classify(&p);
        let side = r.pins.iter().find(|p| p.path_id == "side-36").unwrap();
        assert!(matches!(side.root, f::PinRoot::PriorPinDeposition { .. }));
        assert_eq!(side.top_z_mm, 5.96);
        if obstructed {
            assert!(matches!(&r.models[0].classification,
                f::FoundationClass::Unsupported { code, .. } if code == "prior_material_in_declared_contact_gap"));
            let located = r.models[0].gap_obstruction.as_ref().unwrap();
            assert_eq!(located.obstructing_path, "side-36");
            assert_eq!(
                located.order_provenance,
                f::GapOrderProvenance::CallerPredecessor
            );
            assert_eq!(located.quantized_clearance_mm, 0.08);
            assert!(located.point_mm[1] > 104.1 && located.point_mm[1] < 104.2);
        } else {
            let (coverage, contacts) = positive(&r);
            assert_eq!(coverage.supporting_paths, vec!["pin-35"]);
            assert_eq!(contacts.len(), 1);
            assert_eq!(contacts[0].quantized_gap_mm, 0.24);
            assert!(r.models[0].gap_obstruction.is_none());
            assert!(
                r.dependencies
                    .iter()
                    .any(|d| d.before == "side-36" && d.after == "bottom")
            );
        }
        assert_eq!(
            r.desired_volume_mm3,
            p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
        );
    }
}

#[test]
fn missing_pin_order_edge_cannot_hide_gap_material_or_rewrite_caller_contact_reason() {
    for caller_contact_edge in [false, true] {
        let c = fixture(0.24);
        let mut ps = paths(false);
        ps.push(path(
            "pin-36",
            "designed_pins",
            112.4,
            113.6,
            104.,
            5.96,
            0.16,
            0.8,
        ));
        let caller_edge = d::Dependency {
            before: "pin-35".into(),
            after: "bottom".into(),
            // Deliberately identical wording to the derived contact edge.
            reason: "actual contact footprint before model".into(),
        };
        let dependencies = if caller_contact_edge {
            vec![caller_edge.clone()]
        } else {
            vec![]
        };
        let p = d::DepositionPlan::new(
            &c.frozen,
            ps.into_iter().map(|p| (p.id.clone(), p)).collect(),
            dependencies,
            &d::Limits::default(),
        )
        .unwrap();
        assert!(!p.dependencies.iter().any(|d| d.before == "pin-36"));
        let r = classify(&p);
        let pin = r.pins.iter().find(|p| p.path_id == "pin-36").unwrap();
        assert!(matches!(pin.root, f::PinRoot::PriorPinDeposition { .. }));
        assert!(matches!(&r.models[0].classification,
            f::FoundationClass::Unsupported { code, .. } if code == "prior_material_in_declared_contact_gap"));
        let obstruction = r.models[0].gap_obstruction.as_ref().unwrap();
        assert_eq!(obstruction.obstructing_path, "pin-36");
        assert_eq!(
            obstruction.order_provenance,
            f::GapOrderProvenance::NotRequiredBeforeModel
        );
        assert_eq!(obstruction.obstructing_bead_bottom_z_mm, 5.8);
        assert_eq!(obstruction.quantized_clearance_mm, 0.08);
        assert!(
            r.dependencies
                .iter()
                .any(|d| d.before == "pin-35" && d.after == "pin-36")
        );
        let contact_edge = r
            .dependencies
            .iter()
            .find(|d| d.before == "pin-35" && d.after == "bottom")
            .unwrap();
        if caller_contact_edge {
            assert_eq!(contact_edge, &caller_edge);
        } else {
            assert_eq!(
                contact_edge.reason,
                "nominal footprint overlap only; contact gap obstructed"
            );
            assert!(!r.dependencies.iter().any(
                |d| d.after == "bottom" && d.reason == "actual contact footprint before model"
            ));
        }
        f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();
    }
}

#[test]
fn unlinked_side_column_checks_bead_edge_overlap_and_preserves_disjoint_positive() {
    for (y, obstructed) in [(104.5, true), (105., false)] {
        let c = fixture(0.24);
        let mut ps = paths(false);
        for i in 0..=36 {
            ps.push(path(
                &format!("side-{i:02}"),
                "designed_pins",
                112.4,
                113.6,
                y,
                (20 + 16 * i) as f64 / 100.,
                if i == 0 { 0.2 } else { 0.16 },
                0.8,
            ));
        }
        let p = plan(&c, ps);
        assert!(p.dependencies.is_empty());
        let r = classify(&p);
        let side = r.pins.iter().find(|p| p.path_id == "side-36").unwrap();
        assert!(matches!(side.root, f::PinRoot::PriorPinDeposition { .. }));
        assert_eq!(side.top_z_mm, 5.96);
        if obstructed {
            assert!(matches!(&r.models[0].classification,
                f::FoundationClass::Unsupported { code, .. } if code == "prior_material_in_declared_contact_gap"));
            let located = r.models[0].gap_obstruction.as_ref().unwrap();
            assert_eq!(located.obstructing_path, "side-36");
            assert_eq!(
                located.order_provenance,
                f::GapOrderProvenance::NotRequiredBeforeModel
            );
            assert_eq!(located.quantized_clearance_mm, 0.08);
            assert!(located.point_mm[1] > 104.1 && located.point_mm[1] < 104.2);
        } else {
            let (coverage, contacts) = positive(&r);
            assert_eq!(coverage.supporting_paths, vec!["pin-35"]);
            assert_eq!(contacts.len(), 1);
            assert_eq!(contacts[0].quantized_gap_mm, 0.24);
            assert!(r.models[0].gap_obstruction.is_none());
            assert!(r.dependencies.iter().any(|d| d.before == "pin-35"
                && d.after == "bottom"
                && d.reason == "actual contact footprint before model"));
        }
        assert!(
            !r.dependencies
                .iter()
                .any(|d| d.before == "side-36" && d.after == "bottom")
        );
        assert_eq!(
            r.desired_volume_mm3,
            p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
        );
    }
}

#[test]
fn same_layer_overlapping_predecessor_occupies_no_gap_but_lower_model_material_does() {
    for (z, same_layer) in [(6.24, true), (6.20, false)] {
        let c = fixture(0.24);
        let mut ps = paths(false);
        // Actual swept beads overlap in XY. The same-layer bead starts exactly
        // at the contact-bottom plane, so none of it occupies the open gap.
        ps.push(path(
            "adjacent-model",
            "model",
            112.6,
            113.4,
            104.1,
            z,
            0.2,
            0.4,
        ));
        let edge = d::Dependency {
            before: "adjacent-model".into(),
            after: "bottom".into(),
            reason: "caller same-layer ordering".into(),
        };
        let p = d::DepositionPlan::new(
            &c.frozen,
            ps.into_iter().map(|p| (p.id.clone(), p)).collect(),
            vec![edge.clone()],
            &d::Limits::default(),
        )
        .unwrap();
        let before = serde_json::to_vec(&p).unwrap();
        let r = classify(&p);
        assert!(r.dependencies.contains(&edge));
        if same_layer {
            let (coverage, contacts) = positive(&r);
            assert_eq!(coverage.supporting_paths, vec!["pin-35"]);
            assert_eq!(contacts.len(), 1);
            assert_eq!(contacts[0].model_bead_bottom_z_mm, 6.04);
            assert_eq!(contacts[0].quantized_gap_mm, 0.24);
            assert!(r.models[0].gap_obstruction.is_none());
        } else {
            assert!(matches!(&r.models[0].classification,
                f::FoundationClass::Unsupported { code, .. } if code == "prior_material_in_declared_contact_gap"));
            let located = r.models[0].gap_obstruction.as_ref().unwrap();
            assert_eq!(located.obstructing_path, "adjacent-model");
            assert_eq!(located.obstructing_object, "model");
            assert_eq!(located.obstructing_bead_bottom_z_mm, 6.0);
            assert_eq!(
                located.order_provenance,
                f::GapOrderProvenance::CallerPredecessor
            );
        }
        assert_eq!(serde_json::to_vec(&p).unwrap(), before);
        assert_eq!(
            r.desired_volume_mm3,
            p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
        );
    }
}

#[test]
fn cancellation_returns_no_partial_report() {
    let c = fixture(0.24);
    let p = plan(&c, paths(false));
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        f::classify(
            &p,
            &["bottom".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut cancelled
        )
        .unwrap_err()
        .code,
        "cancelled"
    );
}

#[test]
fn verify_checks_the_recorded_hash_and_plan_binding_without_reclassifying() {
    let c = fixture(0.24);
    let p = plan(&c, paths(false));
    let r = classify(&p);
    f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();
    // An edit that is not re-hashed is refused by the recorded content hash.
    let mut edited = r.clone();
    edited.models[0].path_sha256 = "0".repeat(64);
    assert_eq!(
        f::verify(&edited, &p, &d::Limits::default(), &mut budget())
            .unwrap_err()
            .code,
        "foundation_mismatch"
    );
    // A consistently hashed report that names a different plan is refused.
    let mut other_plan = r.clone();
    other_plan.deposition_plan_sha256 = "0".repeat(64);
    other_plan.sha256.clear();
    other_plan.sha256 = m::canonical_hash(&other_plan).unwrap();
    assert_eq!(
        f::verify(&other_plan, &p, &d::Limits::default(), &mut budget())
            .unwrap_err()
            .code,
        "foundation_mismatch"
    );
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        f::verify(&r, &p, &d::Limits::default(), &mut cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}

#[test]
fn missing_pin_beads_fail_native_source_coverage_before_any_box_can_supply_a_foundation() {
    let c = fixture(0.24);
    let paths: BTreeMap<_, _> = paths(false)
        .into_iter()
        .filter(|p| p.object_id == "model")
        .map(|p| (p.id.clone(), p))
        .collect();
    assert_eq!(
        d::DepositionPlan::new(&c.frozen, paths, vec![], &d::Limits::default())
            .unwrap_err()
            .code,
        "required_coverage_missing"
    );
}

#[test]
fn exact_feature_subspan_limits_usable_tip_instead_of_promoting_the_whole_pin_path() {
    let mut c = fixture(0.24);
    let mut request = c.frozen.request().declaration().clone();
    let feature = request
        .features
        .iter_mut()
        .find(|f| f.id == "pin-tip")
        .unwrap();
    let m::FeatureMapping::Direct {
        selector: m::Selector::Bounds { min_mm, max_mm },
        ..
    } = &mut feature.mapping
    else {
        panic!("bound selector")
    };
    min_mm[0] = 112.4;
    max_mm[0] = 112.8;
    c.frozen = m::freeze(&c.dir, request).unwrap();
    let mut ps = paths(false);
    let tip = ps.iter_mut().find(|p| p.id == "pin-35").unwrap();
    tip.memberships[0][0].end_fraction =
        (112.8 - tip.points[0].0[0]) / (tip.points[1].0[0] - tip.points[0].0[0]);
    let p = plan(&c, ps);
    let r = classify(&p);
    assert!(matches!(
        r.pins.last().unwrap().root,
        f::PinRoot::PriorPinDeposition { .. }
    ));
    rejected(&r, "insufficient_actual_tip_footprint");
    let mut swapped = p.clone();
    swapped
        .features
        .features
        .iter_mut()
        .find(|f| f.id == "pin-tip")
        .unwrap()
        .bounds
        .max
        .0[0] = 114.;
    swapped.sha256 = swapped.content_hash().unwrap();
    assert_eq!(
        f::classify(
            &swapped,
            &["bottom".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "source_binding_mismatch"
    );
}

#[test]
fn coarse_quantizer_cannot_create_a_bed_root_by_rounding_input_geometry_in_the_checker() {
    let c = fixture(0.24);
    let mut ps = paths(false);
    // .20 high bead at .201 is .001 above the plate. Source geometry still has
    // a bed-rooted solid, but this actual first bead does not touch the plane.
    let first = ps.iter_mut().find(|p| p.id == "pin-00").unwrap();
    first.stratum.top_z_mm = 0.201;
    for point in &mut first.points {
        point.0[2] = 0.201;
    }
    let p = plan(&c, ps);
    let accuracy = p::AccuracyPolicy {
        quantum_mm: 0.01,
        max_boundary_error_mm: 0.02,
        ..p::AccuracyPolicy::default()
    };
    assert_eq!(
        f::classify(
            &p,
            &["bottom".into()],
            &accuracy,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "unquantized_geometry"
    );
    let r = classify(&p);
    rejected(&r, "no_rooted_tip_at_declared_quantized_gap");
}

#[test]
fn unrooted_beads_are_not_classified_as_covered() {
    // The rehashed-success-class half of this test asserted f::verify's
    // reclassification, which I4a replaced by a recorded-hash check.
    let c = fixture(0.24);
    let p = plan(
        &c,
        paths(false)
            .into_iter()
            .filter(|p| p.id == "bottom" || p.id == "pin-35")
            .collect(),
    );
    let unrooted = classify(&p);
    rejected(&unrooted, "no_rooted_tip_at_declared_quantized_gap");
}

#[test]
fn plate_zero_inside_the_bound_q2_exclusion_is_not_a_bed_root() {
    let mut c = fixture(0.24);
    let mut request = c.frozen.request().declaration().clone();
    let mut shift = m::IDENTITY;
    shift[0][3] = -108.;
    shift[1][3] = -100.;
    request.finished_target.geometry.part_to_plate = shift;
    for o in &mut request.objects {
        o.geometry.part_to_plate = shift;
    }
    for f in &mut request.features {
        let m::FeatureMapping::Direct { geometry, .. } = &mut f.mapping else {
            panic!("direct source fixture")
        };
        geometry.part_to_plate = shift;
    }
    c.frozen = m::freeze(&c.dir, request).unwrap();
    let mut ps = paths(false);
    for path in &mut ps {
        for point in &mut path.points {
            point.0[0] -= 108.;
            point.0[1] -= 100.;
        }
    }
    let r = classify(&plan(&c, ps));
    assert_eq!(r.bed.excluded_xy_mm, vec![[[0., 0.], [11., 16.]]]);
    assert_eq!(
        r.bed.profile,
        c.frozen.request().declaration().machine.profile
    );
    assert!(r.pins.iter().all(|p|matches!(&p.root,f::PinRoot::Unsupported {code,..} if code=="pin_outside_bound_bed_domain")));
    rejected(&r, "no_rooted_tip_at_declared_quantized_gap");
}

#[test]
fn same_tick_actual_parallel_beads_supply_uniform_diameter_union_without_filling_a_hole() {
    let c = self_fixture();
    for (separation, eligible) in [(0.4, true), (0.40002, false)] {
        let p = plan(
            &c,
            vec![
                model_path("bed-a", 100.4, 103.6, 103., 0.2, 0.2, 0.4),
                model_path("bed-b", 100.4, 103.6, 103. + separation, 0.2, 0.2, 0.4),
                model_path(
                    "upper",
                    100.8,
                    103.2,
                    103. + separation / 2.,
                    0.36,
                    0.16,
                    0.4,
                ),
            ],
        );
        let r = self_classify(&p, &["upper"]);
        if eligible {
            let proof = self_overlap(&r, "upper");
            assert_eq!(
                proof.spans[0].method,
                f::WidthProofMethod::ConstantParallelStrip
            );
            assert_eq!(proof.spans[0].minimum_width_fraction, 1.);
            assert_eq!(proof.supporting_paths, vec!["bed-a", "bed-b"]);
            for prior in ["bed-a", "bed-b"] {
                assert!(
                    r.dependencies
                        .iter()
                        .any(|e| e.before == prior && e.after == "upper")
                );
            }
        } else {
            // Almost all vertical diameter length is supported, but the
            // horizontal diameter through the real gap has no support.
            assert!(
                matches!(&r.models[0].classification, f::FoundationClass::Unsupported { code, .. }
                if code == "insufficient_proved_local_width_overlap")
            );
            assert!(!r.dependencies.iter().any(|e| e.after == "upper"));
        }
        f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();
    }
}

fn pending_contact_case() -> (Case, Vec<d::NativePath>) {
    let mut c = fixture(0.24);
    let mut request = c.frozen.request().declaration().clone();
    // The explicit contact selector covers only the authored bottom, not the
    // model layers above it. This is bound intent, not a guessed role label.
    let feature = request
        .features
        .iter_mut()
        .find(|f| f.id == "contact-bottom")
        .unwrap();
    let m::FeatureMapping::Direct {
        selector: m::Selector::Bounds { max_mm, .. },
        ..
    } = &mut feature.mapping
    else {
        panic!("actual bound contact selector")
    };
    max_mm[2] = 6.25;
    c.frozen = m::freeze(&c.dir, request).unwrap();
    let mut ps = paths(false);
    for (id, z) in [("upper-1", 6.40), ("upper-2", 6.56)] {
        let mut upper = path(id, "model", 112.6, 113.4, 104., z, 0.16, 0.4);
        upper.memberships = vec![vec![]];
        ps.push(upper);
    }
    (c, ps)
}

#[test]
fn broad_contact_region_requires_real_previous_model_deposition_above_the_tip() {
    let c = fixture(0.24);
    // This source region intentionally reaches 6.8 mm. Both upper paths are
    // complete members even though only bottom has the declared 0.24 mm gap.
    let mut ps = paths(false);
    for (id, z) in [("upper-1", 6.40), ("upper-2", 6.56)] {
        ps.push(path(id, "model", 112.6, 113.4, 104., z, 0.16, 0.4));
    }
    let p = plan(&c, ps.clone());
    let r = self_classify(&p, &["bottom", "upper-1", "upper-2"]);
    assert_eq!(r.contact_foundations.len(), 3);
    for (id, gap) in [("upper-1", 0.44), ("upper-2", 0.60)] {
        let direct = r
            .contact_foundations
            .iter()
            .find(|w| w.path_id == id)
            .unwrap();
        assert!(matches!(&direct.classification,
            f::FoundationClass::Unsupported {code,..}
                if code == "no_rooted_tip_at_declared_quantized_gap"));
        assert!(
            direct
                .candidate_contacts
                .iter()
                .any(|c| c.quantized_gap_mm == gap)
        );
        let selected = r.models.iter().find(|w| w.path_id == id).unwrap();
        assert!(matches!(&selected.classification,
            f::FoundationClass::PriorFoundationPendingContactProcess {overlap,contact_paths}
                if overlap.proved && contact_paths == &vec!["bottom".to_string()]));
    }
    for (before, after) in [
        ("pin-35", "bottom"),
        ("bottom", "upper-1"),
        ("upper-1", "upper-2"),
    ] {
        assert!(
            r.dependencies
                .iter()
                .any(|e| e.before == before && e.after == after)
        );
    }
    f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();

    for defect in ["missing-seed", "disconnected-upper", "insufficient-overlap"] {
        let mut bad = ps.clone();
        if defect == "missing-seed" {
            bad.retain(|p| p.id != "bottom");
        } else {
            for point in &mut bad.iter_mut().find(|p| p.id == "upper-1").unwrap().points {
                point.0[1] += if defect == "insufficient-overlap" {
                    0.3
                } else {
                    0.5
                };
            }
        }
        let bad_plan = plan(&c, bad);
        let bad_report = self_classify(&bad_plan, &["upper-1", "upper-2"]);
        assert!(
            bad_report
                .models
                .iter()
                .all(|w| matches!(&w.classification, f::FoundationClass::Unsupported { .. })),
            "{defect}: no label-only contact descendant: {:?}",
            bad_report.models
        );
        assert!(!bad_report.dependencies.iter().any(|e| e.after == "upper-2"));
        if defect == "insufficient-overlap" {
            assert!(matches!(
                &bad_report.model_roots.iter().find(|w| w.path_id == "upper-1").unwrap().root,
                f::ModelRoot::Unsupported {code, overlap: Some(proof)}
                    if code == "insufficient_proved_local_width_overlap" && !proof.proved
            ));
        }
        f::verify(&bad_report, &bad_plan, &d::Limits::default(), &mut budget()).unwrap();
    }
}

#[test]
fn rooted_model_material_inside_declared_air_gap_never_becomes_contact_ancestry() {
    let mut c = fixture(0.24);
    let mut request = c.frozen.request().declaration().clone();
    let feature = request
        .features
        .iter_mut()
        .find(|f| f.id == "contact-bottom")
        .unwrap();
    let m::FeatureMapping::Direct {
        selector: m::Selector::Bounds { min_mm, max_mm },
        ..
    } = &mut feature.mapping
    else {
        panic!("bound contact region")
    };
    // The actual contact path remains fully in the source region. A separate
    // model column at Y 104.15 is outside it, yet its 0.4-mm bead capsule
    // intersects the contact bead at Y 104.00.
    min_mm[1] = 103.98;
    max_mm[1] = 104.02;
    c.frozen = m::freeze(&c.dir, request).unwrap();
    let mut ps = paths(false);
    for i in 0..=36 {
        let z = (20 + 16 * i) as f64 / 100.;
        let mut root = path(
            &format!("root-{i:02}"),
            "model",
            112.6,
            113.4,
            104.15,
            z,
            if i == 0 { 0.2 } else { 0.16 },
            0.4,
        );
        root.memberships = vec![vec![]];
        ps.push(root);
    }
    let mut intruder = path("root-37", "model", 112.6, 113.4, 104.15, 6.04, 0.08, 0.4);
    intruder.memberships = vec![vec![]];
    ps.push(intruder);
    let mut next = path("root-38", "model", 112.6, 113.4, 104.15, 6.24, 0.2, 0.4);
    next.memberships = vec![vec![]];
    ps.push(next);
    ps.push(path("upper", "model", 112.6, 113.4, 104., 6.40, 0.16, 0.4));
    let p = plan(&c, ps);
    let r = self_classify(&p, &["bottom", "upper"]);
    assert!(matches!(
        &r.model_roots.iter().find(|w| w.path_id == "root-37").unwrap().root,
        f::ModelRoot::PriorModelDeposition {overlap} if overlap.proved
    ));
    assert!(matches!(
        &r.model_roots.iter().find(|w| w.path_id == "root-38").unwrap().root,
        f::ModelRoot::PriorModelDeposition {overlap} if overlap.proved
    ));
    let bottom = r.models.iter().find(|w| w.path_id == "bottom").unwrap();
    assert!(matches!(&bottom.classification,
        f::FoundationClass::Unsupported {code, ..}
            if code == "prior_material_in_declared_contact_gap"));
    let obstruction = bottom.gap_obstruction.as_ref().unwrap();
    assert_eq!(obstruction.obstructing_object, "model");
    assert!(obstruction.obstructing_top_z_mm > 5.8);
    assert!(obstruction.obstructing_bead_bottom_z_mm < 6.04);
    assert!(matches!(
        &r.model_roots.iter().find(|w| w.path_id == "bottom").unwrap().root,
        f::ModelRoot::Unsupported {code, ..} if code == "declared_contact_foundation_unresolved"
    ));
    assert!(matches!(
        &r.models
            .iter()
            .find(|w| w.path_id == "upper")
            .unwrap()
            .classification,
        f::FoundationClass::Unsupported { .. }
    ));
    assert!(
        !r.dependencies
            .iter()
            .any(|e| e.before == "root-37" && e.after == "bottom")
    );
    assert!(
        !r.dependencies
            .iter()
            .any(|e| e.before == "bottom" && e.after == "upper")
    );
    assert!(
        !r.dependencies
            .iter()
            .any(|e| e.before == "root-38" && e.after == "upper")
    );
    f::verify(&r, &p, &d::Limits::default(), &mut budget()).unwrap();
}

#[test]
fn every_present_declared_pin_contact_needs_its_own_verified_seed() {
    let mut c = fixture(0.24);
    let mut request = c.frozen.request().declaration().clone();
    let mut second = request
        .features
        .iter()
        .find(|f| f.id == "contact-bottom")
        .unwrap()
        .clone();
    second.id = "contact-side".into();
    request.features.push(second);
    request
        .objects
        .iter_mut()
        .find(|o| o.id == "designed_pins")
        .unwrap()
        .pin_contacts
        .push(m::PinContact {
            model_feature: "contact-side".into(),
            pin_feature: "pin-tip".into(),
            gap_mm: 0.32,
            removal_stage: m::AcceptanceStage::AfterRemoval,
        });
    c.frozen = m::freeze(&c.dir, request).unwrap();
    let mut ps = paths(false);
    ps.iter_mut()
        .find(|p| p.id == "bottom")
        .unwrap()
        .memberships[0]
        .push(member("contact-side"));
    let p = plan(&c, ps);
    assert_eq!(
        f::classify(
            &p,
            &["bottom".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "declared_contact_unrealized"
    );
}

#[test]
fn unselected_verified_contact_foundation_retains_pending_ancestry_and_required_order() {
    let (c, ps) = pending_contact_case();
    let p = plan(&c, ps);
    let before = serde_json::to_vec(&p).unwrap();
    let r = self_classify(&p, &["upper-2"]);
    assert_eq!(r.models.len(), 1);
    assert_eq!(r.models[0].path_id, "upper-2");
    assert_eq!(r.contact_foundations.len(), 1);
    let contact = &r.contact_foundations[0];
    assert_eq!(contact.path_id, "bottom");
    let f::FoundationClass::ContactFoundedPendingProcess { coverage, contacts } =
        &contact.classification
    else {
        panic!("actual full footprint and release-gap contact required")
    };
    assert_eq!(coverage.status, f::CoverageStatus::Covered);
    assert_eq!(coverage.supporting_paths, vec!["pin-35"]);
    assert_eq!(contacts[0].quantized_gap_mm, 0.24);
    assert!(contact.gap_obstruction.is_none());
    let f::FoundationClass::PriorFoundationPendingContactProcess {
        overlap,
        contact_paths,
    } = &r.models[0].classification
    else {
        panic!("actual ancestry must stay pending its contact process")
    };
    assert!(overlap.proved);
    assert_eq!(overlap.supporting_paths, vec!["upper-1"]);
    assert_eq!(contact_paths, &vec!["bottom".to_string()]);
    for (id, prior) in [
        ("bottom", None),
        ("upper-1", Some("bottom")),
        ("upper-2", Some("upper-1")),
    ] {
        let root = &r.model_roots.iter().find(|m| m.path_id == id).unwrap().root;
        let f::ModelRoot::PendingContactProcess {
            contact_paths,
            overlap,
        } = root
        else {
            panic!("no premature bed/process promotion")
        };
        assert_eq!(contact_paths, &vec!["bottom".to_string()]);
        assert_eq!(
            overlap.as_ref().map(|o| o.supporting_paths[0].as_str()),
            prior
        );
    }
    for (before, after) in [
        ("pin-35", "bottom"),
        ("bottom", "upper-1"),
        ("upper-1", "upper-2"),
    ] {
        assert!(
            r.dependencies
                .iter()
                .any(|e| e.before == before && e.after == after)
        );
    }
    assert!(
        r.dependencies
            .iter()
            .filter(|e| e.after.starts_with("upper-"))
            .all(|e| e.reason == "actual model local-width support; contact process pending")
    );
    assert_eq!(serde_json::to_vec(&p).unwrap(), before);
    assert_eq!(
        r.desired_volume_mm3,
        p.paths.values().map(|p| p.desired_volume_mm3).sum::<f64>()
    );
    let reopened: f::FoundationReport =
        serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
    f::verify(&reopened, &p, &d::Limits::default(), &mut budget()).unwrap();
    let ordered = d::DepositionPlan::new(
        &c.frozen,
        p.paths.clone(),
        r.dependencies.clone(),
        &d::Limits::default(),
    )
    .unwrap();
    let wrong_order: Vec<_> = ordered.paths.keys().cloned().collect();
    assert_eq!(
        d::ScheduledPlan::from_native(&ordered, &wrong_order, &d::Limits::default())
            .unwrap_err()
            .code,
        "dependency_order"
    );
    // Explicit topological order, independent of lexically sorted path IDs.
    let order: Vec<_> = (0..=35)
        .map(|i| format!("pin-{i:02}"))
        .chain(["bottom".into(), "upper-1".into(), "upper-2".into()])
        .collect();
    d::ScheduledPlan::from_native(&ordered, &order, &d::Limits::default()).unwrap();
}

#[test]
fn unresolved_contact_or_disconnected_upper_beads_never_seed_pending_success() {
    for defect in ["gap", "root", "width", "vertical"] {
        let (c, mut ps) = pending_contact_case();
        match defect {
            "gap" => ps.push(path(
                "pin-36",
                "designed_pins",
                112.4,
                113.6,
                104.,
                5.96,
                0.16,
                0.8,
            )),
            "root" => ps.retain(|p| p.id != "pin-00"),
            "width" => {
                let upper = ps.iter_mut().find(|p| p.id == "upper-1").unwrap();
                for point in &mut upper.points {
                    point.0[1] += 0.5;
                }
            }
            "vertical" => {
                let upper = ps.iter_mut().find(|p| p.id == "upper-1").unwrap();
                upper.stratum.top_z_mm = 6.41;
                for point in &mut upper.points {
                    point.0[2] = 6.41;
                }
            }
            _ => unreachable!(),
        }
        let p = plan(&c, ps);
        let r = self_classify(&p, &["upper-1", "upper-2"]);
        for model in &r.models {
            assert!(
                matches!(model.classification, f::FoundationClass::Unsupported { .. }),
                "{defect}: {model:?}"
            );
            assert!(
                !r.dependencies.iter().any(|e| e.after == model.path_id),
                "{defect}: fabricated prerequisite"
            );
        }
        if defect == "gap" {
            let foundation = &r.contact_foundations[0];
            assert!(
                matches!(&foundation.classification, f::FoundationClass::Unsupported { code, .. } if code == "prior_material_in_declared_contact_gap")
            );
            assert_eq!(
                foundation
                    .gap_obstruction
                    .as_ref()
                    .unwrap()
                    .obstructing_path,
                "pin-36"
            );
        } else if defect == "root" {
            assert!(
                matches!(&r.contact_foundations[0].classification, f::FoundationClass::Unsupported { code, .. } if code == "no_rooted_tip_at_declared_quantized_gap")
            );
        } else {
            assert!(matches!(
                &r.contact_foundations[0].classification,
                f::FoundationClass::ContactFoundedPendingProcess { .. }
            ));
        }
    }
}

#[test]
fn pending_contact_ancestry_rejects_reverse_order() {
    let (c, ps) = pending_contact_case();
    let p = plan(&c, ps);
    let r = self_classify(&p, &["upper-2"]);
    assert!(matches!(
        &r.models[0].classification,
        f::FoundationClass::PriorFoundationPendingContactProcess { .. }
    ));
    let reversed = d::DepositionPlan::new(
        &c.frozen,
        p.paths.clone(),
        vec![d::Dependency {
            before: "upper-2".into(),
            after: "bottom".into(),
            reason: "planted reverse pending-contact order".into(),
        }],
        &d::Limits::default(),
    )
    .unwrap();
    assert_eq!(
        f::classify(
            &reversed,
            &["upper-2".into()],
            &p::AccuracyPolicy::default(),
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "foundation_dependency_cycle"
    );
}

#[test]
fn actual_generated_pin_wall_body_proves_tangent_contact_and_refuses_removed_tip_span() {
    let mut c = fixture(0.24);
    let mut request = c.frozen.request().declaration().clone();
    // This new complete-source case declares the actual captured-profile
    // extent: .20 + 49*.16 = 8.04. Existing cases/resources/source remain intact.
    request.slabs.count = 50;
    c.frozen = m::freeze(&c.dir, request).unwrap();
    let before = serde_json::to_vec(&c.frozen).unwrap();
    let source_bytes = c
        .frozen
        .candidate()
        .objects()
        .iter()
        .map(|o| {
            (
                o.geometry.artifact.path.clone(),
                fs::read(&o.geometry.artifact.path).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let accuracy = p::AccuracyPolicy::default();
    let limits = d::Limits::default();
    let mut b = p::WorkBudget::new(&c.frozen.request().declaration().resources).unwrap();
    let sections = p::section_plan(&c.frozen, &accuracy, &mut b).unwrap();
    let (_, features) = d::manufacturing_bindings(&c.frozen, &limits).unwrap();
    let policy = walls::WallPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        count: 1,
        spacing_mm: 0.42,
        order: walls::WallOrder::OuterFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: accuracy.clone(),
    };
    let mut actual_pins = Vec::new();
    for section in sections
        .objects
        .iter()
        .flatten()
        .filter(|s| s.object.role == m::ObjectRole::SacrificialPin)
    {
        let wall = walls::generate_layer_walls(section, &features, &policy, &mut b).unwrap();
        assert_eq!(wall.source_sha256, section.object.geometry.artifact.sha256);
        actual_pins.extend(wall.paths.into_values());
    }
    assert_eq!(actual_pins.len(), 36);
    let tip_id = actual_pins
        .iter()
        .find(|p| p.stratum.top_z_mm == 5.8)
        .unwrap()
        .id
        .clone();
    assert!(
        actual_pins
            .iter()
            .all(|p| p.role == d::ExtrusionRole::Support)
    );
    // Explicit nominal model path; both of its round caps lie inside the
    // actual longer wall body. No mesh or selector grants it foundation.
    let mut bottom = path("bottom", "model", 112.2, 112.2, 103., 6.24, 0.2, 0.4);
    bottom.points[1].0[1] = 105.;
    bottom.desired_volume_mm3 = 2. * d::bead_area(&bottom.bead).unwrap();
    bottom.stratum.height_mm = 0.16;
    let mut all = actual_pins.clone();
    all.push(bottom.clone());
    let intent = plan(&c, all);
    let intent_bytes = serde_json::to_vec(&intent).unwrap();
    let report = f::classify(&intent, &["bottom".into()], &accuracy, &limits, &mut b).unwrap();
    let (covered, contacts) = positive(&report);
    assert_eq!(covered.status, f::CoverageStatus::Covered);
    assert_eq!(covered.supporting_paths, vec![tip_id.clone()]);
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].quantized_gap_mm, 0.24);
    assert!(
        report
            .pins
            .iter()
            .all(|p| !matches!(p.root, f::PinRoot::Unsupported { .. }))
    );
    f::verify(&report, &intent, &limits, &mut b).unwrap();
    assert_eq!(serde_json::to_vec(&intent).unwrap(), intent_bytes);

    // Remove precisely the supporting left span from the real tip wall. The
    // three remaining real spans still satisfy unchanged positive tip coverage.
    let tip = actual_pins.iter_mut().find(|p| p.id == tip_id).unwrap();
    assert_eq!(tip.points.first(), tip.points.last());
    let left = tip
        .points
        .windows(2)
        .position(|pair| pair[0].0[0] == 112.21 && pair[1].0[0] == 112.21)
        .unwrap();
    let vertices = tip.points[..tip.points.len() - 1].to_vec();
    let old_memberships = tip.memberships.clone();
    let n = vertices.len();
    tip.points = (1..=n).map(|step| vertices[(left + step) % n]).collect();
    tip.memberships = (1..n)
        .map(|step| old_memberships[(left + step) % n].clone())
        .collect();
    tip.desired_volume_mm3 = tip
        .points
        .windows(2)
        .map(|pair| (pair[1].0[0] - pair[0].0[0]).hypot(pair[1].0[1] - pair[0].0[1]))
        .sum::<f64>()
        * d::bead_area(&tip.bead).unwrap();
    actual_pins.push(bottom);
    let missing = plan(&c, actual_pins);
    let refused = f::classify(&missing, &["bottom".into()], &accuracy, &limits, &mut b).unwrap();
    rejected(&refused, "insufficient_actual_tip_footprint");
    assert_eq!(serde_json::to_vec(&c.frozen).unwrap(), before);
    for (path, bytes) in source_bytes {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}
