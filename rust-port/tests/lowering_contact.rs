//! Software-only contact process and independently reopened command checks.
//! The retained mesh supplies source identity; analytic beads are not measured material.
//! Selected rows are real FS04/FS05/FS06 products; pin lanes are explicitly
//! constructed nominal beads. No firmware, source-shape or physical qualification.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, fill, lowering as l, manufacturing as m, native_foundation as f,
    planar as p, walls,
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
    // Retained 8.04 mm source: .20 first + 49 * .16 regular layers.
    // The copied 2 mm example's count=10 is not this source's schedule.
    r.slabs.count = 50;
    // Same 512 MiB envelope as the foundation tests; source-read verification
    // reserves actual worst-case documents before geometric re-derivation.
    r.resources.memory_bytes = 512 * 1024 * 1024;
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
fn plan(c: &Case, paths: Vec<d::NativePath>) -> d::DepositionPlan {
    d::DepositionPlan::new(
        &c.frozen,
        paths.into_iter().map(|p| (p.id.clone(), p)).collect(),
        vec![],
        &d::Limits::default(),
    )
    .unwrap()
}

fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}

fn length(a: d::PointMm, b: d::PointMm) -> f64 {
    (0..3)
        .map(|i| (a.0[i] - b.0[i]).powi(2))
        .sum::<f64>()
        .sqrt()
}
fn ordinary(long: bool) -> d::NativePath {
    let mut p = path("ordinary", "model", 108.5, 121.5, 100.5, 6.28, 0.16, 0.42);
    p.memberships = vec![vec![]];
    if long {
        p.points.clear();
        for row in 0..13 {
            let y = 100.5 + f64::from(row) * 0.1;
            let (a, b) = if row % 2 == 0 {
                (108.5, 121.5)
            } else {
                (121.5, 108.5)
            };
            p.points.push(d::PointMm([a, y, 6.28]));
            p.points.push(d::PointMm([b, y, 6.28]));
        }
        p.memberships = vec![vec![]; p.points.len() - 1];
    }
    p.desired_volume_mm3 = p.points.windows(2).map(|v| length(v[0], v[1])).sum::<f64>()
        * d::bead_area(&p.bead).unwrap();
    p
}
fn recipe(extra_y_ticks: i64) -> l::FillGeneration {
    let a = p::AccuracyPolicy::default();
    let q = p::Quantizer::new(&a).unwrap();
    let target = p::PolygonSet::from_rings(
        vec![p::Ring {
            points: [
                [112.25, 103.],
                [113.75, 103.],
                [113.75, 105. + q.mm(extra_y_ticks)],
                [112.25, 105. + q.mm(extra_y_ticks)],
            ]
            .map(|v| q.point(v).unwrap())
            .into(),
        }],
        &a,
        &mut budget(),
    )
    .unwrap();
    let wall = walls::WallPolicy {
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
        accuracy: a.clone(),
    };
    let policy = fill::FillPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        arc_tolerance_mm: 0.001,
        wall_overlap_mm: 0.07,
        phase_mm: 0.07,
        overlap_check_step_mm: 0.01,
        axis: fill::Axis::X,
        tool: 0,
        accuracy: a,
    };
    l::FillGeneration::new(
        "model".into(),
        38,
        target,
        l::ContactFillKind::Bottom,
        &wall,
        &policy,
    )
    .unwrap()
}
fn generated(c: &Case, extra_y_ticks: i64) -> (fill::FillResult, l::FillProvenance) {
    let (result, proof) =
        l::generate_contact_fill(&c.frozen, &recipe(extra_y_ticks), &d::Limits::default()).unwrap();
    // This selected interior target has no existing wall at its boundary.
    // Keep its corner/boundary residual explicit; this test qualifies selected
    // generated rows only, not an invented complete-object fill.
    assert!(!result.complete_nominal_solid);
    assert!(!result.unfilled.regions.is_empty());
    assert_eq!(result.boundary_path_count, 1);
    assert!(result.paths.iter().any(|p| p.points.len() == 2));
    assert!(result.solid_cells.is_some());
    (result, proof)
}
fn pins(lanes: &[(f64, f64, f64, f64)]) -> Vec<d::NativePath> {
    let mut ps = Vec::new();
    for i in 0..=35 {
        let z = (20 + 16 * i) as f64 / 100.;
        for (j, &(x0, x1, y, width)) in lanes.iter().enumerate() {
            ps.push(path(
                &format!("pin-{i:02}-{j}"),
                "designed_pins",
                x0,
                x1,
                y,
                z,
                if i == 0 { 0.2 } else { 0.16 },
                width,
            ));
        }
    }
    ps
}
struct TestPlan {
    case: Case,
    s: d::ScheduledPlan,
    r: f::FoundationReport,
    proof: l::FillProvenance,
    selected: Vec<String>,
}
fn assemble(
    case: Case,
    proof: l::FillProvenance,
    rows: Vec<d::NativePath>,
    mut ps: Vec<d::NativePath>,
    ordinary: Option<d::NativePath>,
) -> TestPlan {
    let selected = rows.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    ps.extend(rows);
    if let Some(p) = ordinary {
        ps.push(p);
    }
    let order = ps.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let intent = plan(&case, ps);
    // Exact same source resource limits as the resolver; no inflated input budget.
    let mut b = p::WorkBudget::new(&case.frozen.request().declaration().resources).unwrap();
    let r = f::classify(
        &intent,
        &selected,
        &p::AccuracyPolicy::default(),
        &d::Limits::default(),
        &mut b,
    )
    .unwrap();
    assert_eq!(r.models.len(), selected.len());
    for model in &r.models {
        assert!(
            matches!(&model.classification,f::FoundationClass::ContactFoundedPendingProcess{coverage,..} if coverage.status==f::CoverageStatus::Covered),
            "{:?}",
            model
        );
    }
    let s = d::ScheduledPlan::from_native(&intent, &order, &d::Limits::default()).unwrap();
    TestPlan {
        case,
        s,
        r,
        proof,
        selected,
    }
}
fn setup(long: bool) -> TestPlan {
    // The actual profile slab is 6.12..6.28, over the actual 5.80 pin top:
    // this native nominal gap is .32; the retained donor's separate .24 is not copied.
    let c = fixture(0.32);
    let (result, proof) = generated(&c, 0);
    let rows = result
        .paths
        .into_iter()
        .filter(|p| p.points.len() == 2)
        .collect::<Vec<_>>();
    let lanes = rows
        .iter()
        .map(|p| (112.4, 113.6, p.points[0].0[1], 0.8))
        .collect::<Vec<_>>();
    let ps = pins(&lanes);
    assemble(c, proof, rows, ps, Some(ordinary(long)))
}
impl TestPlan {
    fn options(&self, cooling: l::CoolingMode) -> l::ProcessOptions {
        let machine = machine();
        l::ProcessOptions {
            operating_policy: Some(
                l::resolve_operating_policy(&self.case.frozen, &machine, &d::Limits::default())
                    .unwrap(),
            ),
            contact_process: Some(
                l::resolve_contact_process(
                    &self.s,
                    &self.r,
                    &self.selected,
                    std::slice::from_ref(&self.proof),
                    &machine,
                    &d::Limits::default(),
                )
                .unwrap(),
            ),
            cooling_mode: cooling,
            ..l::ProcessOptions::default()
        }
    }
    fn execute(&self, cooling: l::CoolingMode) -> l::ExecutionPlan {
        l::prepare(
            &self.s,
            &machine(),
            &self.options(cooling),
            &d::Limits::default(),
        )
        .unwrap()
    }
    fn selected_command<'a>(&self, o: &'a l::LoweredOutput) -> &'a l::CommandSpan {
        o.sidecar
            .commands
            .iter()
            .find(|c| {
                c.origin.phase == l::Phase::Deposition
                    && c.origin
                        .native_path
                        .as_ref()
                        .is_some_and(|id| self.selected.contains(id))
            })
            .unwrap()
    }
}
fn rewrite(output: &mut l::LoweredOutput, line: usize, text: String) {
    let mut lines = output.gcode.lines().map(str::to_string).collect::<Vec<_>>();
    lines[line - 1] = text;
    output.gcode = lines.join("\n") + "\n";
    output.sidecar.gcode_sha256 = evidence::digest_bytes(output.gcode.as_bytes());
    output.sidecar.sha256 = output.sidecar.content_hash().unwrap();
}
fn numeric_word(raw: &str, key: char, value: f64) -> String {
    raw.split_whitespace()
        .map(|w| {
            if w.starts_with(key) {
                format!("{key}{value:.9}")
            } else {
                w.into()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
fn audited(e: &l::ExecutionPlan, o: &l::LoweredOutput) -> l::AuditReport {
    l::audit(e, o.gcode.as_bytes(), &o.sidecar, &d::Limits::default()).unwrap()
}
#[test]
fn selected_contact_preserves_geometry_gap_and_shared_material_conversion_after_reopen() {
    let t = setup(false);
    let before = serde_json::to_vec(&t.s).unwrap();
    let e = t.execute(l::CoolingMode::Unchanged);
    assert_eq!(before, serde_json::to_vec(&t.s).unwrap());
    let b = e.options.contact_process.as_ref().unwrap();
    assert_eq!(b.foundation, t.r);
    assert_eq!(
        e.material_process.as_ref().unwrap().filament_flow_ratio,
        0.98
    );
    assert_eq!(b.schedule_sha256, t.s.sha256);
    assert_eq!(b.fill_provenance, vec![t.proof.clone()]);
    let mut selected = 0;
    let mut normal = 0;
    for (event, origin) in e
        .events
        .iter()
        .zip(&e.origins)
        .filter(|(_, o)| o.phase == l::Phase::Deposition)
    {
        assert!(
            (event.volumes.commanded_mm3.unwrap() - event.volumes.desired_mm3.unwrap() * 0.98)
                .abs()
                < 1e-12
        );
        assert_eq!(event.volumes.simulated_delivered_mm3, None);
        if t.selected.contains(origin.native_path.as_ref().unwrap()) {
            selected += 1;
            assert_eq!(event.feed_mm_s, Some(50.));
            assert_eq!(
                event.profile.extrusion_height.as_ref().unwrap().value_mm,
                0.16
            );
            assert_eq!(event.spans[0].end.0[2], 6.28);
        } else {
            normal += 1;
            assert_eq!(event.feed_mm_s, Some(30.));
        }
    }
    assert_eq!(selected, t.selected.len());
    assert_eq!(normal, 36 * t.selected.len() + 1);
    for model in &t.r.models {
        let f::FoundationClass::ContactFoundedPendingProcess { contacts, .. } =
            &model.classification
        else {
            panic!("contact")
        };
        assert!(contacts.iter().all(|c| c.quantized_gap_mm == 0.32));
    }
    let o = l::emit(&e, &d::Limits::default()).unwrap();
    let file = t.case.dir.join("execution.json");
    fs::write(&file, serde_json::to_vec(&e).unwrap()).unwrap();
    fs::write(t.case.dir.join("native.gcode"), &o.gcode).unwrap();
    fs::write(
        t.case.dir.join("subspans.json"),
        serde_json::to_vec(&o.sidecar).unwrap(),
    )
    .unwrap();
    let reopened = l::ExecutionPlan::read(&file, &d::Limits::default()).unwrap();
    let sidecar =
        serde_json::from_slice(&fs::read(t.case.dir.join("subspans.json")).unwrap()).unwrap();
    let audit = l::audit(
        &reopened,
        &fs::read(t.case.dir.join("native.gcode")).unwrap(),
        &sidecar,
        &d::Limits::default(),
    )
    .unwrap();
    // Real selected contact geometry retains the full use-time audit. The
    // opaque capability must not skip rounded foundation/source revalidation.
    let direct = threedp_rs::sim_engine::direct::DirectOptions::default();
    let proof = l::audit_output(&reopened, &o, &direct.limits).unwrap();
    assert_eq!(
        serde_json::to_vec(proof.report()).unwrap(),
        serde_json::to_vec(&audit).unwrap()
    );
    let (prepared, route) =
        threedp_rs::sim_engine::direct::prepare_emitted_audited(proof, &direct).unwrap();
    assert_eq!(route, l::AuditReuseDisposition::ColdAudit);
    let cold = threedp_rs::sim_engine::direct::prepare_emitted(&reopened, &o, &direct).unwrap();
    assert_eq!(prepared.sha256(), cold.sha256());
    assert_eq!(
        serde_json::to_vec(prepared.moves()).unwrap(),
        serde_json::to_vec(cold.moves()).unwrap()
    );
    drop((prepared, cold));
    assert!(audit.nominal_geometry_verified);
    assert!(!audit.complete);
    assert!((audit.deposited_command_mm3 - 0.98 * audit.desired_mm3).abs() < 1e-7);
    assert_eq!(
        t.selected_command(&o).process.as_ref().unwrap().kind,
        l::NativeProcessKind::ContactBottomFill
    );
    let normal = o
        .sidecar
        .commands
        .iter()
        .find(|c| {
            c.origin.phase == l::Phase::Deposition
                && c.origin.native_path.as_deref() == Some("ordinary")
        })
        .unwrap();
    assert_eq!(
        normal.process.as_ref().unwrap().kind,
        l::NativeProcessKind::Ordinary
    );
    let last = audit.native_process["operating_conformance"]["fan_groups"]["groups"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(last["fans"]["0"], 1.);
    assert_eq!(last["fans"]["2"], 1.);
    let emitted = &audit.native_process["emitted_contact_foundation"];
    assert_eq!(
        emitted["foundation"]["models"].as_array().unwrap().len(),
        t.selected.len()
    );
    assert!(
        emitted["maximum_formatter_axis_displacement_mm"]
            .as_f64()
            .unwrap()
            <= 0.5001e-6
    );
}
#[test]
fn mixed_layer_sums_fixed_contact_and_adjustable_ordinary_time_and_restores_normal_policy() {
    let t = setup(true);
    let e = t.execute(l::CoolingMode::ProfileSlowdown);
    let o = l::emit(&e, &d::Limits::default()).unwrap();
    let a = audited(&e, &o);
    let last = a.native_process["operating_conformance"]["cooling"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let fixed = last["fixed_contact_time_s"].as_f64().unwrap();
    let adjusted = last["adjustable_ordinary_time_s"].as_f64().unwrap();
    let mut fixed_length = 0.;
    let mut normal_length = 0.;
    let mut feeds = Vec::new();
    let mut previous_xyz = None;
    let mut native_fixed_length = 0.;
    for c in &o.sidecar.commands {
        let raw = o.gcode.lines().nth(c.line - 1).unwrap();
        // Native linear moves carry absolute XYZ. Reopen their actual decimal
        // endpoints, including the incoming travel, rather than using the
        // sidecar's unrounded intent geometry as an emitted-time witness.
        let axis = |key: char| {
            raw.split_whitespace()
                .find_map(|word| word.strip_prefix(key))
                .map(|word| word.parse::<f64>().unwrap())
        };
        let parsed = if raw.starts_with("G1 ") {
            axis('X')
                .zip(axis('Y'))
                .zip(axis('Z'))
                .map(|((x, y), z)| d::PointMm([x, y, z]))
        } else {
            None
        };
        let start = previous_xyz;
        if let Some(end) = parsed {
            previous_xyz = Some(end);
        }
        if c.origin.phase != l::Phase::Deposition {
            continue;
        }
        let emitted_length = length(
            start.expect("incoming absolute XYZ move"),
            parsed.expect("deposition has explicit absolute XYZ"),
        );
        let feed = raw
            .split_whitespace()
            .find_map(|w| w.strip_prefix('F'))
            .unwrap()
            .parse::<f64>()
            .unwrap()
            / 60.;
        if t.selected.contains(c.origin.native_path.as_ref().unwrap()) {
            assert_eq!(feed, 50.);
            fixed_length += emitted_length;
            native_fixed_length += length(c.event.spans[0].start, c.event.spans[0].end);
        }
        if c.origin.native_path.as_deref() == Some("ordinary") {
            assert!(feed > 20. && feed < 30.);
            feeds.push(feed);
            normal_length += emitted_length;
        }
    }
    assert!(
        (native_fixed_length - fixed_length).abs() > 1e-12,
        "This generated-fill witness must exercise actual endpoint formatting"
    );
    assert!(
        (fixed - fixed_length / 50.).abs() < 1e-12,
        "reported fixed time {fixed}, reopened length {fixed_length}, native length {native_fixed_length}"
    );
    assert!(fixed + adjusted >= 8. - 1e-10 && fixed + adjusted < 8. + 1e-7);
    assert_eq!(feeds.len(), 25);
    assert!(feeds.iter().all(|f| *f == feeds[0]));
    assert!(((fixed_length + normal_length) / feeds[0] - (fixed + adjusted)).abs() > 0.01);
}
#[test]
fn unattainable_mixed_cooling_keeps_contact_fixed_and_reports_ordinary_floor() {
    let t = setup(false);
    let e = t.execute(l::CoolingMode::ProfileSlowdown);
    let o = l::emit(&e, &d::Limits::default()).unwrap();
    let a = audited(&e, &o);
    let last = a.native_process["operating_conformance"]["cooling"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(last["state"], "unresolved_at_speed_floor");
    assert!(last["deposition_time_lower_bound_s"].as_f64().unwrap() < 8.);
    assert!(
        e.unresolved
            .iter()
            .any(|s| s.starts_with("operating_policy/cooling_time:"))
    );
    for (event, origin) in e
        .events
        .iter()
        .zip(&e.origins)
        .filter(|(_, o)| o.phase == l::Phase::Deposition)
    {
        if t.selected.contains(origin.native_path.as_ref().unwrap()) {
            assert_eq!(event.feed_mm_s, Some(50.));
        } else {
            assert_eq!(event.feed_mm_s, Some(20.));
        }
    }
}
#[test]
fn rehashed_command_mutations_cannot_change_material_feed_fans_or_process_attribution() {
    let t = setup(false);
    let e = t.execute(l::CoolingMode::Unchanged);
    let o = l::emit(&e, &d::Limits::default()).unwrap();
    let c = t.selected_command(&o);
    let raw = o.gcode.lines().nth(c.line - 1).unwrap();
    for changed in [
        numeric_word(raw, 'F', 1500.),
        numeric_word(raw, 'F', 1200.),
        numeric_word(
            raw,
            'E',
            c.event.volumes.desired_mm3.unwrap() / machine().filament_area_mm2(),
        ),
        numeric_word(
            raw,
            'E',
            c.event.volumes.commanded_mm3.unwrap() * 0.98 / machine().filament_area_mm2(),
        ),
    ] {
        let mut bad = o.clone();
        rewrite(&mut bad, c.line, changed);
        assert!(
            l::audit(
                &e,
                bad.gcode.as_bytes(),
                &bad.sidecar,
                &d::Limits::default()
            )
            .is_err()
        );
    }
    let (meta_index, old) = o
        .gcode
        .lines()
        .take(c.line - 1)
        .enumerate()
        .filter(|(_, line)| line.starts_with("; FSLICER_META "))
        .last()
        .unwrap();
    let meta_line = meta_index + 1;
    let mut meta: Value =
        serde_json::from_str(old.strip_prefix("; FSLICER_META ").unwrap()).unwrap();
    assert_eq!(meta["id"], c.event.id);
    meta["process"]["kind"] = json!("ordinary");
    let mut bad = o.clone();
    rewrite(&mut bad, meta_line, format!("; FSLICER_META {meta}"));
    assert_eq!(
        l::audit(
            &e,
            bad.gcode.as_bytes(),
            &bad.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "process_attribution"
    );
    let fan = o
        .sidecar
        .commands
        .iter()
        .find(|c| {
            c.origin.phase == l::Phase::Cooling
                && matches!(c.event.kind,d::EventKind::Fan{channel:0,fraction} if fraction==1.)
        })
        .unwrap();
    let mut bad = o.clone();
    rewrite(&mut bad, fan.line, "M106 P0 S128".into());
    assert!(
        l::audit(
            &e,
            bad.gcode.as_bytes(),
            &bad.sidecar,
            &d::Limits::default()
        )
        .is_err()
    );
    let mut bad = o.clone();
    bad.sidecar
        .commands
        .iter_mut()
        .find(|v| v.line == c.line)
        .unwrap()
        .process = None;
    bad.sidecar.sha256 = bad.sidecar.content_hash().unwrap();
    assert_eq!(
        l::audit(
            &e,
            bad.gcode.as_bytes(),
            &bad.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "subspan_mismatch"
    );
}
#[test]
fn stale_and_consistently_rehashed_process_fields_are_refused() {
    // A consistently rehashed foundation report is no longer reclassified here
    // (I4a: f::verify checks the recorded hash and plan binding only).
    let t = setup(false);
    let original = t.options(l::CoolingMode::Unchanged);
    let limits = d::Limits::default();
    let mut bad = original.clone();
    bad.contact_process
        .as_mut()
        .unwrap()
        .material_process_sha256 = "0".repeat(64);
    assert_eq!(
        l::prepare(&t.s, &machine(), &bad, &limits)
            .unwrap_err()
            .code,
        "stale_hash"
    );
    for field in [
        "material",
        "feed",
        "candidate",
        "path",
        "source",
        "fill_result",
        "recipe",
    ] {
        let mut bad = original.clone();
        let b = bad.contact_process.as_mut().unwrap();
        match field {
            "material" => b.material_process_sha256 = "0".repeat(64),
            "feed" => {
                b.selected_fill
                    .values_mut()
                    .next()
                    .unwrap()
                    .requested_feed_mm_s = 25.
            }
            "candidate" => b.candidate_sha256 = "0".repeat(64),
            "path" => b.selected_fill.values_mut().next().unwrap().path_sha256 = "0".repeat(64),
            "source" => *b.source_sha256.values_mut().next().unwrap() = "0".repeat(64),
            "fill_result" => {
                b.fill_provenance[0].result_sha256 = "0".repeat(64);
                for p in b.selected_fill.values_mut() {
                    p.fill_result_sha256 = "0".repeat(64);
                }
            }
            "recipe" => b.fill_provenance[0].generation.layer_index += 1,
            _ => unreachable!(),
        }
        b.sha256 = b.content_hash().unwrap();
        assert!(
            l::prepare(&t.s, &machine(), &bad, &limits).is_err(),
            "accepted {field}"
        );
    }
    let mut e = l::prepare(&t.s, &machine(), &original, &limits).unwrap();
    let mut changed = e.clone();
    let event = changed
        .events
        .iter_mut()
        .zip(&changed.origins)
        .find(|(_, o)| {
            o.phase == l::Phase::Deposition
                && o.native_path
                    .as_ref()
                    .is_some_and(|id| t.selected.contains(id))
        })
        .unwrap()
        .0;
    event.volumes.commanded_mm3 = event.volumes.desired_mm3;
    event.spans[0].volumes = event.volumes.clone();
    changed.sha256 = changed.content_hash().unwrap();
    assert_eq!(
        changed.validate(&limits).unwrap_err().code,
        "execution_mismatch"
    );
    e.material_process.as_mut().unwrap().filament_flow_ratio = 1.;
    e.sha256 = e.content_hash().unwrap();
    assert_eq!(e.validate(&limits).unwrap_err().code, "execution_mismatch");
}
#[test]
fn selected_contact_cannot_be_relabelled_as_circular_bridge_or_unfounded_ordinary() {
    let t = setup(false);
    let limits = d::Limits::default();
    assert!(
        l::resolve_contact_process(
            &t.s,
            &t.r,
            &["ordinary".into()],
            std::slice::from_ref(&t.proof),
            &machine(),
            &limits
        )
        .is_err()
    );
    let d::ScheduleSource::Native { intent } = &t.s.source else {
        panic!("native")
    };
    let mut ps = intent.paths.clone();
    ps.get_mut(&t.selected[0]).unwrap().role = d::ExtrusionRole::Bridge;
    assert_eq!(
        d::DepositionPlan::new(&t.case.frozen, ps, vec![], &limits)
            .unwrap_err()
            .code,
        "invalid_profile"
    );
    assert!(
        l::resolve_contact_process(
            &t.s,
            &t.r,
            &[t.selected[0].clone(), t.selected[0].clone()],
            std::slice::from_ref(&t.proof),
            &machine(),
            &limits
        )
        .is_err()
    );
}
#[test]
fn shared_material_and_nominal_area_cap_apply_without_contact_and_survive_transitions() {
    let t = setup(false);
    let d::ScheduleSource::Native { intent } = &t.s.source else {
        panic!("native")
    };
    let mut ps = intent.paths.clone();
    let wide = ps.get_mut("ordinary").unwrap();
    wide.bead.width_mm = 4.;
    let area = d::bead_area(&wide.bead).unwrap();
    wide.desired_volume_mm3 = length(wide.points[0], wide.points[1]) * area;
    let i = d::DepositionPlan::new(&t.case.frozen, ps, vec![], &d::Limits::default()).unwrap();
    let s = d::ScheduledPlan::from_native(
        &i,
        &t.s.events.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        &d::Limits::default(),
    )
    .unwrap();
    let r = f::classify(
        &i,
        &t.selected,
        &p::AccuracyPolicy::default(),
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    let mut opts = t.options(l::CoolingMode::Unchanged);
    opts.contact_process = Some(
        l::resolve_contact_process(
            &s,
            &r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &d::Limits::default(),
        )
        .unwrap(),
    );
    let contact = l::prepare(&s, &machine(), &opts, &d::Limits::default()).unwrap();
    let contact_output = l::emit(&contact, &d::Limits::default()).unwrap();
    assert!(audited(&contact, &contact_output).nominal_geometry_verified);
    opts.contact_process = None;
    let ordinary = l::prepare(&s, &machine(), &opts, &d::Limits::default()).unwrap();
    assert_eq!(contact.material_process, ordinary.material_process);
    let dep = |e: &l::ExecutionPlan| {
        e.events
            .iter()
            .zip(&e.origins)
            .find(|(_, o)| {
                o.phase == l::Phase::Deposition && o.native_path.as_deref() == Some("ordinary")
            })
            .unwrap()
            .0
            .clone()
    };
    let a = dep(&contact);
    let b = dep(&ordinary);
    assert_eq!(a.volumes, b.volumes);
    assert_eq!(a.feed_mm_s, b.feed_mm_s);
    assert!((b.feed_mm_s.unwrap() - 14. / area).abs() < 1e-12);
    assert!((b.feed_mm_s.unwrap() - 14. / (area * 0.98)).abs() > 0.1);
    assert!(
        (b.volumes.commanded_mm3.unwrap() - 0.98 * b.volumes.desired_mm3.unwrap()).abs() < 1e-12
    );
    let o = l::emit(&ordinary, &d::Limits::default()).unwrap();
    assert!(audited(&ordinary, &o).nominal_geometry_verified);
    let c = o
        .sidecar
        .commands
        .iter()
        .find(|c| {
            c.origin.phase == l::Phase::Deposition
                && c.origin.native_path.as_deref() == Some("ordinary")
        })
        .unwrap();
    let mut bad = o.clone();
    rewrite(
        &mut bad,
        c.line,
        numeric_word(
            o.gcode.lines().nth(c.line - 1).unwrap(),
            'F',
            60. * 14. / (area * 0.98),
        ),
    );
    assert!(
        l::audit(
            &ordinary,
            bad.gcode.as_bytes(),
            &bad.sidecar,
            &d::Limits::default()
        )
        .is_err()
    );
}
#[test]
fn foundation_order_fan_binding_machine_and_actual_input_limits_remain_required() {
    let t = setup(false);
    let limits = d::Limits::default();
    let d::ScheduleSource::Native { intent } = &t.s.source else {
        panic!("native")
    };
    let mut order = t.s.events.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
    let selected = order.iter().position(|id| t.selected.contains(id)).unwrap();
    order.swap(0, selected);
    let s = d::ScheduledPlan::from_native(intent, &order, &limits).unwrap();
    assert_eq!(
        l::resolve_contact_process(
            &s,
            &t.r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &limits
        )
        .unwrap_err()
        .code,
        "foundation_order"
    );
    let mut opts = t.options(l::CoolingMode::Unchanged);
    opts.operating_policy = None;
    assert_eq!(
        l::prepare(&t.s, &machine(), &opts, &limits)
            .unwrap_err()
            .code,
        "contact_operating_policy"
    );
    let mut opts = t.options(l::CoolingMode::Unchanged);
    opts.acceleration_mm_s2 = machine().max_acceleration_mm_s2() + 1.;
    assert!(l::prepare(&t.s, &machine(), &opts, &limits).is_err());
    let mut opts = t.options(l::CoolingMode::Unchanged);
    opts.deposition_feed_mm_s = machine().max_feed_mm_s() + 1.;
    assert!(l::prepare(&t.s, &machine(), &opts, &limits).is_err());
    let mut bounded = limits.clone();
    bounded.max_events = 1;
    assert!(
        l::resolve_contact_process(
            &t.s,
            &t.r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &bounded
        )
        .is_err()
    );
    let mut resources = t.case.frozen.request().declaration().resources.clone();
    resources.max_input_bytes = 1;
    let err = f::classify(
        intent,
        &t.selected,
        &p::AccuracyPolicy::default(),
        &limits,
        &mut p::WorkBudget::new(&resources).unwrap(),
    )
    .unwrap_err();
    assert_eq!(err.code, "resource_budget");
    let mut cancelled =
        p::WorkBudget::new(&t.case.frozen.request().declaration().resources).unwrap();
    cancelled.cancel();
    assert_eq!(
        f::classify(
            intent,
            &t.selected,
            &p::AccuracyPolicy::default(),
            &limits,
            &mut cancelled
        )
        .unwrap_err()
        .code,
        "cancelled"
    );
}
#[test]
fn retained_reference_line_uses_rounded_nominal_area_and_one_material_conversion() {
    let data = fs::read(root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"))
        .unwrap();
    assert_eq!(
        evidence::digest_bytes(&data),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699"
    );
    let text = std::str::from_utf8(&data).unwrap();
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines[3907], "G1 F3000");
    assert_eq!(lines[3908], "G1 X115.049 Y107.039 E.31352");
    let words = |s: &str, k: char| {
        s.split_whitespace()
            .find_map(|w| w.strip_prefix(k))
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    let start = lines[3902];
    let end = lines[3908];
    let length = (words(end, 'X') - words(start, 'X')).hypot(words(end, 'Y') - words(start, 'Y'));
    assert!((length - 11.869).abs() < 1e-12);
    let width = lines[3906]
        .strip_prefix("; LINE_WIDTH: ")
        .unwrap()
        .parse::<f64>()
        .unwrap();
    let h = 0.16;
    let area = h * (width - h) + std::f64::consts::PI * h * h / 4.;
    let e = length * area * 0.98 / (std::f64::consts::PI * 1.75_f64.powi(2) / 4.);
    assert!((e - words(end, 'E')).abs() < 0.5e-5);
    assert!((e - 0.313518614).abs() < 1e-9);
    assert_eq!(words(lines[3907], 'F') / 60., 50.);
    assert!(
        (length * area / (std::f64::consts::PI * 1.75_f64.powi(2) / 4.) - words(end, 'E')).abs()
            > 0.006
    );
}

#[test]
fn genuine_off_grid_fill_survives_formatter_tick_crossing_with_actual_foundation_recheck() {
    let c = fixture(0.32);
    let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
    // Seven adjacent actual integer target extents vary the three equal-cell
    // row phases. Require a real output near a half tick, never skip the check.
    let (row, proof) = (0..7)
        .find_map(|extra| {
            let (result, proof) = generated(&c, extra);
            result
                .paths
                .into_iter()
                .find(|r| {
                    r.points.len() == 2
                        && r.points.iter().any(|v| {
                            (0..2).any(|a| {
                                let rounded = format!("{:.6}", v.0[a]).parse::<f64>().unwrap();
                                q.tick(v.0[a]).unwrap() != q.tick(rounded).unwrap()
                            })
                        })
                })
                .map(|r| (r, proof))
        })
        .expect(
            "Actual equal-cell fill must expose a formatter/tick crossing in the bounded phases",
        );
    let lanes = [(112.4, 113.6, row.points[0].0[1], 0.8)];
    let t = assemble(c, proof, vec![row], pins(&lanes), None);
    let e = t.execute(l::CoolingMode::Unchanged);
    let o = l::emit(&e, &d::Limits::default()).unwrap();
    let a = audited(&e, &o);
    assert!(a.nominal_geometry_verified);
    assert!(
        a.native_process["emitted_contact_foundation"]["maximum_formatter_axis_displacement_mm"]
            .as_f64()
            .unwrap()
            > 0.
    );
    assert_eq!(
        a.native_process["emitted_contact_foundation"]["foundation"]["models"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn formatter_motion_that_loses_knife_edge_contact_is_refused_after_reopen() {
    let c = fixture(0.32);
    let (result, proof) = generated(&c, 0);
    let row = result
        .paths
        .into_iter()
        .find(|p| p.points.len() == 2)
        .unwrap();
    let y = row.points[0].0[1];
    let rounded = format!("{y:.6}").parse::<f64>().unwrap();
    let sign = if rounded >= y { 1. } else { -1. };
    // A real supporting bead is larger, but has only 0.1 micrometre of
    // containment margin. Choose its decimal phase to round away from the
    // model, losing >0.39 micrometre. No coordinate mutation of generated fill.
    let py = ((y - sign * 0.15) * 1e6).floor() / 1e6 + if sign > 0. { 0.49e-6 } else { 0.51e-6 };
    let radius = (y - py).abs() + row.bead.width_mm / 2. + 0.1e-6;
    let emitted_py = format!("{py:.6}").parse::<f64>().unwrap();
    assert!((y - py).abs() + row.bead.width_mm / 2. < radius);
    assert!((rounded - emitted_py).abs() + row.bead.width_mm / 2. > radius);
    let t = assemble(
        c,
        proof,
        vec![row],
        pins(&[(112.4, 113.6, py, 2. * radius)]),
        None,
    );
    let e = t.execute(l::CoolingMode::Unchanged);
    let o = l::emit(&e, &d::Limits::default()).unwrap();
    assert_eq!(
        l::audit(&e, o.gcode.as_bytes(), &o.sidecar, &d::Limits::default())
            .unwrap_err()
            .code,
        "emitted_contact_foundation"
    );
}
#[test]
fn actual_fs05_wall_segment_and_consistently_forged_fill_result_cannot_supply_provenance() {
    let c = fixture(0.32);
    let (fill, mut proof) = generated(&c, 0);
    let a = p::AccuracyPolicy::default();
    let mut b = budget();
    let sections = p::section_plan(&c.frozen, &a, &mut b).unwrap();
    assert!(sections.layer_policy.is_some());
    let section = sections
        .objects
        .iter()
        .flatten()
        .find(|s| s.object.id == "model" && s.slab.index == 38)
        .unwrap();
    let (_, features) = d::manufacturing_bindings(&c.frozen, &d::Limits::default()).unwrap();
    let policy = walls::WallPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        count: 6,
        spacing_mm: 0.42,
        order: walls::WallOrder::OuterFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: a.clone(),
    };
    let walls = walls::generate_layer_walls(section, &features, &policy, &mut b).unwrap();
    let (parent, index) = walls
        .paths
        .values()
        .find_map(|path| {
            path.points
                .windows(2)
                .enumerate()
                .find(|(_, v)| {
                    v.iter().all(|p| {
                        (112. ..=114.).contains(&p.0[0]) && (102. ..=106.).contains(&p.0[1])
                    })
                })
                .map(|(i, _)| (path, i))
        })
        .expect("Six actual wall loops must include a span in the contact selector");
    let mut wall = parent.clone();
    wall.points = parent.points[index..=index + 1].to_vec();
    wall.memberships = vec![parent.memberships[index].clone()];
    wall.desired_volume_mm3 =
        length(wall.points[0], wall.points[1]) * d::bead_area(&wall.bead).unwrap();
    let id = wall.id.clone();
    let mut ps = Vec::new();
    for i in 0..=35 {
        let z = (20 + 16 * i) as f64 / 100.;
        let mut pin = path(
            &format!("wall-pin-{i}"),
            "designed_pins",
            112.4,
            113.6,
            104.,
            z,
            if i == 0 { 0.2 } else { 0.16 },
            0.8,
        );
        pin.points = wall
            .points
            .iter()
            .map(|p| d::PointMm([p.0[0], p.0[1], z]))
            .collect();
        pin.desired_volume_mm3 =
            length(pin.points[0], pin.points[1]) * d::bead_area(&pin.bead).unwrap();
        ps.push(pin);
    }
    ps.push(wall.clone());
    let order = ps.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let intent = plan(&c, ps);
    let r = f::classify(
        &intent,
        std::slice::from_ref(&id),
        &a,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        matches!(&r.models[0].classification,f::FoundationClass::ContactFoundedPendingProcess{coverage,..} if coverage.status==f::CoverageStatus::Covered),
        "The actual wall has valid contact geometry; only its process provenance is wrong"
    );
    let s = d::ScheduledPlan::from_native(&intent, &order, &d::Limits::default()).unwrap();
    assert_eq!(
        l::resolve_contact_process(
            &s,
            &r,
            std::slice::from_ref(&id),
            std::slice::from_ref(&proof),
            &machine(),
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "fill_provenance"
    );
    // Forge a mutually consistent result hash with a real wall replacing the
    // generated row. A stored digest cannot replace rerunning the actual recipe.
    let mut forged = serde_json::to_value(&fill).unwrap();
    forged["paths"] = json!([wall]);
    proof.result_sha256 = m::canonical_hash(&forged).unwrap();
    assert_eq!(
        l::resolve_contact_process(&s, &r, &[id], &[proof], &machine(), &d::Limits::default())
            .unwrap_err()
            .code,
        "fill_provenance"
    );
}

struct ContactWallCase {
    case: Case,
    walls: walls::LayerWalls,
    partition: fill::ContactPathPartition,
    proof: l::WallProvenance,
    intent: d::DepositionPlan,
    schedule: d::ScheduledPlan,
    foundation: f::FoundationReport,
    selected: String,
}

fn wall_generation() -> l::WallGeneration {
    l::WallGeneration {
        object_id: "model".into(),
        layer_index: 38,
        section_policy: p::SectionPolicy::DeclaredPinContacts,
        wall_policy: walls::WallPolicy {
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            count: 6,
            spacing_mm: 0.42,
            order: walls::WallOrder::OuterFirst,
            join: p::OffsetJoin::Miter { limit: 2. },
            arc_tolerance_mm: 0.001,
            max_boundary_deviation_mm: 0.1,
            boundary_sample_step_mm: 0.01,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        },
    }
}

fn contact_wall_case(declared_gap: f64, tip_trim: f64) -> ContactWallCase {
    let case = fixture(declared_gap);
    let limits = d::Limits::default();
    let (walls, partition, proof) =
        l::generate_contact_walls(&case.frozen, &wall_generation(), &limits).unwrap();
    assert_eq!(
        proof.wall_result_sha256,
        partition.original_wall_sha256.clone().unwrap()
    );
    let piece = partition
        .pieces
        .iter()
        .find(|piece| {
            piece
                .source_box_capsule_features
                .iter()
                .any(|id| id == "contact-bottom")
                && partition.paths.iter().any(|p| {
                    p.id == piece.path_id
                        && p.points.len() == 2
                        && length(p.points[0], p.points[1]) > 0.6
                })
        })
        .expect("A complete generated wall must have a partial source-contact segment");
    let selected = piece.path_id.clone();
    let model = partition.paths.iter().find(|p| p.id == selected).unwrap();
    assert!(piece.start_fraction > 0. || piece.end_fraction < 1.
        || partition.pieces.iter().any(|p| p.original_path_id == piece.original_path_id
            && p.path_id != piece.path_id));
    let mut pin_paths = Vec::new();
    for i in 0..=35 {
        let z = (20 + 16 * i) as f64 / 100.;
        let mut pin = path(
            &format!("contact-wall-pin-{i:02}"),
            "designed_pins",
            112.4,
            113.6,
            104.,
            z,
            if i == 0 { 0.2 } else { 0.16 },
            0.8,
        );
        pin.points = model
            .points
            .iter()
            .map(|p| d::PointMm([p.0[0], p.0[1], z]))
            .collect();
        if i == 35 && tip_trim > 0. {
            for k in 0..2 {
                let delta = pin.points[1].0[k] - pin.points[0].0[k];
                pin.points[0].0[k] += tip_trim * delta;
                pin.points[1].0[k] -= tip_trim * delta;
            }
        }
        pin.desired_volume_mm3 =
            length(pin.points[0], pin.points[1]) * d::bead_area(&pin.bead).unwrap();
        pin_paths.push(pin);
    }
    let mut grouped = std::collections::BTreeMap::<String, Vec<String>>::new();
    for path in &partition.paths {
        let parent = partition
            .pieces
            .iter()
            .find(|p| p.path_id == path.id)
            .map_or(path.id.as_str(), |p| p.original_path_id.as_str());
        grouped
            .entry(parent.into())
            .or_default()
            .push(path.id.clone());
    }
    let mut order = pin_paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    for parent in &walls.path_order {
        order.extend(
            grouped
                .remove(parent)
                .expect("All original FS05 walls retain fragments"),
        );
    }
    assert!(grouped.is_empty());
    let intent = d::DepositionPlan::new(
        &case.frozen,
        pin_paths
            .into_iter()
            .chain(partition.paths.iter().cloned())
            .map(|p| (p.id.clone(), p))
            .collect(),
        partition.dependencies.clone(),
        &limits,
    )
    .unwrap();
    let foundation = f::classify(
        &intent,
        std::slice::from_ref(&selected),
        &p::AccuracyPolicy::default(),
        &limits,
        &mut p::WorkBudget::new(&case.frozen.request().declaration().resources).unwrap(),
    )
    .unwrap();
    let schedule = d::ScheduledPlan::from_native(&intent, &order, &limits).unwrap();
    ContactWallCase {
        case,
        walls,
        partition,
        proof,
        intent,
        schedule,
        foundation,
        selected,
    }
}

#[test]
fn actual_pinned_island_wall_fragment_keeps_whole_material_and_emitted_contact_process() {
    let t = contact_wall_case(0.24, 0.);
    let limits = d::Limits::default();
    let original = t.walls.desired_volume_mm3;
    assert!((t.partition.original_desired_volume_mm3 - original).abs() < 1e-8);
    assert!((t.partition.partitioned_desired_volume_mm3 - original).abs() < 1e-8);
    assert_eq!(
        t.partition.paths.len(),
        t.intent
            .paths
            .values()
            .filter(|p| p.object_id == "model")
            .count()
    );
    assert!(matches!(&t.foundation.models[0].classification,
        f::FoundationClass::ContactFoundedPendingProcess { coverage, contacts }
            if coverage.status == f::CoverageStatus::Covered && !contacts.is_empty()));
    let machine = machine();
    let binding = l::resolve_contact_process_with_walls(
        &t.schedule,
        &t.foundation,
        &[],
        &[],
        std::slice::from_ref(&t.selected),
        std::slice::from_ref(&t.proof),
        &machine,
        &limits,
    )
    .unwrap();
    assert_eq!(binding.schema, "3dp/contact-bottom-process/2");
    assert!(binding.selected_fill.is_empty());
    assert_eq!(
        binding.selected_walls[&t.selected].wall_result_sha256,
        t.proof.wall_result_sha256
    );
    let options = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(&t.case.frozen, &machine, &limits).unwrap(),
        ),
        contact_process: Some(binding),
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&t.schedule, &machine, &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let path = &t.intent.paths[&t.selected];
    let command = output
        .sidecar
        .commands
        .iter()
        .find(|c| {
            c.origin.phase == l::Phase::Deposition
                && c.origin.native_path.as_deref() == Some(t.selected.as_str())
        })
        .unwrap();
    assert_eq!(
        command.process.as_ref().unwrap().kind,
        l::NativeProcessKind::ContactBottomWall
    );
    assert_eq!(command.event.feed_mm_s, Some(50.));
    assert!((command.event.volumes.desired_mm3.unwrap() - path.desired_volume_mm3).abs() < 1e-10);
    assert!(
        (command.event.volumes.commanded_mm3.unwrap() - 0.98 * path.desired_volume_mm3).abs()
            < 1e-10
    );
    let parent_id = &t
        .partition
        .pieces
        .iter()
        .find(|p| p.path_id == t.selected)
        .unwrap()
        .original_path_id;
    let fragments = t
        .partition
        .pieces
        .iter()
        .filter(|p| &p.original_path_id == parent_id)
        .map(|p| p.path_id.as_str())
        .collect::<Vec<_>>();
    assert!(
        fragments.len() > 1,
        "Contact is only part of the original contour"
    );
    let commands = output
        .sidecar
        .commands
        .iter()
        .filter(|c| {
            c.origin.phase == l::Phase::Deposition
                && c.origin
                    .native_path
                    .as_deref()
                    .is_some_and(|id| fragments.contains(&id))
        })
        .collect::<Vec<_>>();
    assert_eq!(commands.len(), fragments.len());
    let desired: f64 = commands
        .iter()
        .map(|c| c.event.volumes.desired_mm3.unwrap())
        .sum();
    let commanded: f64 = commands
        .iter()
        .map(|c| c.event.volumes.commanded_mm3.unwrap())
        .sum();
    let parent = t.walls.paths[parent_id].desired_volume_mm3;
    assert!((desired - parent).abs() <= 1e-8 * parent.max(1.));
    assert!((commanded - 0.98 * parent).abs() <= 1e-8 * parent.max(1.));
    let execution_file = t.case.dir.join("wall-contact-execution.json");
    fs::write(&execution_file, serde_json::to_vec(&execution).unwrap()).unwrap();
    let reopened = l::ExecutionPlan::read(&execution_file, &limits).unwrap();
    let report = l::audit(&reopened, output.gcode.as_bytes(), &output.sidecar, &limits).unwrap();
    assert!(report.nominal_geometry_verified && !report.complete);
    assert!((report.deposited_command_mm3 - 0.98 * report.desired_mm3).abs() < 1e-7);
    let emitted = &report.native_process["emitted_contact_foundation"];
    assert_eq!(emitted["foundation"]["models"][0]["path_id"], t.selected);
    let fans = report.native_process["operating_conformance"]["fan_groups"]["groups"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["fans"]
        .clone();
    assert_eq!(fans["0"], 1.);
    assert_eq!(fans["2"], 1.);
    assert!(
        emitted["maximum_formatter_axis_displacement_mm"]
            .as_f64()
            .unwrap()
            <= 0.5001e-6
    );
}

#[test]
fn wall_contact_refuses_outside_sibling_and_timed_slowdown() {
    let t = contact_wall_case(0.24, 0.);
    let limits = d::Limits::default();
    let parent = &t
        .partition
        .pieces
        .iter()
        .find(|p| p.path_id == t.selected)
        .unwrap()
        .original_path_id;
    let outside = t
        .partition
        .pieces
        .iter()
        .find(|p| {
            &p.original_path_id == parent
                && p.path_id != t.selected
                && !p.complete_contact_features.is_empty()
                && p.source_box_capsule_features.is_empty()
        })
        .expect("Original wall contour has a real outside/boundary sibling");
    assert_eq!(
        l::resolve_contact_process_with_walls(
            &t.schedule,
            &t.foundation,
            &[],
            &[],
            std::slice::from_ref(&outside.path_id),
            std::slice::from_ref(&t.proof),
            &machine(),
            &limits
        )
        .unwrap_err()
        .code,
        "wall_provenance"
    );

    let d::ScheduleSource::Native { intent } = &t.schedule.source else {
        panic!("native")
    };
    let mut profile = native_process_profile();
    profile
        .motion
        .path_feed_overrides_mm_s
        .insert(t.selected.clone(), 49.);
    assert_eq!(
        l::resolve_schedule_process_with_walls(
            intent,
            &t.foundation,
            &[],
            &[],
            std::slice::from_ref(&t.selected),
            std::slice::from_ref(&t.proof),
            &machine(),
            &l::ProcessOptions::default(),
            &profile,
            &limits
        )
        .unwrap_err()
        .code,
        "native_contact_feed"
    );
    profile.motion.path_feed_overrides_mm_s.clear();
    let (_, resolved) = l::resolve_schedule_process_with_walls(
        intent,
        &t.foundation,
        &[],
        &[],
        std::slice::from_ref(&t.selected),
        std::slice::from_ref(&t.proof),
        &machine(),
        &l::ProcessOptions::default(),
        &profile,
        &limits,
    )
    .unwrap();
    assert_eq!(resolved.motion.path_feed_overrides_mm_s[&t.selected], 50.);
}

#[test]
fn wall_contact_refuses_source_gap_outside_exact_declared_policy_without_bridge_proof() {
    let limits = d::Limits::default();
    // The retained source has a .24 mm pin-top/model-underside gap. Claiming
    // .32 mm cannot produce wall contact, and supplies no bridge recipe.
    let wrong_gap = fixture(0.32);
    assert_eq!(
        l::generate_contact_walls(&wrong_gap.frozen, &wall_generation(), &limits)
            .unwrap_err()
            .code,
        "contact_plane_gap"
    );
}

#[test]
fn wall_contact_refuses_a_top_pin_on_coincident_support_boundary() {
    let limits = d::Limits::default();
    let machine = machine();
    let short_tip = contact_wall_case(0.24, 0.35);
    let model = &short_tip.intent.paths[&short_tip.selected];
    let tip = &short_tip.intent.paths["contact-wall-pin-35"];
    let model_length = length(model.points[0], model.points[1]);
    let tip_length = length(tip.points[0], tip.points[1]);
    let inset_start_mm = (model.points[0].0[0] - tip.points[0].0[0])
        .hypot(model.points[0].0[1] - tip.points[0].0[1]);
    let inset_end_mm = (model.points[1].0[0] - tip.points[1].0[0])
        .hypot(model.points[1].0[1] - tip.points[1].0[1]);
    let radial_margin_mm = (tip.bead.width_mm - model.bead.width_mm) / 2.;
    assert!((inset_start_mm - 0.518).abs() < 1e-9);
    assert!((inset_end_mm - 0.518).abs() < 1e-9);
    // The XY trim exceeds the radial margin, so the model is genuinely
    // undercovered. Pin 35 is also nested inside rooted pin 34: same width
    // and coincident lateral edges, but shorter endpoints. Its physical
    // support is real; the current conservative closed-capsule root proof
    // returns UnresolvedBoundary on that nonidentical boundary. This test
    // pins that proof limit. If the proof improves, expect the model's code
    // to become insufficient_actual_tip_footprint; lowering must still refuse.
    assert!(inset_start_mm > radial_margin_mm);
    let prior = &short_tip.intent.paths["contact-wall-pin-34"];
    assert_eq!(tip.bead, prior.bead);
    assert_eq!(prior.points[0].0[1], tip.points[0].0[1]);
    assert_eq!(prior.points[1].0[1], tip.points[1].0[1]);
    for i in 0..35 {
        let id = format!("contact-wall-pin-{i:02}");
        let root = &short_tip
            .foundation
            .pins
            .iter()
            .find(|p| p.path_id == id)
            .unwrap()
            .root;
        assert!(
            matches!(
                root,
                f::PinRoot::BedPlane | f::PinRoot::PriorPinDeposition { .. }
            ),
            "earlier pin {id} must stay rooted: {root:?}"
        );
    }
    eprintln!(
        "COINCIDENT PIN EDGE actual class={:?}; selected={}; model_length_mm={model_length:.9}; tip_length_mm={tip_length:.9}; inset_start_mm={inset_start_mm:.9}; inset_end_mm={inset_end_mm:.9}; radial_margin_mm={radial_margin_mm:.9}; model_width_mm={}; tip_width_mm={}; model_points={:?}; tip_points={:?}; pin_root={:?}",
        short_tip.foundation.models[0].classification,
        short_tip.selected,
        model.bead.width_mm,
        tip.bead.width_mm,
        model.points,
        tip.points,
        short_tip
            .foundation
            .pins
            .iter()
            .find(|p| p.path_id == tip.id)
            .map(|p| &p.root),
    );
    assert!(matches!(&short_tip.foundation.models[0].classification,
        f::FoundationClass::Unsupported { code, coverage: None }
            if code == "no_rooted_tip_at_declared_quantized_gap"));
    let f::PinRoot::Unsupported {
        code,
        coverage: Some(witness),
    } = &short_tip
        .foundation
        .pins
        .iter()
        .find(|p| p.path_id == tip.id)
        .unwrap()
        .root
    else {
        panic!("only the top pin should lose its located root")
    };
    assert_eq!(code, "pin_not_fully_rooted");
    assert_eq!(witness.status, f::CoverageStatus::UnresolvedBoundary);
    assert_eq!(tip.points[0].0[1], tip.points[1].0[1]);
    let point = witness.point_mm.expect("located unresolved pin boundary");
    assert!(
        ((point[1] - tip.points[0].0[1]).abs() - tip.bead.width_mm / 2.).abs()
            <= p::AccuracyPolicy::default().quantum_mm,
        "pin-root uncertainty must lie on the coincident lateral edge: {point:?}"
    );
    assert_eq!(
        l::resolve_contact_process_with_walls(
            &short_tip.schedule,
            &short_tip.foundation,
            &[],
            &[],
            std::slice::from_ref(&short_tip.selected),
            std::slice::from_ref(&short_tip.proof),
            &machine,
            &limits
        )
        .unwrap_err()
        .code,
        "contact_foundation"
    );
}

#[test]
fn actual_selected_wall_capsule_has_a_full_tip_and_a_strictly_uncovered_tip() {
    let limits = d::Limits::default();
    let full = contact_wall_case(0.24, 0.);
    let model = &full.intent.paths[&full.selected];
    let original_tip = &full.intent.paths["contact-wall-pin-35"];
    assert_eq!(model.points.len(), 2);
    assert_eq!(original_tip.points.len(), 2);
    assert_eq!(model.bead.width_mm, 0.42);
    assert_eq!(original_tip.bead.width_mm, 0.8);
    for k in 0..2 {
        assert_eq!(original_tip.points[0].0[k], model.points[0].0[k]);
        assert_eq!(original_tip.points[1].0[k], model.points[1].0[k]);
    }
    assert_eq!(full.foundation.models.len(), 1);
    assert_eq!(full.foundation.models[0].path_id, full.selected);
    let f::FoundationClass::ContactFoundedPendingProcess {
        coverage: full_cover,
        ..
    } = &full.foundation.models[0].classification
    else {
        panic!("the original complete pin must cover its selected actual wall")
    };
    assert_eq!(full_cover.status, f::CoverageStatus::Covered);
    assert!(full_cover.supporting_paths.contains(&original_tip.id));

    // For collinear capsules with coincident original endpoints, full
    // containment requires endpoint inset <= pin_radius - model_radius.
    // Derive the adverse from the *actual selected* path rather than guessing
    // a trim fraction. Shorten the same explicitly authored pin centreline at
    // every pin layer, retaining its original 0.8 mm width. This keeps the
    // actual tip rooted by identical-width predecessors; only the top tip is
    // at the model's declared contact gap.
    let model_length_mm = length(model.points[0], model.points[1]);
    let pin_radius_mm = original_tip.bead.width_mm / 2.;
    let model_radius_mm = model.bead.width_mm / 2.;
    let containment_inset_mm = pin_radius_mm - model_radius_mm;
    // Leave a certified uncovered lens after both 0.005 mm boundary errors
    // and the subdivision quantum, so Uncovered is a sound oracle.
    let excess_mm = 0.08;
    let inset_mm = containment_inset_mm + excess_mm;
    let fraction = inset_mm / model_length_mm;
    assert!(model_length_mm > 0.6 && fraction < 0.5);
    assert!(
        excess_mm
            > 2. * p::AccuracyPolicy::default().max_boundary_error_mm
                + p::AccuracyPolicy::default().quantum_mm
    );
    let mut paths = full.intent.paths.clone();
    let mut narrowed_pins = 0;
    for tip in paths
        .values_mut()
        .filter(|p| p.id.starts_with("contact-wall-pin-"))
    {
        assert_eq!(tip.bead.width_mm, original_tip.bead.width_mm);
        for k in 0..2 {
            let delta = model.points[1].0[k] - model.points[0].0[k];
            tip.points[0].0[k] = model.points[0].0[k] + fraction * delta;
            tip.points[1].0[k] = model.points[1].0[k] - fraction * delta;
        }
        tip.desired_volume_mm3 =
            length(tip.points[0], tip.points[1]) * d::bead_area(&tip.bead).unwrap();
        narrowed_pins += 1;
    }
    assert_eq!(narrowed_pins, 36);
    let tip = &paths[&original_tip.id];
    assert_eq!(tip.bead, original_tip.bead);
    assert_eq!(tip.memberships, original_tip.memberships);
    let planar_inset = |a: d::PointMm, z: d::PointMm| (a.0[0] - z.0[0]).hypot(a.0[1] - z.0[1]);
    assert!((planar_inset(model.points[0], tip.points[0]) - inset_mm).abs() < 1e-9);
    assert!((planar_inset(model.points[1], tip.points[1]) - inset_mm).abs() < 1e-9);
    assert!((inset_mm + model_radius_mm - pin_radius_mm - excess_mm).abs() < 1e-12);
    let changed = d::DepositionPlan::new(
        &full.case.frozen,
        paths,
        full.intent.dependencies.clone(),
        &limits,
    )
    .unwrap();
    assert_eq!(
        changed.paths[&full.selected],
        full.intent.paths[&full.selected]
    );
    let mut work = p::WorkBudget::new(&full.case.frozen.request().declaration().resources).unwrap();
    let undercovered = f::classify(
        &changed,
        std::slice::from_ref(&full.selected),
        &p::AccuracyPolicy::default(),
        &limits,
        &mut work,
    )
    .unwrap();
    let changed_tip = &changed.paths[&original_tip.id];
    let root = &undercovered
        .pins
        .iter()
        .find(|p| p.path_id == original_tip.id)
        .unwrap()
        .root;
    assert!(
        matches!(root,
        f::PinRoot::PriorPinDeposition { coverage }
            if coverage.status == f::CoverageStatus::Covered),
        "the shortened tip itself must remain bed-rooted: {root:?}"
    );
    let f::FoundationClass::Unsupported {
        code,
        coverage: Some(proof),
    } = &undercovered.models[0].classification
    else {
        panic!(
            "strict capsule deficit must refuse actual contact: {:?}",
            undercovered.models[0].classification
        )
    };
    assert_eq!(code, "insufficient_actual_tip_footprint");
    assert_eq!(proof.status, f::CoverageStatus::Uncovered);
    assert_eq!(proof.required_path, full.selected);
    let point = proof.point_mm.expect("actual uncovered location");
    let distance_to_segment = |point: [f64; 2], a: d::PointMm, z: d::PointMm| {
        let dx = z.0[0] - a.0[0];
        let dy = z.0[1] - a.0[1];
        let t = (((point[0] - a.0[0]) * dx + (point[1] - a.0[1]) * dy) / (dx * dx + dy * dy))
            .clamp(0., 1.);
        (point[0] - a.0[0] - t * dx).hypot(point[1] - a.0[1] - t * dy)
    };
    let model_distance_mm = distance_to_segment(point, model.points[0], model.points[1]);
    let tip_distance_mm = distance_to_segment(point, changed_tip.points[0], changed_tip.points[1]);
    assert!(model_distance_mm < model_radius_mm);
    assert!(tip_distance_mm > pin_radius_mm);
    eprintln!(
        "ACTUAL CAPSULE PAIR selected={} length_mm={model_length_mm:.9} containment_inset_mm={containment_inset_mm:.9} constructed_inset_mm={inset_mm:.9} uncovered_margin_mm={excess_mm:.9} class_code={code} witness={point:?} model_distance_mm={model_distance_mm:.9} tip_distance_mm={tip_distance_mm:.9} cells={}",
        full.selected, proof.cells_checked
    );
}

#[test]
fn wall_contact_refuses_stale_partition_and_shifted_local_membership() {
    let limits = d::Limits::default();
    let machine = machine();
    let good = contact_wall_case(0.24, 0.);
    let mut stale = good.proof.clone();
    stale.partition_sha256 = "0".repeat(64);
    assert_eq!(
        l::resolve_contact_process_with_walls(
            &good.schedule,
            &good.foundation,
            &[],
            &[],
            std::slice::from_ref(&good.selected),
            std::slice::from_ref(&stale),
            &machine,
            &limits
        )
        .unwrap_err()
        .code,
        "wall_provenance"
    );
    let mut shifted = good.intent.paths.clone();
    let path = shifted.get_mut(&good.selected).unwrap();
    let member = path.memberships[0]
        .iter_mut()
        .find(|m| m.feature_id == "contact-bottom")
        .unwrap();
    member.start_fraction = 0.01;
    assert_eq!(
        d::DepositionPlan::new(
            &good.case.frozen,
            shifted,
            good.intent.dependencies.clone(),
            &limits
        )
        .unwrap_err()
        .code,
        "geometry_mapping_mismatch"
    );
}

#[test]
fn cooling_branch_uses_decimal_feed_time_at_the_eight_second_boundary() {
    let t = setup(true);
    let limits = d::Limits::default();
    let d::ScheduleSource::Native { intent } = &t.s.source else {
        panic!("native")
    };
    let emitted = |v: d::PointMm| d::PointMm(v.0.map(|x| format!("{x:.6}").parse().unwrap()));
    let fixed = t
        .selected
        .iter()
        .map(|id| {
            let p = &intent.paths[id];
            length(emitted(p.points[0]), emitted(p.points[1])) / 50.
        })
        .sum::<f64>();
    let original = &intent.paths["ordinary"];
    // Bound the diagnostic construction to 17 one-micrometre endpoint phases.
    // This changes a software timing path, never generated fill or a gate.
    let (ordinary, requested) = (0..17)
        .find_map(|step| {
            let mut p = original.clone();
            p.points.last_mut().unwrap().0[0] += f64::from(step) * 1e-6;
            let len = p
                .points
                .windows(2)
                .map(|v| length(emitted(v[0]), emitted(v[1])))
                .sum::<f64>();
            let mut request = len / (8. - fixed);
            for _ in 0..8 {
                request = request.next_up();
                if fixed + len / request < 8. {
                    break;
                }
            }
            let formatted = format!("{:.6}", request * 60.).parse::<f64>().unwrap() / 60.;
            if fixed + len / request < 8. && fixed + len / formatted >= 8. {
                p.desired_volume_mm3 = p.points.windows(2).map(|v| length(v[0], v[1])).sum::<f64>()
                    * d::bead_area(&p.bead).unwrap();
                Some((p, request))
            } else {
                None
            }
        })
        .expect("Bounded phases must bracket the decimal feed boundary");
    assert!(requested > 20. && requested < 30.);
    let mut ps = intent.paths.clone();
    ps.insert("ordinary".into(), ordinary);
    let i = d::DepositionPlan::new(&t.case.frozen, ps, vec![], &limits).unwrap();
    let order = t.s.events.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
    let s = d::ScheduledPlan::from_native(&i, &order, &limits).unwrap();
    let r = f::classify(
        &i,
        &t.selected,
        &p::AccuracyPolicy::default(),
        &limits,
        &mut budget(),
    )
    .unwrap();
    let mut opts = t.options(l::CoolingMode::ProfileSlowdown);
    opts.deposition_feed_mm_s = requested;
    opts.contact_process = Some(
        l::resolve_contact_process(
            &s,
            &r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &limits,
        )
        .unwrap(),
    );
    let e = l::prepare(&s, &machine(), &opts, &limits).unwrap();
    let o = l::emit(&e, &limits).unwrap();
    let a = audited(&e, &o);
    for (event, origin) in e.events.iter().zip(&e.origins) {
        if origin.phase == l::Phase::Deposition && origin.native_path.as_deref() == Some("ordinary")
        {
            assert_eq!(event.feed_mm_s, Some(requested));
        }
    }
    let last = a.native_process["operating_conformance"]["cooling"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert!(last["deposition_time_lower_bound_s"].as_f64().unwrap() >= 8.);
}

#[test]
fn distinct_genuine_fill_proofs_share_source_sections_and_keep_independent_identities() {
    let c = fixture(0.32);
    let limits = d::Limits::default();
    assert_eq!(c.frozen.request().declaration().slabs.count, 50);
    assert_eq!(
        c.frozen.request().declaration().resources.memory_bytes,
        512 * 1024 * 1024
    );
    assert_eq!(
        c.frozen.request().declaration().resources.max_input_bytes,
        1024 * 1024
    );
    let a = p::AccuracyPolicy::default();
    let q = p::Quantizer::new(&a).unwrap();
    let mut proofs = Vec::new();
    let mut rows = Vec::new();
    // Two disjoint requested contact regions on the actual retained overhang.
    // Both proofs independently run the production source/section/wall/fill
    // chain. The resolver must replay both in the SAME original request budget.
    for (bottom, top) in [(102.5, 103.9), (104.1, 105.5)] {
        let mut g = recipe(0);
        g.target = p::PolygonSet::from_rings(
            vec![p::Ring {
                points: [
                    [112.25, bottom],
                    [113.75, bottom],
                    [113.75, top],
                    [112.25, top],
                ]
                .map(|v| q.point(v).unwrap())
                .into(),
            }],
            &a,
            &mut budget(),
        )
        .unwrap();
        let (result, proof) = l::generate_contact_fill(&c.frozen, &g, &limits).unwrap();
        assert_eq!(result.slab.index, 38);
        assert_eq!(q.mm(result.slab.top), 6.28);
        assert!(result.paths.iter().any(|p| p.points.len() == 2));
        rows.extend(result.paths.into_iter().filter(|p| p.points.len() == 2));
        proofs.push(proof);
    }
    assert_ne!(proofs[0].result_sha256, proofs[1].result_sha256);
    assert_ne!(
        proofs[0].path_geometry_sha256,
        proofs[1].path_geometry_sha256
    );
    let lanes = rows
        .iter()
        .map(|p| (112.4, 113.6, p.points[0].0[1], 0.8))
        .collect::<Vec<_>>();
    let t = assemble(c, proofs[0].clone(), rows, pins(&lanes), None);
    let machine = machine();
    let binding =
        l::resolve_contact_process(&t.s, &t.r, &t.selected, &proofs, &machine, &limits).unwrap();
    assert_eq!(binding.fill_provenance, proofs);
    for proof in &proofs {
        assert!(
            binding
                .selected_fill
                .values()
                .any(|p| p.fill_result_sha256 == proof.result_sha256
                    && p.path_geometry_sha256 == proof.path_geometry_sha256)
        );
    }
    let options = l::ProcessOptions {
        operating_policy: Some(
            l::resolve_operating_policy(&t.case.frozen, &machine, &limits).unwrap(),
        ),
        contact_process: Some(binding),
        ..l::ProcessOptions::default()
    };
    let execution = l::prepare(&t.s, &machine, &options, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let report = audited(&execution, &output);
    assert!(!report.complete);
    for id in &t.selected {
        let event = output
            .sidecar
            .commands
            .iter()
            .find(|c| {
                c.origin.phase == l::Phase::Deposition && c.origin.native_path.as_ref() == Some(id)
            })
            .unwrap();
        assert_eq!(event.event.feed_mm_s, Some(50.));
        assert!(
            (event.event.volumes.commanded_mm3.unwrap()
                - 0.98 * event.event.volumes.desired_mm3.unwrap())
            .abs()
                < 1e-10
        );
    }
    // Shared sections do not allow duplicate proof identities or rehashed
    // generation substitutions to stand in for another actual region.
    let mut duplicate = proofs.clone();
    duplicate.push(proofs[0].clone());
    assert_eq!(
        l::resolve_contact_process(&t.s, &t.r, &t.selected, &duplicate, &machine, &limits)
            .unwrap_err()
            .code,
        "fill_provenance"
    );
    let mut altered = proofs;
    altered[1].generation.target = altered[0].generation.target.clone();
    assert_eq!(
        l::resolve_contact_process(&t.s, &t.r, &t.selected, &altered, &machine, &limits)
            .unwrap_err()
            .code,
        "fill_provenance"
    );
}

use threedp_rs::native_schedule as ns;
fn native_process_profile() -> ns::ScheduleProfile {
    let frame = ns::ComponentFrame {
        rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        translation_mm: [0.; 3],
        follows_nozzle_axis: [true; 3],
    };
    let component = |id: &str, kind, min, max| ns::HeadComponent {
        id: id.into(),
        kind,
        local_bounds: ns::BoxMm { min, max },
        frame: frame.clone(),
        uncertainty_mm: [0.; 3],
        source: "Explicit synthetic software envelope; never Q2 qualification".into(),
    };
    ns::ScheduleProfile {
        operating_policy: None,
        bridge_process: None,
        startup_occupancy: None,
        designed_tip_contact_max_z_mm: 0.,
        nozzle_tip_contact_component: None,
        envelope:ns::Envelope {
            qualification:ns::Qualification::Controlled {description:"Analytical spacer scheduling software experiment; these dimensions are not a measured Q2 envelope".into()},
            machine_profile_sha256:evidence::artifact(&root().join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap().sha256,
            components:vec![component("nozzle",ns::ComponentKind::Nozzle,[-0.1,-0.1,0.],[0.1,0.1,0.8]),
                component("heater",ns::ComponentKind::Heater,[-0.4,-0.4,1.],[0.4,0.4,2.]),
                component("shroud",ns::ComponentKind::Shroud,[-0.6,-0.6,2.],[0.6,0.6,3.]),
                component("gantry",ns::ComponentKind::Gantry,[-1.,-1.,10.],[1.,1.,11.])],
            static_obstacles:vec![],initial_occupied:vec![],nozzle_reach:ns::BoxMm {min:[0.,0.,0.],max:[270.,270.,270.]},
            raster_cell_mm:1.,max_raster_cells:100000,clearance_margin_mm:0.,deposited_uncertainty_mm:[0.;3],
        },
        motion:ns::MotionPolicy {deposition_feed_mm_s:30.,path_feed_overrides_mm_s:Default::default(),travel_feed_mm_s:100.,minimum_deposition_feed_mm_s:10.,
            max_axis_feed_mm_s:[100.,100.,15.],acceleration_mm_s2:1000.,max_axis_acceleration_mm_s2:[1000.,1000.,500.],
            max_volumetric_mm3_s:14.,square_corner_velocity_mm_s:5.,minimum_cruise_ratio:0.5,minimum_layer_time_s:0.,duration_uncertainty_fraction:0.,
            retraction:ns::Retraction{minimum_xy_travel_mm:1.,on_layer_change:true,length_mm:0.8,retract_feed_mm_s:30.,recover_feed_mm_s:30.},max_width_change_without_stop_mm:0.1},
        initial_position:d::PointMm([158.,2.5,1.]),cooling_park:d::PointMm([150.,50.,2.]),lift_heights_mm:vec![1.,2.],avoidance_xy_mm:vec![],protected_surfaces:vec![],travel_crossing_cost_s:0.,max_attempts:1,
    }
}

#[test]
fn genuine_contact_constraints_are_resolved_before_timing_without_a_provisional_order() {
    let t = setup(false);
    let d::ScheduleSource::Native { intent } = &t.s.source else {
        unreachable!()
    };
    let before = serde_json::to_vec(intent).unwrap();
    let limits = d::Limits::default();
    let requested = native_process_profile();
    let (process, profile) = l::resolve_schedule_process(
        intent,
        &t.r,
        &t.selected,
        std::slice::from_ref(&t.proof),
        &machine(),
        &l::ProcessOptions::default(),
        &requested,
        &limits,
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(intent).unwrap(), before);
    assert!(process.contact_process.is_none()); // final binding still needs actual order
    assert!(process.native_schedule.is_none());
    assert_eq!(profile.operating_policy, process.operating_policy);
    let operating = process.operating_policy.as_ref().unwrap();
    assert_eq!(
        profile.motion.minimum_layer_time_s,
        operating.cooling.target_seconds
    );
    assert_eq!(profile.motion.max_volumetric_mm3_s, 14.);
    assert_eq!(
        profile.motion.retraction.length_mm,
        operating.retraction.length_mm
    );
    for (id, path) in &intent.paths {
        let feed = profile.motion.path_feed_overrides_mm_s[id];
        assert_eq!(feed, if t.selected.contains(id) { 50. } else { 30. });
        assert!(feed * d::bead_area(&path.bead).unwrap() <= 14.);
    }
    let (_, repeated) = l::resolve_schedule_process(
        intent,
        &t.r,
        &t.selected,
        std::slice::from_ref(&t.proof),
        &machine(),
        &process,
        &profile,
        &limits,
    )
    .unwrap();
    assert_eq!(repeated, profile);
    let startup = profile.startup_occupancy.as_ref().unwrap();
    assert_eq!(startup.machine_snapshot_sha256, machine().snapshot_sha256);
    assert_eq!(startup.reference_sha256, machine().reference_sha256);
    let mut wrong_startup = profile.clone();
    wrong_startup
        .startup_occupancy
        .as_mut()
        .unwrap()
        .reference_sha256 = "0".repeat(64);
    assert_eq!(
        l::resolve_schedule_process(
            intent,
            &t.r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &process,
            &wrong_startup,
            &limits
        )
        .unwrap_err()
        .code,
        "native_start_binding"
    );
    for bad_feed in [49., 51.] {
        let mut invalid = requested.clone();
        invalid
            .motion
            .path_feed_overrides_mm_s
            .insert(t.selected[0].clone(), bad_feed);
        assert_eq!(
            l::resolve_schedule_process(
                intent,
                &t.r,
                &t.selected,
                std::slice::from_ref(&t.proof),
                &machine(),
                &l::ProcessOptions::default(),
                &invalid,
                &limits
            )
            .unwrap_err()
            .code,
            "native_contact_feed"
        );
    }
    let mut wrong_fan = profile.clone();
    wrong_fan
        .operating_policy
        .as_mut()
        .unwrap()
        .fans
        .part_fraction = 0.;
    assert_eq!(
        l::resolve_schedule_process(
            intent,
            &t.r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &process,
            &wrong_fan,
            &limits
        )
        .unwrap_err()
        .code,
        "operating_policy_changed"
    );
}

#[test]
fn genuine_contact_and_pin_chronology_keep_feeds_fans_waits_and_conversion_after_native_reopen() {
    let case = fixture(0.32);
    let (generated, proof) = generated(&case, 0);
    let rows = generated
        .paths
        .into_iter()
        .filter(|p| p.points.len() == 2)
        .collect::<Vec<_>>();
    let lanes = rows
        .iter()
        .map(|p| (112.4, 113.6, p.points[0].0[1], 0.8))
        .collect::<Vec<_>>();
    // A complete nominal support chronology plus real FS06 contact rows. The
    // separate isolated ordinary row in setup() has no foundation, so it is not
    // smuggled into the scheduler. Pin deposition exercises the ordinary branch.
    let t = assemble(case, proof, rows, pins(&lanes), None);
    let d::ScheduleSource::Native { intent } = &t.s.source else {
        unreachable!()
    };
    let limits = d::Limits::default();
    let (mut process, profile) = l::resolve_schedule_process(
        intent,
        &t.r,
        &t.selected,
        std::slice::from_ref(&t.proof),
        &machine(),
        &l::ProcessOptions::default(),
        &native_process_profile(),
        &limits,
    )
    .unwrap();
    let mut work = p::WorkBudget::new(&t.case.frozen.request().declaration().resources).unwrap();
    let outcome = ns::schedule(intent, &t.r, &profile, &limits, &mut work).unwrap();
    let selected = outcome
        .best
        .expect("real rooted support/contact chronology must schedule");
    assert!(
        selected
            .events
            .iter()
            .any(|e| matches!(e.kind, d::EventKind::Fan { .. }))
    );
    assert!(
        selected
            .events
            .iter()
            .any(|e| matches!(e.timing, d::Timing::Dwell { seconds } if seconds > 0.))
    );
    process.contact_process = Some(
        l::resolve_contact_process(
            &selected.schedule,
            &t.r,
            &t.selected,
            std::slice::from_ref(&t.proof),
            &machine(),
            &limits,
        )
        .unwrap(),
    );
    process.native_schedule = Some(Box::new(selected.clone()));
    let execution = l::prepare(&selected.schedule, &machine(), &process, &limits).unwrap();
    let output = l::emit(&execution, &limits).unwrap();
    let audit = l::audit(
        &execution,
        output.gcode.as_bytes(),
        &output.sidecar,
        &limits,
    )
    .unwrap();
    assert!(audit.nominal_geometry_verified);
    assert_eq!(
        execution
            .material_process
            .as_ref()
            .unwrap()
            .filament_flow_ratio,
        0.98
    );
    let mut ordinary = 0;
    let mut contact = 0;
    for (event, origin) in execution
        .events
        .iter()
        .zip(&execution.origins)
        .filter(|(_, o)| o.phase == l::Phase::Deposition)
    {
        assert_eq!(
            event.volumes.commanded_mm3,
            event.volumes.desired_mm3.map(|v| v * 0.98)
        );
        let fixed = t.selected.contains(origin.native_path.as_ref().unwrap());
        assert_eq!(event.feed_mm_s, Some(if fixed { 50. } else { 30. }));
        if fixed {
            contact += 1;
        } else {
            ordinary += 1;
        }
    }
    assert!(contact > 0 && ordinary > 0);
    let expected = selected
        .events
        .iter()
        .filter(|e| matches!(e.kind, d::EventKind::Fan { .. }))
        .count();
    let actual = execution
        .events
        .iter()
        .filter(|e| e.id.starts_with("fs07-") && matches!(e.kind, d::EventKind::Fan { .. }))
        .count();
    assert_eq!(actual, expected);
    for command in output
        .sidecar
        .commands
        .iter()
        .filter(|c| {
            c.event_id.starts_with("fs07-") && matches!(c.event.timing, d::Timing::Dwell { .. })
        })
        .take(1)
    {
        let mut changed = output.clone();
        rewrite(&mut changed, command.line, "G4 P0".into());
        assert!(
            l::audit(
                &execution,
                changed.gcode.as_bytes(),
                &changed.sidecar,
                &limits
            )
            .is_err()
        );
    }
}
