//! Real native libraries on authored analytical geometry. These tests establish
//! software composition/retention, never measured print quality or qualification.
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, fill, gate_render, lowering as l, manufacturing as m,
    native_foundation as f, native_schedule as ns, native_slice as n, planar as p, readiness,
    walls,
};
#[path = "fixtures/fslicer_bridge.rs"]
mod bridge_fixture;

/// Producer-declared purposes for a wall layer: every path with the offset
/// level the generator recorded, bound to the layer product's hash.
fn declare_walls(recipe: usize, wall: &walls::LayerWalls) -> Vec<d::DeclaredPurpose<'_>> {
    let result = m::canonical_hash(wall).unwrap();
    wall.paths
        .iter()
        .map(|(id, path)| d::DeclaredPurpose {
            recipe,
            path,
            purpose: d::NativePathPurpose::Wall {
                offset_index: wall.wall_levels[id],
            },
            result_sha256: result.clone(),
        })
        .collect()
}
/// Producer-declared purposes for a fill product: its kind, bound to the
/// product's hash.
fn declare_fill(recipe: usize, product: &fill::FillResult) -> Vec<d::DeclaredPurpose<'_>> {
    let result = m::canonical_hash(product).unwrap();
    product
        .paths
        .iter()
        .map(|path| d::DeclaredPurpose {
            recipe,
            path,
            purpose: d::NativePathPurpose::Fill { kind: product.kind },
            result_sha256: result.clone(),
        })
        .collect()
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("fs08-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained failed native route workspace: {}",
                self.0.display()
            );
            return;
        }
        fs::remove_dir_all(&self.0).unwrap();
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
            copy(&e.path(), &dst.join(e.file_name()))
        } else {
            fs::copy(e.path(), dst.join(e.file_name())).unwrap();
        }
    }
}
fn write(path: &Path, value: &impl serde::Serialize) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}
fn box_stl_height(height: f64) -> String {
    box_stl_bounds([0., 0., 0.], [8., 4., height])
}
fn box_stl_bounds(lo: [f64; 3], hi: [f64; 3]) -> String {
    let vertices = [
        [lo[0], lo[1], lo[2]],
        [hi[0], lo[1], lo[2]],
        [hi[0], hi[1], lo[2]],
        [lo[0], hi[1], lo[2]],
        [lo[0], lo[1], hi[2]],
        [hi[0], lo[1], hi[2]],
        [hi[0], hi[1], hi[2]],
        [lo[0], hi[1], hi[2]],
    ];
    let faces = [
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
    ];
    let mut text = String::from("solid spacer\n");
    for face in faces {
        text.push_str("facet normal 0 0 0\nouter loop\n");
        for i in face {
            let [x, y, z] = vertices[i];
            writeln!(text, "vertex {x} {y} {z}").unwrap();
        }
        text.push_str("endloop\nendfacet\n");
    }
    text.push_str("endsolid spacer\n");
    text
}
fn source(artwork: bool) -> (Temp, m::FrozenPlan) {
    source_height(artwork, 0.36)
}
fn source_height(artwork: bool, height: f64) -> (Temp, m::FrozenPlan) {
    let temp = Temp::new();
    copy(&root().join("src/manufacturing/example"), &temp.0);
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
    let text = fs::read_to_string(temp.0.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        text.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    brief["name"] = json!("analytical-spacer");
    brief["intent"] = json!(format!(
        "A complete 8 by 4 by {height} mm solid spacer; software evidence only."
    ));
    brief["requirements"] = json!([{"id":"solid-spacer","text":"Keep the complete rectangular spacer","kind":"functional","verify":"exact nominal native geometry; physical fit unmeasured"}]);
    brief["interfaces"] = json!([]);
    brief["acceptance"] = json!([]);
    brief["tolerances"]["per_interface"] = json!({});
    for (name, value) in [("x_mm", 8.), ("y_mm", 4.), ("z_mm", height)] {
        brief["envelope"][name]["value"] = json!(value);
    }
    fs::write(
        temp.0.join("brief/brief.md"),
        format!(
            "# Analytic spacer\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&temp.0.join("brief/brief.md")).unwrap();
    fs::write(temp.0.join("cad/spacer.stl"), box_stl_height(height)).unwrap();
    let mesh = evidence::artifact(&temp.0.join("cad/spacer.stl")).unwrap();
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    write(
        &temp.0.join("cad/spacer-source.json"),
        &json!({"kind":"analytical-fixture","dimensions_mm":[8.,4.,height],"physical_evidence":false}),
    );
    cad["brief"] = json!(brief);
    cad["source"] = json!(evidence::artifact(&temp.0.join("cad/spacer-source.json")).unwrap());
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":mesh}]);
    write(&temp.0.join("cad/spacer.cad-part.json"), &cad);
    request.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&temp.0.join("cad/spacer.cad-part.json")).unwrap(),
        export_index: 0,
    };
    request.family_id = "analytical-spacer".into();
    request.finished_target.geometry.artifact = mesh.clone();
    request.objects[0].geometry.artifact = mesh;
    request.finished_target.assembly_datums.clear();
    request.features = vec![m::Feature {
        id: "spacer-volume".into(),
        object_id: "model".into(),
        description: "Complete analytical spacer volume".into(),
        lineage: vec!["analytic-spacer".into()],
        mapping: m::FeatureMapping::Direct {
            geometry: request.objects[0].geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: [0., 0., 0.],
                max_mm: [8., 4., height],
            },
        },
    }];
    request.design_freedom.clear();
    request.requirements = vec![m::Requirement {
        id: "solid-spacer".into(),
        purpose: "Keep the complete rectangular spacer".into(),
        class: m::RequirementClass::HardGeometry,
        feature_ids: vec!["spacer-volume".into()],
        stage: m::AcceptanceStage::DepositedPath,
        criterion: m::Criterion::Qualitative {
            criterion: "Keep the complete rectangular spacer".into(),
        },
        evidence_method: "native nominal geometry; physical fit unmeasured".into(),
        origin: m::RequirementOrigin {
            document: brief,
            pointer: "/requirements/0".into(),
            conversation: "native-slice-software-case".into(),
        },
        qualification: None,
    }];
    let repo = root().parent().unwrap().to_path_buf();
    fs::create_dir(temp.0.join("profiles")).unwrap();
    for name in [
        "machine-q2-0.4.json",
        "process-0.16-optimal.json",
        "filament-generic-pla.json",
    ] {
        fs::copy(
            repo.join("profiles/qidi-q2").join(name),
            temp.0.join("profiles").join(name),
        )
        .unwrap();
    }
    request.machine.profile =
        evidence::artifact(&temp.0.join("profiles/machine-q2-0.4.json")).unwrap();
    request.process.profile =
        evidence::artifact(&temp.0.join("profiles/process-0.16-optimal.json")).unwrap();
    request.material.profile =
        evidence::artifact(&temp.0.join("profiles/filament-generic-pla.json")).unwrap();
    let lr = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    request.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: lr(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: lr(m::LayerProfile::Process, "/layer_height"),
        minimum_height: lr(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: lr(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    request.slabs.count = 4;
    request.resources = m::ResourceBudget {
        memory_bytes: 2 * 1024 * 1024 * 1024,
        wall_time_seconds: 120,
        max_candidates: 1,
        max_input_bytes: 16 * 1024 * 1024,
    };
    let mut shift = m::IDENTITY;
    shift[0][3] = 100.;
    shift[1][3] = 100.;
    request.finished_target.geometry.part_to_plate = shift;
    request.objects[0].geometry.part_to_plate = shift;
    if let m::FeatureMapping::Direct { geometry, .. } = &mut request.features[0].mapping {
        geometry.part_to_plate = shift;
    }
    if artwork {
        artwork_source(&temp.0, &mut request);
    }
    let frozen = m::freeze(&temp.0, request).unwrap();
    (temp, frozen)
}
// The same concave 14x10 section and 3x3 through-opening as the independent
// variable-slab fill test. Grid cells supply a closed, outward triangle mesh:
// only exposed side faces are emitted, including the four hole walls.
fn holed_plate_stl() -> String {
    let xs = [0., 4., 7., 11., 14.];
    let ys = [0., 3., 6., 10.];
    let occupied = |x: i32, y: i32| {
        (0..4).contains(&x) && (0..3).contains(&y) && !(x == 1 && y == 1) && !(x == 3 && y == 2)
    };
    let mut text = String::from("solid holed_variable_plate\n");
    for x in 0..4 {
        for y in 0..3 {
            if !occupied(x, y) {
                continue;
            }
            let (a, b) = (xs[x as usize], xs[x as usize + 1]);
            let (c, d) = (ys[y as usize], ys[y as usize + 1]);
            let (low, high) = (0., 0.72);
            let faces = [
                (
                    !occupied(x - 1, y),
                    [[a, c, low], [a, c, high], [a, d, high], [a, d, low]],
                ),
                (
                    !occupied(x + 1, y),
                    [[b, c, low], [b, d, low], [b, d, high], [b, c, high]],
                ),
                (
                    !occupied(x, y - 1),
                    [[a, c, low], [b, c, low], [b, c, high], [a, c, high]],
                ),
                (
                    !occupied(x, y + 1),
                    [[a, d, low], [a, d, high], [b, d, high], [b, d, low]],
                ),
                (true, [[a, c, low], [a, d, low], [b, d, low], [b, c, low]]),
                (
                    true,
                    [[a, c, high], [b, c, high], [b, d, high], [a, d, high]],
                ),
            ];
            for (exposed, quad) in faces {
                if exposed {
                    for triangle in [[0, 1, 2], [0, 2, 3]] {
                        text.push_str("facet normal 0 0 0\nouter loop\n");
                        for vertex in triangle {
                            let [x, y, z] = quad[vertex];
                            writeln!(text, "vertex {x} {y} {z}").unwrap();
                        }
                        text.push_str("endloop\nendfacet\n");
                    }
                }
            }
        }
    }
    text.push_str("endsolid holed_variable_plate\n");
    text
}
fn holed_variable_plate_source() -> (Temp, m::FrozenPlan) {
    let (temp, original) = source(false);
    let mut request = original.request().declaration().clone();
    let mesh_path = temp.0.join("cad/holed-variable-plate.stl");
    fs::write(&mesh_path, holed_plate_stl()).unwrap();
    let mut geometry = request.objects[0].geometry.clone();
    geometry.artifact = evidence::artifact(&mesh_path).unwrap();
    request.objects[0].geometry = geometry.clone();
    request.finished_target.geometry = geometry.clone();
    request.family_id = "holed-variable-plate".into();
    // The source top is .72. The referenced .20 first/.16 regular profile
    // produces .20, .16, .16 and a merged .20 final slab, not a made-up stack.
    request.slabs.count = 5;
    request.features[0].id = "plate-volume".into();
    request.features[0].description = "Complete concave plate around the through-opening".into();
    request.features[0].lineage = vec![geometry.artifact.sha256.clone()];
    request.features[0].mapping = m::FeatureMapping::Direct {
        geometry: geometry.clone(),
        selector: m::Selector::Bounds {
            min_mm: [0., 0., 0.],
            max_mm: [14., 10., 0.72],
        },
    };
    let mut opening = request.features[0].clone();
    opening.id = "plate-through-opening".into();
    opening.description = "Source through-opening remains empty".into();
    opening.mapping = m::FeatureMapping::Direct {
        geometry: geometry.clone(),
        selector: m::Selector::Bounds {
            min_mm: [4.01, 3.01, 0.],
            max_mm: [6.99, 5.99, 0.72],
        },
    };
    request.features.push(opening);
    let raw = fs::read_to_string(temp.0.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    brief["name"] = json!("holed-variable-plate");
    brief["intent"] = json!(
        "Keep the complete concave plate and its 3x3 mm through-opening; nominal software evidence only."
    );
    brief["requirements"] = json!([{"id":"plate-volume","text":"Keep the complete concave plate","kind":"functional","verify":"source-bound nominal geometry"}]);
    let template =
        fs::read_to_string(root().join("src/manufacturing/example/brief/brief.md")).unwrap();
    let source_brief: Value = serde_json::from_str(
        template
            .split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let mut interface = source_brief["interfaces"][0].clone();
    interface["id"] = json!("plate-through-opening");
    interface["mates_with"] = json!("declared 2.98 mm clear through-opening");
    interface["contact"] = json!("passes-through");
    interface["dims"]["clearance"]["value"] = json!(3.);
    interface["dims"]["clearance"]["tolerance_mm"] = json!(0.02);
    interface["dims"]["clearance"]["derivation"] =
        json!("Exact authored source opening; physical fit unmeasured.");
    brief["interfaces"] = json!([interface]);
    for (axis, size) in [("x_mm", 14.), ("y_mm", 10.), ("z_mm", 0.72)] {
        brief["envelope"][axis]["value"] = json!(size);
    }
    fs::write(
        temp.0.join("brief/brief.md"),
        format!(
            "# Holed variable-slab plate\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&temp.0.join("brief/brief.md")).unwrap();
    write(
        &temp.0.join("cad/holed-variable-plate-source.json"),
        &json!({"kind":"analytical-whole-source","outer_mm":[[0,0],[14,0],[14,6],[11,6],[11,10],[0,10]],
            "opening_mm":[[4,3],[7,3],[7,6],[4,6]],"height_mm":0.72,"physical_evidence":false}),
    );
    let cad_path = temp.0.join("cad/holed-variable-plate.cad-part.json");
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/spacer.cad-part.json")).unwrap())
            .unwrap();
    cad["brief"] = json!(brief);
    cad["source"] =
        json!(evidence::artifact(&temp.0.join("cad/holed-variable-plate-source.json")).unwrap());
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":geometry.artifact}]);
    write(&cad_path, &cad);
    request.source = m::WorkspaceSource::Engineered {
        brief: brief.clone(),
        cad: evidence::artifact(&cad_path).unwrap(),
        export_index: 0,
    };
    request.requirements[0].id = "plate-volume".into();
    request.requirements[0].purpose = "Keep the complete concave plate".into();
    request.requirements[0].feature_ids = vec!["plate-volume".into()];
    request.requirements[0].criterion = m::Criterion::Qualitative {
        criterion: "Keep the complete concave plate".into(),
    };
    request.requirements[0].origin.document = brief.clone();
    let mut dimension = request.requirements[0].clone();
    dimension.id = "plate-opening-clearance".into();
    dimension.purpose = "Retain the declared nominal through-opening clearance".into();
    dimension.feature_ids = vec!["plate-through-opening".into()];
    dimension.stage = m::AcceptanceStage::AfterRemoval;
    dimension.criterion = m::Criterion::Dimension {
        nominal_mm: 3.,
        minimum_mm: 2.98,
        maximum_mm: 3.02,
    };
    dimension.origin.pointer = "/interfaces/0/dims/clearance".into();
    request.requirements.push(dimension.clone());
    dimension.id = "plate-opening-empty".into();
    dimension.purpose = "Keep the source through-opening empty".into();
    dimension.criterion = m::Criterion::PreserveOpening {
        minimum_clearance_mm: 2.98,
    };
    request.requirements.push(dimension);
    let frozen = m::freeze(&temp.0, request).unwrap();
    (temp, frozen)
}
fn artwork_source(root: &Path, request: &mut m::PlanRequest) {
    let mut budget = p::WorkBudget::new(&request.resources).unwrap();
    let height_mm = p::load_object(
        &request.objects[0],
        &[],
        &p::AccuracyPolicy::default(),
        &mut budget,
    )
    .unwrap()
    .bounds_mm[1][2];
    fs::create_dir(root.join("inputs")).unwrap();
    fs::copy(
        &request.objects[0].geometry.artifact.path,
        root.join(format!(
            "inputs/source.{}",
            request.objects[0]
                .geometry
                .artifact
                .path
                .extension()
                .unwrap()
                .to_str()
                .unwrap()
        )),
    )
    .unwrap();
    let source = evidence::artifact(&root.join(format!(
            "inputs/source.{}",
            request.objects[0]
                .geometry
                .artifact
                .path
                .extension()
                .unwrap()
                .to_str()
                .unwrap()
        )))
    .unwrap();
    image::RgbImage::from_pixel(1, 1, image::Rgb([255, 255, 255]))
        .save(root.join("reference.png"))
        .unwrap();
    let reference = evidence::artifact(&root.join("reference.png")).unwrap();
    let protected = request
        .requirements
        .iter()
        .map(|requirement| {
            let m::Criterion::Qualitative { criterion } = &requirement.criterion else {
                panic!("This authored fixture needs an exact qualitative recipe carrier");
            };
            assert_eq!(requirement.feature_ids.len(), 1);
            json!({"name":requirement.feature_ids[0],"kind":"geometry","intent":criterion})
        })
        .collect::<Vec<_>>();
    let recipe = json!({"schema":"3dp/recipe/1","name":"native-analytic-spacer","references":[{"name":"nominal","direction":"-Y","image":reference}],
        "size":{"height_mm":height_mm,"tolerance_mm":0.02},"construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":[{"name":"example-polymer","display_rgb":"#ffffff"}],"regions":[],"protected_features":protected,
        "bed":{"floor_cut_mm":0},"repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.1,"closing_steps":0,"remesh_mm":null,"rescale_input":false},"text":[],
        "process":{"nozzle_mm":0.4,"printer_profile":request.machine.profile,"process_profile":request.process.profile},"filaments":{"example":request.material.profile},
        "output":{"mode":"mapped","material_to_filament":{"example-polymer":"example"}},"budgets":{"max_iterations":1,"max_generations":0,"timeout_s":120,"memory_gib":2,"disk_gib":1}});
    write(&root.join("recipe.json"), &recipe);
    let recipe = evidence::artifact(&root.join("recipe.json")).unwrap();
    threedp_rs::recipe::load(&recipe.path).unwrap();
    write(
        &root.join("job.json"),
        &json!({"schema":"3dp/job/1","units":"mm","up":"Z","height_mm":height_mm,"palette":"example-polymer:#ffffff","source":source,"colour_source":source,"references":{},"recipe":recipe}),
    );
    let lock = evidence::JobLock::acquire(root).unwrap();
    let attempt = evidence::Attempt::begin(
        root,
        "import",
        json!({"source":source,"scope":"authored analytic software geometry"}),
    )
    .unwrap();
    let result = attempt.path.join("result.json");
    fs::copy(
        &source.path,
        attempt.path.join(format!(
            "normalized.{}",
            source.path.extension().unwrap().to_str().unwrap()
        )),
    )
    .unwrap();
    let mesh = evidence::artifact(&attempt.path.join(format!(
        "normalized.{}",
        source.path.extension().unwrap().to_str().unwrap()
    )))
    .unwrap();
    attempt.run(|_,record|{record["candidate"]=json!({"id":record["attempt"],"mesh":mesh,"source_matrix":m::IDENTITY,"checks_passed":false});record["ok"]=json!(false);Ok(())}).unwrap();
    drop(lock);
    request.source = m::WorkspaceSource::Artwork {
        job: evidence::artifact(&root.join("job.json")).unwrap(),
        candidate_record: evidence::artifact(&result).unwrap(),
        source_to_nominal: m::IDENTITY,
    };
    request.objects[0].geometry.artifact = mesh.clone();
    for feature in &mut request.features {
        if feature.object_id == "model" {
            if let m::FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
                geometry.artifact = mesh.clone();
            }
        }
    }
    for (index, requirement) in request.requirements.iter_mut().enumerate() {
        requirement.origin.document = recipe.clone();
        requirement.origin.pointer = format!("/protected_features/{index}");
    }
}
fn scheduler_profile() -> ns::ScheduleProfile {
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
fn policy() -> n::NativePolicy {
    n::NativePolicy {
        schema: "3dp/native-slice-policy/1".into(),
        accuracy: p::AccuracyPolicy::default(),
        nozzle_diameter_mm: 0.4,
        wall_width_mm: 0.42,
        wall_count: 1,
        wall_spacing_mm: 0.42,
        outer_first: true,
        miter_limit: 2.,
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        fill_width_mm: 0.42,
        wall_overlap_mm: 0.07,
        fill_phase_mm: 0.07,
        overlap_check_step_mm: 0.01,
        solid: true,
        top_thickness_mm: 0.16,
        bottom_thickness_mm: 0.2,
        sparse_fraction: 0.2,
        prior_aligned_sparse: false,
        tool: 0,
        limits: d::Limits::default(),
        scheduler: scheduler_profile(),
        process: l::ProcessOptions::default(),
    }
}
fn auxiliary_policy() -> fill::AuxiliaryPolicy {
    fill::AuxiliaryPolicy {
        kind: fill::AuxiliaryKind::Skirt,
        source_object_ids: vec!["model".into()],
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        separation_mm: 2.,
        loops: 1,
        spacing_mm: 0.42,
        bed_clearance_mm: 0.2,
        arc_tolerance_mm: 0.001,
        tool: 0,
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn spacer_with_declared_skirt_opening() -> (Temp, m::FrozenPlan) {
    let (temp, original) = source(false);
    let original_geometry = original.request().declaration().objects[0]
        .geometry
        .artifact
        .clone();
    let mut request = original.request().declaration().clone();
    let raw = fs::read_to_string(temp.0.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let template =
        fs::read_to_string(root().join("src/manufacturing/example/brief/brief.md")).unwrap();
    let source_brief: Value = serde_json::from_str(
        template
            .split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    let mut interface = source_brief["interfaces"][0].clone();
    interface["id"] = json!("skirt-opening");
    interface["mates_with"] = json!("explicit clear corridor outside the spacer");
    interface["dims"]["clearance"]["value"] = json!(0.3);
    interface["dims"]["clearance"]["tolerance_mm"] = json!(0.01);
    brief["interfaces"] = json!([interface]);
    fs::write(
        temp.0.join("brief/brief.md"),
        format!(
            "# Analytical spacer with clear skirt corridor\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief_artifact = evidence::artifact(&temp.0.join("brief/brief.md")).unwrap();
    let cad_path = temp.0.join("cad/spacer.cad-part.json");
    let mut cad: Value = serde_json::from_slice(&fs::read(&cad_path).unwrap()).unwrap();
    cad["brief"] = json!(brief_artifact);
    write(&cad_path, &cad);
    if let m::WorkspaceSource::Engineered { brief, cad, .. } = &mut request.source {
        *brief = brief_artifact.clone();
        *cad = evidence::artifact(&cad_path).unwrap();
    } else {
        panic!("whole analytical source is engineered");
    }
    request.requirements[0].origin.document = brief_artifact.clone();
    let mut access = request.features[0].clone();
    access.id = "skirt-opening".into();
    access.description = "Authored clear corridor intersecting the requested skirt".into();
    access.mapping = m::FeatureMapping::Direct {
        geometry: request.objects[0].geometry.clone(),
        selector: m::Selector::Bounds {
            min_mm: [10.1, 1., 0.],
            max_mm: [10.4, 2., 0.2],
        },
    };
    request.features.push(access);
    let mut dimension = request.requirements[0].clone();
    dimension.id = "skirt-opening-dimension".into();
    dimension.purpose = "Keep the declared outside corridor clear".into();
    dimension.feature_ids = vec!["skirt-opening".into()];
    dimension.stage = m::AcceptanceStage::AfterRemoval;
    dimension.criterion = m::Criterion::Dimension {
        nominal_mm: 0.3,
        minimum_mm: 0.29,
        maximum_mm: 0.31,
    };
    dimension.origin.pointer = "/interfaces/0/dims/clearance".into();
    request.requirements.push(dimension.clone());
    dimension.id = "skirt-opening-empty".into();
    dimension.criterion = m::Criterion::PreserveOpening {
        minimum_clearance_mm: 0.29,
    };
    request.requirements.push(dimension);
    let frozen = m::freeze(&temp.0, request).unwrap();
    let original_request = original.request().declaration();
    let protected_request = frozen.request().declaration();
    assert_eq!(
        protected_request.objects[0].geometry.artifact,
        original_geometry
    );
    assert_eq!(
        protected_request.objects[0].geometry,
        original_request.objects[0].geometry
    );
    assert_eq!(
        protected_request.finished_target,
        original_request.finished_target
    );
    assert_eq!(protected_request.machine, original_request.machine);
    assert_eq!(protected_request.process, original_request.process);
    assert_eq!(protected_request.material, original_request.material);
    assert_eq!(protected_request.resources, original_request.resources);
    (temp, frozen)
}
fn machine() -> l::MachineProfile {
    l::MachineProfile::captured_q2(
        &root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &d::Limits::default(),
    )
    .unwrap()
}
fn options(temp: &Temp, frozen: &m::FrozenPlan) -> n::RunOptions {
    // Formatting is deliberately not FrozenPlan::publish's formatting: the
    // package must preserve these exact original bytes, not regenerate JSON.
    let bytes = format!(" \n{}\n\n", serde_json::to_string(frozen).unwrap());
    fs::write(temp.0.join("frozen-input.json"), bytes).unwrap();
    write(&temp.0.join("native-policy.json"), &policy());
    fs::copy(
        root().join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        temp.0.join("reference.gcode"),
    )
    .unwrap();
    n::RunOptions {
        workspace: temp.0.clone(),
        plan: temp.0.join("frozen-input.json"),
        policy: temp.0.join("native-policy.json"),
        reference_gcode: temp.0.join("reference.gcode"),
    }
}

fn changed_machine_command_refuses(
    prepared: &n::PreparedNative,
    phase: l::Phase,
    prefix: &str,
    from: &str,
    to: &str,
    expected: &str,
) {
    let mut changed = prepared.output.clone();
    let mut lines = changed.gcode.lines().map(str::to_owned).collect::<Vec<_>>();
    let row = changed
        .sidecar
        .commands
        .iter()
        .find(|row| {
            row.origin.phase == phase
                && lines[row.line - 1].starts_with(prefix)
                && lines[row.line - 1].contains(from)
        })
        .unwrap_or_else(|| panic!("missing actual {phase:?} command {prefix} / {from}"));
    assert_ne!(from, to);
    assert!(lines[row.line - 1].contains(from));
    lines[row.line - 1] = lines[row.line - 1].replacen(from, to, 1);
    changed.gcode = format!("{}\n", lines.join("\n"));
    changed.sidecar.gcode_sha256 = evidence::digest_bytes(changed.gcode.as_bytes());
    changed.sidecar.sha256 = changed.sidecar.content_hash().unwrap();
    assert_eq!(
        l::audit(
            &prepared.execution,
            changed.gcode.as_bytes(),
            &changed.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        expected,
        "changed exact native command: {prefix} / {from}"
    );
}
#[test]
fn complete_native_spacer_emits_requested_skirt_before_model_with_auxiliary_volume() {
    let (temp, frozen) = source(false);
    let stages = temp.0.join("native-skirt-stages");
    fs::create_dir(&stages).unwrap();
    let mut route = policy();
    // The same controlled flat-nozzle contact used by the existing admitted
    // auxiliary route, not a claim about an actual Q2 head envelope.
    route.scheduler.nozzle_tip_contact_component = Some("nozzle".into());
    let auxiliary = auxiliary_policy();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let prepared = n::compose_with_auxiliary(
        &frozen,
        &route,
        &auxiliary,
        &machine(),
        &mut budget,
        |name, bytes| {
            fs::write(stages.join(name), bytes).unwrap();
            Ok(())
        },
    )
    .unwrap();
    let original_source = prepared.intent.manufacturing.single().unwrap();
    assert_eq!(original_source.request_sha256(), frozen.request_sha256());
    assert_eq!(
        original_source.candidate_sha256(),
        frozen.candidate_sha256()
    );
    let generated = prepared.auxiliary.as_ref().expect("requested actual skirt");
    assert_eq!(generated.objects.len(), 1);
    assert_eq!(generated.paths.len(), 1);
    let skirt = &generated.paths[0];
    assert_eq!(skirt.role, d::ExtrusionRole::Auxiliary);
    let length_mm = skirt
        .points
        .windows(2)
        .map(|segment| (segment[1].0[0] - segment[0].0[0]).hypot(segment[1].0[1] - segment[0].0[1]))
        .sum::<f64>();
    let exact_line_volume = length_mm * d::bead_area(&skirt.bead).unwrap();
    assert!((skirt.desired_volume_mm3 - exact_line_volume).abs() < 1e-10);
    assert_eq!(
        generated.volumes.desired_mm3,
        Some(skirt.desired_volume_mm3)
    );
    assert_eq!(
        generated.objects[0].volumes.desired_mm3,
        Some(skirt.desired_volume_mm3)
    );
    let bed = generated
        .clearances
        .iter()
        .find(|c| c.kind == "bed")
        .expect("measured bed-edge clearance");
    assert_eq!(bed.required_mm, auxiliary.bed_clearance_mm);
    assert!(bed.minimum_mm >= bed.required_mm);
    let nominal_bed_edge_mm = skirt
        .points
        .iter()
        .flat_map(|point| {
            (0..2).flat_map(move |axis| {
                [
                    point.0[axis] - generated.bed.printable_xy_mm[0][axis],
                    generated.bed.printable_xy_mm[1][axis] - point.0[axis],
                ]
            })
        })
        .fold(f64::INFINITY, f64::min)
        - skirt.bead.width_mm / 2.;
    assert!(nominal_bed_edge_mm >= auxiliary.bed_clearance_mm);
    let source_clearance = generated
        .clearances
        .iter()
        .find(|c| c.kind == "source_model_or_pin")
        .expect("measured original-source separation");
    assert_eq!(source_clearance.required_mm, auxiliary.separation_mm);
    assert!(source_clearance.minimum_mm >= source_clearance.required_mm);
    let id = &skirt.id;
    assert_eq!(prepared.intent.paths[id], *skirt);
    assert_eq!(
        prepared
            .intent
            .paths
            .values()
            .filter(|path| path.role == d::ExtrusionRole::Auxiliary)
            .count(),
        generated.paths.len()
    );
    assert!(
        prepared
            .intent
            .paths
            .values()
            .any(|path| path.role == d::ExtrusionRole::Model)
    );
    assert_eq!(
        prepared.intent.auxiliary.as_ref().unwrap().policy,
        auxiliary
    );
    let binding = prepared
        .execution
        .object_markers
        .bindings
        .iter()
        .find(|b| b.object.id == generated.objects[0].object.id)
        .expect("separate auxiliary output identity");
    assert_eq!(binding.object.role, d::ObjectRole::Auxiliary);
    assert!(prepared.output.gcode.contains(&format!(
        "EXCLUDE_OBJECT_DEFINE NAME={}",
        binding.firmware_name
    )));
    let scheduled = &prepared.scheduled.best.as_ref().unwrap().schedule.events;
    for edge in &generated.dependencies {
        let before = scheduled.iter().position(|e| e.id == edge.before).unwrap();
        let after = scheduled.iter().position(|e| e.id == edge.after).unwrap();
        assert!(before < after, "{} before {}", edge.before, edge.after);
    }
    let emitted_auxiliary = prepared
        .execution
        .events
        .iter()
        .zip(&prepared.execution.origins)
        .filter(|(_, origin)| {
            origin.phase == l::Phase::Deposition
                && origin.native_path.as_deref() == Some(id.as_str())
        })
        .map(|(event, _)| {
            assert_eq!(event.extrusion_role, d::ExtrusionRole::Auxiliary);
            assert_eq!(
                event.object_id.as_deref(),
                Some(generated.objects[0].object.id.as_str())
            );
            event.volumes.desired_mm3.unwrap()
        })
        .sum::<f64>();
    assert!((emitted_auxiliary - generated.volumes.desired_mm3.unwrap()).abs() < 1e-10);
    let emitted_total = prepared
        .execution
        .events
        .iter()
        .zip(&prepared.execution.origins)
        .filter(|(_, origin)| origin.phase == l::Phase::Deposition)
        .map(|(event, _)| event.volumes.desired_mm3.unwrap())
        .sum::<f64>();
    assert!(emitted_total > emitted_auxiliary);
    assert!((emitted_total - prepared.audit.desired_mm3).abs() < 1e-10);
    assert!(prepared.audit.nominal_geometry_verified);
    assert!(
        prepared
            .gates
            .iter()
            .any(|gate| gate.code == "comparative_bounds_unverified")
    );
    assert_eq!(
        evidence::digest_bytes(prepared.output.gcode.as_bytes()),
        prepared.audit.gcode_sha256
    );
    let command_file = stages.join("native-skirt.gcode");
    fs::write(&command_file, prepared.output.gcode.as_bytes()).unwrap();
    let reopened = fs::read(&command_file).unwrap();
    let replayed_audit = l::audit(
        &prepared.execution,
        &reopened,
        &prepared.output.sidecar,
        &route.limits,
    )
    .unwrap();
    assert!(replayed_audit.nominal_geometry_verified);
    assert_eq!(replayed_audit.gcode_sha256, prepared.audit.gcode_sha256);
    assert!((replayed_audit.desired_mm3 - emitted_total).abs() < 1e-10);
    assert!(stages.join("auxiliary.json").exists());
    assert!(stages.join("auxiliary-intent.json").exists());
    assert!(stages.join("audit.json").exists());
}

#[test]
fn native_compose_refuses_requested_skirt_inside_source_declared_opening() {
    let (temp, frozen) = spacer_with_declared_skirt_opening();
    let auxiliary = auxiliary_policy();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let mut retained = Vec::new();
    let error = n::compose_with_auxiliary(
        &frozen,
        &policy(),
        &auxiliary,
        &machine(),
        &mut budget,
        |name, _| {
            retained.push(name.to_owned());
            Ok(())
        },
    )
    .err()
    .expect("the requested skirt intersects the source-declared clear opening");
    assert_eq!(error.code, "auxiliary_required_opening");
    assert!(retained.iter().any(|name| name == "intent.json"));
    assert!(!retained.iter().any(|name| name == "auxiliary-intent.json"));
    drop(temp);
}

#[test]
fn actual_holed_plate_sparse_prior_alignment_requires_real_previous_beads() {
    let (temp, frozen) = holed_variable_plate_source();
    let mut route = policy();
    route.solid = false;
    route.sparse_fraction = 0.25;
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let sections = p::section_plan(&frozen, &route.accuracy, &mut budget).unwrap();
    let walls = walls::generate_walls(
        &frozen,
        &sections,
        &route.walls(),
        &route.limits,
        &mut budget,
    )
    .unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &route.limits).unwrap();
    let object = &sections.objects[0];
    let inputs = object
        .iter()
        .map(|section| fill::LayerInput {
            section,
            walls: walls
                .layers
                .iter()
                .find(|wall| wall.object_id == section.object.id && wall.slab == section.slab)
                .unwrap(),
        })
        .collect::<Vec<_>>();
    let surfaces = fill::classify_surfaces(
        &inputs,
        &fill::ShellPolicy {
            top_thickness_mm: route.top_thickness_mm,
            bottom_thickness_mm: route.bottom_thickness_mm,
            accuracy: route.accuracy.clone(),
        },
        &mut budget,
    )
    .unwrap();
    let bottom = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[0],
        &surfaces.layers[0].bottom,
        fill::FillKind::Bottom,
        &features,
        &route.fill(0),
        &mut budget,
    )
    .unwrap();
    let prior = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[1],
        &surfaces.layers[1].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &route.fill(1),
        &mut budget,
    )
    .unwrap();
    let (candidate, evidence) = fill::fill_prior_aligned_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[2],
        &surfaces.layers[2].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &route.fill(2),
        &prior,
        &mut budget,
    )
    .unwrap();
    assert_eq!(evidence.requested_reference_fraction, 0.25);
    assert_eq!(evidence.original_axis, fill::Axis::X);
    assert_eq!(evidence.selected_axis, fill::Axis::Y);
    assert_eq!(evidence.selected_phase_mm, prior.policy.phase_mm);
    assert_eq!(
        evidence.selected_lattice_phase_mm,
        candidate.actual_phase_mm
    );
    assert_eq!(evidence.path_count, candidate.paths.len());
    assert!(!candidate.paths.is_empty());
    assert_eq!(
        evidence.desired_volume_mm3,
        candidate.volumes.desired_mm3.unwrap()
    );
    assert_eq!(
        evidence.actual_intended_volume_ratio,
        candidate
            .sparse_lattice
            .as_ref()
            .unwrap()
            .finite_target_intended_volume_ratio
    );
    assert_eq!(candidate.target.regions, surfaces.layers[2].sparse.regions);
    let mut paths = std::collections::BTreeMap::new();
    for wall in walls.layers.iter().filter(|wall| wall.slab.index <= 2) {
        for (id, path) in &wall.paths {
            assert!(paths.insert(id.clone(), path.clone()).is_none());
        }
    }
    for product in [&bottom, &prior, &candidate] {
        for path in &product.paths {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
    }
    let selected = candidate
        .paths
        .iter()
        .map(|path| path.id.clone())
        .collect::<Vec<_>>();
    let plan = d::DepositionPlan::new(&frozen, paths.clone(), vec![], &route.limits).unwrap();
    let report = f::classify(
        &plan,
        &selected,
        &route.accuracy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    assert_eq!(report.models.len(), selected.len());
    assert!(report.models.iter().all(|model| matches!(
        &model.classification,
        f::FoundationClass::SelfSupported { .. }
    )));

    // Remove one real prior row, leaving the selected current row unchanged.
    // The producer's alignment evidence supplies no eligibility on its own.
    let current = &candidate.paths[0];
    let predecessor = prior
        .paths
        .iter()
        .find(|path| path.points[0].0[0] == current.points[0].0[0])
        .expect("source-derived aligned predecessor");
    let mut missing = paths.clone();
    assert!(missing.remove(&predecessor.id).is_some());
    let missing_plan = d::DepositionPlan::new(&frozen, missing, vec![], &route.limits).unwrap();
    let missing_report = f::classify(
        &missing_plan,
        std::slice::from_ref(&current.id),
        &route.accuracy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    assert!(matches!(
        &missing_report.models[0].classification,
        f::FoundationClass::Unsupported { code, .. }
            if code == "insufficient_proved_local_width_overlap"
    ));

    // Reconstruct the same selected layout through source-bound purpose replay.
    // The predecessor hash alone grants nothing: replay must regenerate its
    // entire recipe and find every original predecessor path in this intent.
    let wall_policy = route.walls();
    let shell = fill::ShellPolicy {
        top_thickness_mm: route.top_thickness_mm,
        bottom_thickness_mm: route.bottom_thickness_mm,
        accuracy: route.accuracy.clone(),
    };
    let mut recipes = walls
        .layers
        .iter()
        .filter(|wall| wall.slab.index <= 2)
        .map(|wall| {
            d::NativeGenerationRecipe::walls(wall.object_id.clone(), wall.slab.index, &wall_policy)
        })
        .collect::<Vec<_>>();
    for product in [&bottom, &prior, &candidate] {
        let mut recipe = d::NativeGenerationRecipe::fill(
            product.object_id.clone(),
            product.slab.index,
            &wall_policy,
            product.target.clone(),
            product.kind,
            &product.policy,
            &shell,
            route.solid,
        );
        if matches!(product.kind, fill::FillKind::Sparse { .. }) {
            recipe = recipe.with_profile_sparse_lattice().unwrap();
        }
        if product.slab.index == candidate.slab.index {
            recipe = recipe
                .with_prior_aligned_sparse(&evidence, &route.fill(2))
                .unwrap();
        }
        recipes.push(recipe);
    }
    let mut declared = Vec::new();
    let mut recipe_index = 0;
    for wall in walls.layers.iter().filter(|wall| wall.slab.index <= 2) {
        declared.extend(declare_walls(recipe_index, wall));
        recipe_index += 1;
    }
    for product in [&bottom, &prior, &candidate] {
        declared.extend(declare_fill(recipe_index, product));
        recipe_index += 1;
    }
    assert_eq!(recipe_index, recipes.len());
    let mut purpose_budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let bound = plan
        .with_purposes(&recipes, &declared, &route.limits, &mut purpose_budget)
        .unwrap();
    let purposes = bound.purposes.as_ref().unwrap();
    for path in &candidate.paths {
        assert!(purposes.paths.contains_key(&path.id));
    }
    // An intent without the declared predecessor cannot carry its declaration.
    let mut missing_budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let missing_error = missing_plan
        .with_purposes(&recipes, &declared, &route.limits, &mut missing_budget)
        .err()
        .expect("missing actual predecessor path cannot bind purpose");
    assert_eq!(missing_error.code, "purpose_path_missing");

    // Regenerate an actual different-phase prior product. A stale path ID or
    // hand-shifted segment would test identity admission, not local support.
    let quantizer = p::Quantizer::new(&route.accuracy).unwrap();
    let gap = quantizer.mm(quantizer
        .tick(prior.actual_spacing_mm.unwrap() / 2.)
        .unwrap());
    let mut shifted_policy = route.fill(1);
    shifted_policy.phase_mm += gap;
    let shifted_prior = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[1],
        &surfaces.layers[1].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &shifted_policy,
        &mut budget,
    )
    .unwrap();
    assert_ne!(
        shifted_prior.path_geometry_sha256,
        prior.path_geometry_sha256
    );
    let current_x = quantizer.tick(current.points[0].0[0]).unwrap();
    let shift_ticks = quantizer.tick(gap).unwrap();
    assert_eq!(
        current_x,
        quantizer.tick(predecessor.points[0].0[0]).unwrap()
    );
    assert!(
        shifted_prior.paths.iter().any(|path| {
            quantizer.tick(path.points[0].0[0]).unwrap() == current_x + shift_ticks
        })
    );
    let nearest_prior_ticks = shifted_prior
        .paths
        .iter()
        .map(|path| {
            quantizer
                .tick(path.points[0].0[0])
                .unwrap()
                .abs_diff(current_x)
        })
        .min()
        .unwrap();
    let nominal_capsule_reach_ticks = quantizer
        .tick((current.bead.width_mm + shifted_prior.paths[0].bead.width_mm) / 2.)
        .unwrap() as u64;
    assert!(nearest_prior_ticks > nominal_capsule_reach_ticks);
    let mut gapped = paths;
    for path in &prior.paths {
        assert!(gapped.remove(&path.id).is_some());
    }
    for path in &shifted_prior.paths {
        assert!(gapped.insert(path.id.clone(), path.clone()).is_none());
    }
    let gapped_plan = d::DepositionPlan::new(&frozen, gapped, vec![], &route.limits).unwrap();
    let gap_report = f::classify(
        &gapped_plan,
        std::slice::from_ref(&current.id),
        &route.accuracy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    assert!(matches!(
        &gap_report.models[0].classification,
        f::FoundationClass::Unsupported { code, .. }
            if code == "insufficient_proved_local_width_overlap"
    ));
    drop(temp);
}

#[test]
fn complete_holed_plate_wider_sparse_material_funds_a_real_local_top_bridge() {
    let (temp, frozen) = holed_variable_plate_source();
    let mut route = policy();
    route.solid = false;
    route.sparse_fraction = 0.25;
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let sections = p::section_plan(&frozen, &route.accuracy, &mut budget).unwrap();
    let walls = walls::generate_walls(
        &frozen,
        &sections,
        &route.walls(),
        &route.limits,
        &mut budget,
    )
    .unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &route.limits).unwrap();
    let inputs = sections.objects[0]
        .iter()
        .map(|section| fill::LayerInput {
            section,
            walls: walls
                .layers
                .iter()
                .find(|wall| wall.object_id == section.object.id && wall.slab == section.slab)
                .unwrap(),
        })
        .collect::<Vec<_>>();
    let surfaces = fill::classify_surfaces(
        &inputs,
        &fill::ShellPolicy {
            top_thickness_mm: route.top_thickness_mm,
            bottom_thickness_mm: route.bottom_thickness_mm,
            accuracy: route.accuracy.clone(),
        },
        &mut budget,
    )
    .unwrap();
    let bottom = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[0],
        &surfaces.layers[0].bottom,
        fill::FillKind::Bottom,
        &features,
        &route.fill(0),
        &mut budget,
    )
    .unwrap();
    let prior = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[1],
        &surfaces.layers[1].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &route.fill(1),
        &mut budget,
    )
    .unwrap();
    let (wider, choice) = fill::fill_top_anchor_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[2],
        &surfaces.layers[2].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &route.fill(2),
        &prior,
        0.64,
        &mut budget,
    )
    .unwrap();
    assert_eq!(choice.requested_reference_fraction, 0.25);
    assert_eq!(choice.requested_width_mm, 0.42);
    assert_eq!(choice.selected_width_mm, 0.64);
    assert!(choice.selected_reference_fraction > 0.25);
    assert_eq!(
        choice.selected_pitch_ticks,
        prior.sparse_lattice.as_ref().unwrap().pitch_ticks.unwrap()
    );
    assert_eq!(choice.selected_lattice_phase_mm, prior.actual_phase_mm);
    assert_eq!(choice.selected_axis, fill::Axis::Y);
    assert!(choice.added_desired_volume_mm3 > 0.);
    assert!(
        (choice.selected_desired_volume_mm3
            - choice.ordinary_desired_volume_mm3
            - choice.added_desired_volume_mm3)
            .abs()
            < 1e-10
    );
    assert_eq!(
        wider.volumes.desired_mm3,
        Some(choice.selected_desired_volume_mm3)
    );
    assert!(wider.excess.regions.is_empty());
    assert_eq!(wider.target.regions, surfaces.layers[2].sparse.regions);

    let q = p::Quantizer::new(&route.accuracy).unwrap();
    let source = &inputs[2].section.polygons;
    let holes = source
        .regions
        .iter()
        .flat_map(|region| &region.holes)
        .collect::<Vec<_>>();
    assert_eq!(
        holes.len(),
        1,
        "the complete authored source has one aperture"
    );
    let enclosed = p::PolygonSet::from_rings(
        vec![p::Ring {
            points: holes[0].points.iter().rev().copied().collect(),
        }],
        &route.accuracy,
        &mut budget,
    )
    .unwrap();
    let hole = enclosed
        .boolean(
            source,
            p::BooleanOp::Difference,
            &route.accuracy,
            &mut budget,
        )
        .unwrap()
        .polygons;
    assert!(!hole.regions.is_empty());
    assert!(
        wider
            .coverage
            .boolean(
                &hole,
                p::BooleanOp::Intersection,
                &route.accuracy,
                &mut budget
            )
            .unwrap()
            .polygons
            .regions
            .is_empty()
    );

    // Entire source and all actual predecessor material stay present. The
    // native prior-only foundation checker, rather than this width choice,
    // determines whether every new wider row is rooted.
    let mut paths = std::collections::BTreeMap::new();
    for wall in walls.layers.iter().filter(|wall| wall.slab.index <= 2) {
        for (id, path) in &wall.paths {
            assert!(paths.insert(id.clone(), path.clone()).is_none());
        }
    }
    for product in [&bottom, &prior, &wider] {
        for path in &product.paths {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
    }
    let intent = d::DepositionPlan::new(&frozen, paths.clone(), vec![], &route.limits).unwrap();
    let all_ids = intent.paths.keys().cloned().collect::<Vec<_>>();
    let report = f::classify(
        &intent,
        &all_ids,
        &route.accuracy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    for path in &wider.paths {
        assert!(report.models.iter().any(|model| model.path_id == path.id
            && matches!(
                &model.classification,
                f::FoundationClass::SelfSupported { .. }
            )));
    }

    // Derive a local top target from two long, source-generated right-hand
    // anchor rows. This is a source-contained subset of the unchanged entire
    // top domain; it does not claim the remaining top is founded.
    let mut long_rows = wider
        .paths
        .iter()
        .filter_map(|path| {
            let first = path.points.first()?;
            let last = path.points.last()?;
            (first.0[0] == last.0[0] && (last.0[1] - first.0[1]).abs() > 4.).then_some((
                first.0[0],
                first.0[1].min(last.0[1]),
                first.0[1].max(last.0[1]),
                path,
            ))
        })
        .collect::<Vec<_>>();
    assert!(
        long_rows.len() >= 2,
        "two actual long predecessor ribs are required"
    );
    long_rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let left = long_rows[long_rows.len() - 2];
    let right = long_rows[long_rows.len() - 1];
    let d = q.mm(inputs[3].section.slab.top - inputs[3].section.slab.bottom);
    assert_eq!(d, 0.2);
    assert_eq!(left.3.bead.width_mm, choice.selected_width_mm);
    assert_eq!(right.3.bead.width_mm, choice.selected_width_mm);
    // The bridge producer insets its target by r + original accuracy. End
    // each target at the actual outer bead edge: the resulting centre end is
    // 0.005 mm inside the rib's radius-eroded full-footprint interval. The
    // independent witness below still has to prove at least 2d of anchor.
    let x0 = left.0 - left.3.bead.width_mm / 2.;
    let x1 = right.0 + right.3.bead.width_mm / 2.;
    let y0 = left.1.max(right.1) + 2. * d;
    let y1 = left.2.min(right.2) - 2. * d;
    assert!(y1 > y0);
    let local_top = p::PolygonSet::from_rings(
        vec![p::Ring {
            points: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
                .into_iter()
                .map(|xy| q.point(xy).unwrap())
                .collect(),
        }],
        &route.accuracy,
        &mut budget,
    )
    .unwrap();
    assert!(
        local_top
            .boolean(
                &surfaces.layers[3].top,
                p::BooleanOp::Difference,
                &route.accuracy,
                &mut budget
            )
            .unwrap()
            .polygons
            .regions
            .is_empty()
    );
    let bridge_policy = fill::BridgePolicy {
        diameter_mm: d,
        nozzle_diameter_mm: route.nozzle_diameter_mm,
        spacing_mm: d,
        phase_mm: y0 + d,
        arc_tolerance_mm: route.arc_tolerance_mm,
        tool: route.tool,
        accuracy: route.accuracy.clone(),
    };
    let bridge = fill::generate_bridges(
        &intent,
        &report,
        &inputs[3].section.object.id,
        inputs[3].section.slab.index,
        &local_top,
        &bridge_policy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    assert!(
        !bridge.paths.is_empty(),
        "actual wider rows must fund a native anchored top row"
    );
    assert_eq!(bridge.paths.len(), bridge.witnesses.len());
    for witness in &bridge.witnesses {
        for anchor in &witness.anchors {
            let span = (anchor.full_footprint_interval_mm[1][0]
                - anchor.full_footprint_interval_mm[0][0])
                .hypot(
                    anchor.full_footprint_interval_mm[1][1]
                        - anchor.full_footprint_interval_mm[0][1],
                );
            assert!(span >= 2. * d);
        }
    }

    // Removing the actual right root leaves geometry and source unchanged but
    // must remove the local accepted bridge; no mesh/same-layer credit exists.
    let mut missing = paths;
    assert!(missing.remove(&right.3.id).is_some());
    let missing_intent = d::DepositionPlan::new(&frozen, missing, vec![], &route.limits).unwrap();
    let missing_ids = missing_intent.paths.keys().cloned().collect::<Vec<_>>();
    let missing_report = f::classify(
        &missing_intent,
        &missing_ids,
        &route.accuracy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    let refused = fill::generate_bridges(
        &missing_intent,
        &missing_report,
        &inputs[3].section.object.id,
        inputs[3].section.slab.index,
        &local_top,
        &bridge_policy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    assert!(refused.paths.is_empty());
    assert!(
        refused
            .attempts
            .iter()
            .all(|attempt| attempt.accepted_rows == 0)
    );
    assert!(
        refused
            .attempts
            .iter()
            .flat_map(|attempt| &attempt.unsupported)
            .any(|failure| failure.code == "missing_rooted_anchor")
    );
    drop(temp);
}

#[test]
fn complete_holed_top_candidate_keeps_real_bridge_and_all_unresolved_remainder() {
    let (temp, frozen) = holed_variable_plate_source();
    let mut route = policy();
    route.solid = false;
    route.sparse_fraction = 0.25;
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let sections = p::section_plan(&frozen, &route.accuracy, &mut budget).unwrap();
    let walls = walls::generate_walls(
        &frozen,
        &sections,
        &route.walls(),
        &route.limits,
        &mut budget,
    )
    .unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &route.limits).unwrap();
    let inputs = sections.objects[0]
        .iter()
        .map(|section| fill::LayerInput {
            section,
            walls: walls
                .layers
                .iter()
                .find(|wall| wall.object_id == section.object.id && wall.slab == section.slab)
                .unwrap(),
        })
        .collect::<Vec<_>>();
    let shell = fill::ShellPolicy {
        top_thickness_mm: route.top_thickness_mm,
        bottom_thickness_mm: route.bottom_thickness_mm,
        accuracy: route.accuracy.clone(),
    };
    let surfaces = fill::classify_surfaces(&inputs, &shell, &mut budget).unwrap();
    let bottom = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[0],
        &surfaces.layers[0].bottom,
        fill::FillKind::Bottom,
        &features,
        &route.fill(0),
        &mut budget,
    )
    .unwrap();
    let prior = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[1],
        &surfaces.layers[1].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &route.fill(1),
        &mut budget,
    )
    .unwrap();
    let (wider, choice) = fill::fill_top_anchor_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        inputs[2],
        &surfaces.layers[2].sparse,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features,
        &route.fill(2),
        &prior,
        0.64,
        &mut budget,
    )
    .unwrap();
    assert_eq!(choice.requested_reference_fraction, 0.25);
    assert!(choice.selected_reference_fraction > choice.requested_reference_fraction);
    assert!(choice.added_desired_volume_mm3 > 0.);
    let mut paths = std::collections::BTreeMap::new();
    for wall in walls.layers.iter().filter(|wall| wall.slab.index <= 2) {
        for (id, path) in &wall.paths {
            assert!(paths.insert(id.clone(), path.clone()).is_none());
        }
    }
    for product in [&bottom, &prior, &wider] {
        for path in &product.paths {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
    }
    let previous = d::DepositionPlan::new(&frozen, paths.clone(), vec![], &route.limits).unwrap();
    let ids = previous.paths.keys().cloned().collect::<Vec<_>>();
    let roots = f::classify(&previous, &ids, &route.accuracy, &route.limits, &mut budget).unwrap();
    assert!(wider.paths.iter().all(|path| {
        roots.model_roots.iter().any(|root| {
            root.path_id == path.id
                && matches!(&root.root, f::ModelRoot::PriorModelDeposition { .. })
        })
    }));
    let q = p::Quantizer::new(&route.accuracy).unwrap();
    let top_diameter = q.mm(inputs[3].section.slab.top - inputs[3].section.slab.bottom);
    let bridge_policy = fill::BridgePolicy {
        diameter_mm: top_diameter,
        nozzle_diameter_mm: route.nozzle_diameter_mm,
        spacing_mm: top_diameter,
        phase_mm: route.fill_phase_mm,
        arc_tolerance_mm: route.arc_tolerance_mm,
        tool: route.tool,
        accuracy: route.accuracy.clone(),
    };
    let frozen_material = &frozen.request().declaration().material;
    let material_bytes = fs::read(&frozen_material.profile.path).unwrap();
    assert_eq!(
        evidence::digest_bytes(&material_bytes),
        frozen_material.profile.sha256
    );
    let material_profile: Value = serde_json::from_slice(&material_bytes).unwrap();
    assert_eq!(
        material_profile["filament_extruder_compatibility"],
        json!(["0"])
    );
    assert_eq!(route.tool, 0);
    assert!(!wider.paths.is_empty());
    for path in &wider.paths {
        assert_eq!(path.material_id, frozen_material.id);
        assert_eq!(path.tool, route.tool);
        assert_eq!(previous.paths.get(&path.id), Some(path));
    }
    let top_policy = route.fill(3);
    assert_eq!(bridge_policy.tool, top_policy.tool);
    let mut mismatch_budget =
        p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let mut wrong_bridge = bridge_policy.clone();
    wrong_bridge.tool = route.tool + 1;
    assert_eq!(
        fill::generate_top_cover_candidate(
            &frozen,
            p::SectionPolicy::Profile,
            &inputs,
            &shell,
            &previous,
            &roots,
            &wider,
            &choice,
            &wrong_bridge,
            &top_policy,
            &route.limits,
            &mut mismatch_budget,
        )
        .unwrap_err()
        .code,
        "top_cover_tool"
    );
    let mut wrong_top = top_policy.clone();
    wrong_top.tool = route.tool + 1;
    assert_eq!(
        fill::generate_top_cover_candidate(
            &frozen,
            p::SectionPolicy::Profile,
            &inputs,
            &shell,
            &previous,
            &roots,
            &wider,
            &choice,
            &bridge_policy,
            &wrong_top,
            &route.limits,
            &mut mismatch_budget,
        )
        .unwrap_err()
        .code,
        "top_cover_tool"
    );
    assert_eq!(
        fill::generate_top_cover_candidate(
            &frozen,
            p::SectionPolicy::Profile,
            &inputs,
            &shell,
            &previous,
            &roots,
            &wider,
            &choice,
            &wrong_bridge,
            &wrong_top,
            &route.limits,
            &mut mismatch_budget,
        )
        .unwrap_err()
        .code,
        "top_cover_tool",
        "equal caller tools still cannot override the actual selected prior tool"
    );
    let candidate = fill::generate_top_cover_candidate(
        &frozen,
        p::SectionPolicy::Profile,
        &inputs,
        &shell,
        &previous,
        &roots,
        &wider,
        &choice,
        &bridge_policy,
        &top_policy,
        &route.limits,
        &mut budget,
    )
    .unwrap();
    let ordinary_material_balance = candidate
        .ordinary_fills
        .iter()
        .enumerate()
        .filter_map(|(region, fill)| {
            fill.general_solid.as_ref().map(|general| {
                (
                    region,
                    general.ownership_after_construction_volume_difference_mm3,
                    general.ownership_numeric_volume_bound_mm3,
                )
            })
        })
        .collect::<Vec<_>>();
    eprintln!(
        "full_top_observation corridors={} complete_nominal_rooted_top={} ordinary_paths={} unsupported_paths={} uncommanded_regions={} uncommanded_area_mm2={} unqualified_regions={} unqualified_area_mm2={} ordinary_material_delta_bound_mm3={ordinary_material_balance:?} additional_sparse_desired_mm3={} new_top_desired_mm3={}",
        candidate.corridors.len(),
        candidate.complete_nominal_rooted_top,
        candidate
            .ordinary_fills
            .iter()
            .map(|fill| fill.paths.len())
            .sum::<usize>(),
        candidate.unsupported_top_paths.len(),
        candidate.uncommanded_top.regions.len(),
        candidate.uncommanded_top.area_mm2(&route.accuracy).unwrap(),
        candidate.unqualified_top.regions.len(),
        candidate.unqualified_top.area_mm2(&route.accuracy).unwrap(),
        candidate.additional_sparse_desired_volume_mm3,
        candidate.new_top_desired_volume_mm3,
    );
    // Short actual rooted ribs permit multiple material-safe source-derived
    // bays without commanding duplicate contours in narrow channels.
    assert!(
        candidate.corridors.len() >= 2,
        "unchanged complete source must yield two disjoint rooted corridors"
    );
    assert!(candidate
        .skipped_corridors
        .iter()
        .any(|skip| skip.reason == "narrow_ordinary_channel"));
    if let Some(path) = std::env::var_os("FSLICER_TOP_DIAGNOSTIC_PATH") {
        let output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(PathBuf::from(path))
            .unwrap();
        serde_json::to_writer(
            output,
            &json!({
                "candidate": &candidate,
                "previous": &previous,
                "wider": &wider,
                "source_geometry": &candidate.full_top_target,
            }),
        )
        .unwrap();
    }
    assert!(candidate.corridors.iter().all(|corridor| {
        corridor
            .bridge
            .paths
            .iter()
            .chain(&corridor.bridge.junction_paths)
            .all(|path| path.tool == route.tool && path.material_id == frozen_material.id)
    }));
    assert!(
        candidate
            .ordinary_fills
            .iter()
            .flat_map(|fill| &fill.paths)
            .all(|path| { path.tool == route.tool && path.material_id == frozen_material.id })
    );
    assert_eq!(
        candidate.full_top_target.regions,
        surfaces.layers[3].top.regions
    );
    assert_eq!(candidate.requested_sparse_fraction, 0.25);
    assert_eq!(candidate.selected_sparse_width_mm, 0.64);
    assert_eq!(candidate.requested_bridge_phase_mm, route.fill_phase_mm);
    assert_eq!(
        candidate.additional_sparse_desired_volume_mm3,
        choice.added_desired_volume_mm3
    );
    assert!(candidate.missing_selected_prior_paths.is_empty());
    assert!(candidate.unrooted_selected_prior_paths.is_empty());
    assert!(!candidate.ordinary_target.regions.is_empty());
    assert_eq!(
        candidate.ordinary_target.regions.len(),
        candidate.ordinary_fills.len()
    );
    assert!(candidate
        .ordinary_fills
        .iter()
        .any(|fill| fill.general_solid.is_some() && !fill.paths.is_empty()));
    for (region, fill) in candidate.ordinary_fills.iter().enumerate() {
        let retained = candidate
            .ordinary_target
            .select_region(region, &route.accuracy, &mut budget)
            .unwrap();
        assert_eq!(fill.target.regions, retained.regions);
        assert!(fill.paths.is_empty() || fill.general_solid.is_some() || fill.solid_cells.is_some());
        let mut geometric_volume_mm3 = 0.;
        for path in &fill.paths {
            assert_eq!(path.stratum.top_z_mm, q.mm(inputs[3].section.slab.top));
            assert_eq!(path.stratum.height_mm, top_diameter);
            assert_eq!(path.bead.height_mm, top_diameter);
            assert!(path.bead.width_mm.is_finite());
            assert!(path.bead.width_mm >= route.nozzle_diameter_mm);
            assert!(path.bead.width_mm >= path.bead.height_mm);
            assert!(matches!(&path.bead.cross_section, d::CrossSection::RoundedRectangle));
            assert!(path.points.len() >= 2);
            assert!(path
                .points
                .iter()
                .all(|point| point.0[2] == path.stratum.top_z_mm));
            let length_mm: f64 = path
                .points
                .windows(2)
                .map(|segment| {
                    let a = segment[0].0;
                    let z = segment[1].0;
                    (z[0] - a[0]).hypot(z[1] - a[1]).hypot(z[2] - a[2])
                })
                .sum();
            assert!(length_mm.is_finite() && length_mm > 0.);
            let height = path.bead.height_mm;
            let width = path.bead.width_mm;
            let area_mm2 = height * (width - height) + std::f64::consts::PI * height * height / 4.;
            let actual_volume_mm3 = length_mm * area_mm2;
            assert!(
                (path.desired_volume_mm3 - actual_volume_mm3).abs()
                    <= 256. * f64::EPSILON * actual_volume_mm3.abs().max(1.),
                "each ordinary path must account for its actual polyline and bead"
            );
            geometric_volume_mm3 += actual_volume_mm3;
        }
        assert!(
            (fill.volumes.desired_mm3.unwrap() - geometric_volume_mm3).abs()
                <= 256. * f64::EPSILON * geometric_volume_mm3.abs().max(1.),
            "ordinary fill total must match actual polyline geometry"
        );
        if let Some(general) = &fill.general_solid {
            assert!(
                general.material_allocation_resolved,
                "actual ordinary contour and row paths must fund their retained target"
            );
            assert_eq!(general.allocations.len(), fill.paths.len());
            let desired: f64 = fill.paths.iter().map(|path| path.desired_volume_mm3).sum();
            assert!(
                (desired - geometric_volume_mm3).abs()
                    <= 256. * f64::EPSILON * geometric_volume_mm3.abs().max(1.),
                "path-intended volume must match independently measured geometry"
            );
            assert!(
                (geometric_volume_mm3 - general.intended_volume_mm3).abs()
                    <= 256. * f64::EPSILON * geometric_volume_mm3.abs().max(1.),
                "geometric path volume and complete ordinary allocation must reconcile"
            );
        }
    }
    let mut extended_rows = 0;
    for fill in &candidate.ordinary_fills {
        if let Some(general) = &fill.general_solid {
            for allocation in &general.allocations {
                if let Some(owner) = &allocation.ownership {
                    if let Some(core) = owner.extended_core_span_ticks {
                        assert!(
                            owner.translated_from_span_ticks.is_none(),
                            "a longer row cannot claim a fixed-length translation"
                        );
                        let fill::GeneralPathKind::ClippedRow { row_tick } = allocation.kind else {
                            panic!("only an actual clipped row may claim an extended core");
                        };
                        let path = &fill.paths[allocation.path_index];
                        assert_eq!(path.points.len(), 2);
                        let first = path.points[0].0;
                        let last = path.points[1].0;
                        assert_eq!(q.tick(first[0]).unwrap(), row_tick);
                        assert_eq!(q.tick(last[0]).unwrap(), row_tick);
                        assert_eq!(core[0][0], row_tick);
                        assert_eq!(core[1][0], row_tick);
                        let actual = [q.tick(first[1]).unwrap(), q.tick(last[1]).unwrap()];
                        let actual_lo = actual[0].min(actual[1]);
                        let actual_hi = actual[0].max(actual[1]);
                        let core_lo = core[0][1].min(core[1][1]);
                        let core_hi = core[0][1].max(core[1][1]);
                        assert!(actual_lo <= core_lo && core_hi <= actual_hi);
                        assert!(actual_hi - actual_lo > core_hi - core_lo);
                        assert!(owner.bounds_ticks[0][0] <= row_tick);
                        assert!(row_tick <= owner.bounds_ticks[1][0]);
                        assert!(owner.bounds_ticks[0][1] <= actual_lo);
                        assert!(actual_hi <= owner.bounds_ticks[1][1]);
                        let funded_area_mm2 = owner.flow_spacing_mm * q.mm(actual_hi - actual_lo);
                        assert!(
                            (owner.area_mm2 - funded_area_mm2).abs()
                                <= 256. * f64::EPSILON * funded_area_mm2.abs().max(1.),
                            "extended row must debit its actual length inside its own cell"
                        );
                        extended_rows += 1;
                    }
                }
            }
        }
    }
    assert!(extended_rows > 0, "whole source must exercise an admitted longer row");
    let mut independent_bridge_target = p::PolygonSet::empty();
    independent_bridge_target.quantum_mm = route.accuracy.quantum_mm;
    let mut independent_bridge_coverage = p::PolygonSet::empty();
    independent_bridge_coverage.quantum_mm = route.accuracy.quantum_mm;
    let mut corridor_pairs = std::collections::BTreeSet::new();
    for (corridor_index, corridor) in candidate.corridors.iter().enumerate() {
        assert!(corridor_pairs.insert(corridor.prior_rib_ids.clone()));
        let bridge = &corridor.bridge;
        assert!(
            !bridge.paths.is_empty(),
            "each corridor has real rooted rows"
        );
        assert_eq!(bridge.selected_axis, fill::Axis::X);
        assert_eq!(bridge.paths.len(), bridge.witnesses.len());
        assert!(bridge.process_pending);
        assert_eq!(
            bridge.desired_volume_mm3,
            bridge
                .paths
                .iter()
                .chain(&bridge.junction_paths)
                .map(|path| path.desired_volume_mm3)
                .sum::<f64>()
        );
        let target_y0 = bridge
            .target
            .regions
            .iter()
            .flat_map(|region| &region.outer.points)
            .map(|point| point.y)
            .min()
            .unwrap();
        let centre_inset_tick = q
            .tick(top_diameter / 2. + route.accuracy.max_boundary_error_mm)
            .unwrap();
        let first_centre_tick = target_y0 + centre_inset_tick + 1;
        // This actual source-derived bay is rectangular. The bridge clips each
        // row into its radius-plus-accuracy inset; the full rooted ribs span
        // the resulting open Y interval and provide constant X anchors.
        assert_eq!(bridge.target.regions.len(), 1);
        assert!(bridge.target.regions[0].holes.is_empty());
        let ring = &bridge.target.regions[0].outer.points;
        assert_eq!(ring.len(), 4);
        let x0 = ring.iter().map(|point| point.x).min().unwrap();
        let x1 = ring.iter().map(|point| point.x).max().unwrap();
        let y1 = ring.iter().map(|point| point.y).max().unwrap();
        assert!(ring.iter().all(|point| {
            (point.x == x0 || point.x == x1) && (point.y == target_y0 || point.y == y1)
        }));
        let last_centre_tick = y1 - centre_inset_tick - 1;
        let pitch_tick = q.tick(bridge.policy.spacing_mm).unwrap();
        assert!(pitch_tick > 0 && last_centre_tick >= first_centre_tick);
        let maximum_rows =
            usize::try_from((last_centre_tick - first_centre_tick) / pitch_tick + 1).unwrap();
        for rib_id in &corridor.prior_rib_ids {
            let rib = &previous.paths[rib_id];
            assert_eq!(rib.points.len(), 2);
            let rib_y0 = q.tick(rib.points[0].0[1]).unwrap();
            let rib_y1 = q.tick(rib.points[1].0[1]).unwrap();
            let radius_tick = q.tick(top_diameter / 2.).unwrap();
            assert!(rib_y0.min(rib_y1) + radius_tick <= first_centre_tick);
            assert!(last_centre_tick <= rib_y0.max(rib_y1) - radius_tick);
            assert!(rib.bead.width_mm - top_diameter >= 2. * top_diameter);
        }
        assert_eq!(q.tick(bridge.policy.phase_mm).unwrap(), first_centre_tick);
        assert_ne!(bridge.policy.phase_mm, candidate.requested_bridge_phase_mm);
        assert!(bridge.excess.regions.is_empty());
        let mut replay_budget =
            p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let replay = fill::generate_bridges(
            &previous,
            &roots,
            &inputs[3].section.object.id,
            inputs[3].section.slab.index,
            &bridge.target,
            &bridge.policy,
            &route.limits,
            &mut replay_budget,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&replay).unwrap(),
            serde_json::to_value(bridge).unwrap()
        );
        // Compare the old one-diameter phase against the independent maximum
        // for this exact clipped interval, not an assumed strict row gain.
        let mut old_phase_policy = bridge.policy.clone();
        old_phase_policy.phase_mm = q.mm(target_y0 + q.tick(top_diameter).unwrap());
        let mut old_phase_budget =
            p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let old_phase = fill::generate_bridges(
            &previous,
            &roots,
            &inputs[3].section.object.id,
            inputs[3].section.slab.index,
            &bridge.target,
            &old_phase_policy,
            &route.limits,
            &mut old_phase_budget,
        )
        .unwrap();
        let old_phase_tick = q.tick(old_phase_policy.phase_mm).unwrap();
        assert!(old_phase_tick > first_centre_tick);
        assert!(old_phase_tick - first_centre_tick < pitch_tick);
        // ceil((open_lower - phase) / pitch), then floor((open_upper - phase) / pitch).
        let old_first_index = -(old_phase_tick - first_centre_tick).div_euclid(pitch_tick);
        let old_last_index = (last_centre_tick - old_phase_tick).div_euclid(pitch_tick);
        let old_expected_rows = if old_last_index >= old_first_index {
            usize::try_from(old_last_index - old_first_index + 1).unwrap()
        } else {
            0
        };
        assert!(old_expected_rows <= maximum_rows);
        let new_unfilled = bridge.unfilled.area_mm2(&route.accuracy).unwrap();
        let old_unfilled = old_phase.unfilled.area_mm2(&route.accuracy).unwrap();
        let expected_x0 = x0 + centre_inset_tick;
        let expected_x1 = x1 - centre_inset_tick;
        let row_length_mm = q.mm(expected_x1 - expected_x0);
        let row_volume_mm3 =
            row_length_mm * std::f64::consts::PI * top_diameter * top_diameter / 4.;
        for (result, expected_rows) in [(bridge, maximum_rows), (&old_phase, old_expected_rows)] {
            if expected_rows > 0 {
                assert_eq!(result.selected_axis, fill::Axis::X);
            }
            assert_eq!(result.paths.len(), expected_rows);
            assert_eq!(result.witnesses.len(), expected_rows);
            assert!(result.junction_paths.is_empty());
            assert!(result.excess.regions.is_empty());
            let phase_tick = q.tick(result.policy.phase_mm).unwrap();
            let first_index = -(phase_tick - first_centre_tick).div_euclid(pitch_tick);
            for (index, path) in result.paths.iter().enumerate() {
                assert_eq!(path.points.len(), 2);
                let y = phase_tick + (first_index + i64::try_from(index).unwrap()) * pitch_tick;
                assert!(first_centre_tick <= y && y <= last_centre_tick);
                assert_eq!(q.tick(path.points[0].0[0]).unwrap(), expected_x0);
                assert_eq!(q.tick(path.points[1].0[0]).unwrap(), expected_x1);
                assert_eq!(q.tick(path.points[0].0[1]).unwrap(), y);
                assert_eq!(q.tick(path.points[1].0[1]).unwrap(), y);
            }
            let expected_volume_mm3 = expected_rows as f64 * row_volume_mm3;
            assert!(
                (result.desired_volume_mm3 - expected_volume_mm3).abs()
                    <= 256. * f64::EPSILON * expected_volume_mm3.abs().max(1.),
                "each circular row must debit its actual source-clipped length"
            );
        }
        let count_gain = maximum_rows - old_expected_rows;
        assert!(
            (bridge.desired_volume_mm3
                - old_phase.desired_volume_mm3
                - count_gain as f64 * row_volume_mm3)
                .abs()
                <= 256. * f64::EPSILON * (maximum_rows as f64 * row_volume_mm3).abs().max(1.)
        );
        let new_coverage = bridge.coverage.area_mm2(&route.accuracy).unwrap();
        let old_coverage = old_phase.coverage.area_mm2(&route.accuracy).unwrap();
        let swept_area_per_row = new_coverage / maximum_rows as f64;
        assert!(
            (old_coverage - old_expected_rows as f64 * swept_area_per_row).abs()
                <= 256. * f64::EPSILON * new_coverage.abs().max(1.),
            "constant source-clipped rows must change coverage by their derived count"
        );
        if count_gain == 0 {
            assert_eq!(new_coverage, old_coverage);
            assert_eq!(new_unfilled, old_unfilled);
        } else {
            assert!(new_coverage > old_coverage);
            assert!(new_unfilled < old_unfilled);
        }
        let target_area = bridge.target.area_mm2(&route.accuracy).unwrap();
        for (coverage, unfilled) in [(new_coverage, new_unfilled), (old_coverage, old_unfilled)] {
            assert!(
                (target_area - coverage - unfilled).abs()
                    <= 256. * f64::EPSILON * target_area.abs().max(1.),
                "exact deposited coverage and residual must partition the actual bay"
            );
        }
        if corridor_index == 0 && old_expected_rows > 0 {
            // Keep the real bay and predecessor, then shorten only its upper
            // source-derived edge. At this derived edge the old last centre
            // lies exactly on the excluded inset boundary; the new last
            // centre remains inside. No anchor, cap or bead policy changes.
            let old_last_tick = old_phase_tick + old_last_index * pitch_tick;
            let cut_top_tick = old_last_tick + centre_inset_tick;
            assert!(cut_top_tick < y1);
            let mut cut_points = ring.to_vec();
            for point in &mut cut_points {
                if point.y == y1 {
                    point.y = cut_top_tick;
                }
            }
            let mut cut_budget =
                p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
            let cut_target = p::PolygonSet::from_rings(
                vec![p::Ring { points: cut_points }],
                &route.accuracy,
                &mut cut_budget,
            )
            .unwrap();
            assert!(
                cut_target
                    .boolean(
                        &bridge.target,
                        p::BooleanOp::Difference,
                        &route.accuracy,
                        &mut cut_budget,
                    )
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty()
            );
            let mut new_cut_budget =
                p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
            let new_cut = fill::generate_bridges(
                &previous,
                &roots,
                &inputs[3].section.object.id,
                inputs[3].section.slab.index,
                &cut_target,
                &bridge.policy,
                &route.limits,
                &mut new_cut_budget,
            )
            .unwrap();
            let mut old_cut_budget =
                p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
            let old_cut = fill::generate_bridges(
                &previous,
                &roots,
                &inputs[3].section.object.id,
                inputs[3].section.slab.index,
                &cut_target,
                &old_phase_policy,
                &route.limits,
                &mut old_cut_budget,
            )
            .unwrap();
            for result in [&new_cut, &old_cut] {
                assert_eq!(result.selected_axis, fill::Axis::X);
                assert_eq!(result.paths.len(), result.witnesses.len());
                assert!(result.junction_paths.is_empty());
                assert!(result.excess.regions.is_empty());
                assert!(result.witnesses.iter().all(|witness| {
                    let a = &witness.anchors[0].supporting_paths;
                    let z = &witness.anchors[1].supporting_paths;
                    (a.contains(&corridor.prior_rib_ids[0])
                        && z.contains(&corridor.prior_rib_ids[1]))
                        || (a.contains(&corridor.prior_rib_ids[1])
                            && z.contains(&corridor.prior_rib_ids[0]))
                }));
            }
            assert_eq!(new_cut.paths.len(), old_expected_rows);
            assert_eq!(old_cut.paths.len() + 1, old_expected_rows);
            assert!(
                (new_cut.desired_volume_mm3 - old_cut.desired_volume_mm3 - row_volume_mm3).abs()
                    <= 256. * f64::EPSILON * row_volume_mm3.abs().max(1.)
            );
            assert!(
                new_cut.coverage.area_mm2(&route.accuracy).unwrap()
                    > old_cut.coverage.area_mm2(&route.accuracy).unwrap()
            );
            assert!(
                new_cut.unfilled.area_mm2(&route.accuracy).unwrap()
                    < old_cut.unfilled.area_mm2(&route.accuracy).unwrap()
            );
        }
        assert!(
            bridge
                .paths
                .iter()
                .any(|path| { q.tick(path.points[0].0[1]).unwrap() == first_centre_tick })
        );
        for witness in &bridge.witnesses {
            assert!(bridge.paths.iter().any(|path| path.id == witness.path_id));
            assert!(
                (witness.anchors[0]
                    .supporting_paths
                    .contains(&corridor.prior_rib_ids[0])
                    && witness.anchors[1]
                        .supporting_paths
                        .contains(&corridor.prior_rib_ids[1]))
                    || (witness.anchors[0]
                        .supporting_paths
                        .contains(&corridor.prior_rib_ids[1])
                        && witness.anchors[1]
                            .supporting_paths
                            .contains(&corridor.prior_rib_ids[0]))
            );
            for anchor in &witness.anchors {
                assert!(
                    anchor
                        .supporting_paths
                        .iter()
                        .all(|id| previous.paths.contains_key(id))
                );
                let dx = anchor.full_footprint_interval_mm[1][0]
                    - anchor.full_footprint_interval_mm[0][0];
                let dy = anchor.full_footprint_interval_mm[1][1]
                    - anchor.full_footprint_interval_mm[0][1];
                assert!(dx.hypot(dy) >= 2. * top_diameter);
            }
        }
        assert!(
            bridge
                .target
                .boolean(
                    &candidate.full_top_target,
                    p::BooleanOp::Difference,
                    &route.accuracy,
                    &mut budget
                )
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
        assert!(
            bridge
                .target
                .boolean(
                    &independent_bridge_target,
                    p::BooleanOp::Intersection,
                    &route.accuracy,
                    &mut budget
                )
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
        assert!(
            bridge
                .coverage
                .boolean(
                    &independent_bridge_coverage,
                    p::BooleanOp::Intersection,
                    &route.accuracy,
                    &mut budget
                )
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
        independent_bridge_target = independent_bridge_target
            .boolean(
                &bridge.target,
                p::BooleanOp::Union,
                &route.accuracy,
                &mut budget,
            )
            .unwrap()
            .polygons;
        independent_bridge_coverage = independent_bridge_coverage
            .boolean(
                &bridge.coverage,
                p::BooleanOp::Union,
                &route.accuracy,
                &mut budget,
            )
            .unwrap()
            .polygons;
    }
    for (a, z) in [
        (&independent_bridge_target, &candidate.bridge_target),
        (&candidate.bridge_target, &independent_bridge_target),
    ] {
        assert!(
            a.boolean(z, p::BooleanOp::Difference, &route.accuracy, &mut budget)
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    let full_hole = {
        let source = &inputs[3].section.polygons;
        let holes = source
            .regions
            .iter()
            .flat_map(|r| &r.holes)
            .collect::<Vec<_>>();
        assert_eq!(holes.len(), 1);
        let enclosed = p::PolygonSet::from_rings(
            vec![p::Ring {
                points: holes[0].points.iter().rev().copied().collect(),
            }],
            &route.accuracy,
            &mut budget,
        )
        .unwrap();
        enclosed
            .boolean(
                source,
                p::BooleanOp::Difference,
                &route.accuracy,
                &mut budget,
            )
            .unwrap()
            .polygons
    };
    assert!(!full_hole.regions.is_empty());
    assert!(
        candidate
            .generated_coverage
            .boolean(
                &full_hole,
                p::BooleanOp::Intersection,
                &route.accuracy,
                &mut budget
            )
            .unwrap()
            .polygons
            .regions
            .is_empty()
    );
    for corridor in &candidate.corridors {
        assert!(
            corridor
                .bridge
                .coverage
                .boolean(
                    &full_hole,
                    p::BooleanOp::Intersection,
                    &route.accuracy,
                    &mut budget
                )
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    let assembled = candidate
        .bridge_target
        .boolean(
            &candidate.ordinary_target,
            p::BooleanOp::Union,
            &route.accuracy,
            &mut budget,
        )
        .unwrap()
        .polygons;
    for (a, z) in [
        (&assembled, &candidate.full_top_target),
        (&candidate.full_top_target, &assembled),
    ] {
        assert!(
            a.boolean(z, p::BooleanOp::Difference, &route.accuracy, &mut budget)
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    assert!(
        candidate
            .bridge_target
            .boolean(
                &candidate.ordinary_target,
                p::BooleanOp::Intersection,
                &route.accuracy,
                &mut budget
            )
            .unwrap()
            .polygons
            .regions
            .is_empty()
    );
    let ordinary_volume: f64 = candidate
        .ordinary_fills
        .iter()
        .map(|fill| fill.volumes.desired_mm3.unwrap())
        .sum();
    assert!(ordinary_volume > 0.);
    let bridge_volume: f64 = candidate
        .corridors
        .iter()
        .map(|corridor| corridor.bridge.desired_volume_mm3)
        .sum();
    assert!(bridge_volume > 0.);
    assert_eq!(
        candidate.new_top_desired_volume_mm3,
        candidate
            .corridors
            .iter()
            .fold(ordinary_volume, |sum, corridor| {
                sum + corridor.bridge.desired_volume_mm3
            })
    );
    let mut actual_generated = independent_bridge_coverage.clone();
    for fill in &candidate.ordinary_fills {
        actual_generated = actual_generated
            .boolean(
                &fill.coverage,
                p::BooleanOp::Union,
                &route.accuracy,
                &mut budget,
            )
            .unwrap()
            .polygons;
    }
    for (a, z) in [
        (&actual_generated, &candidate.generated_coverage),
        (&candidate.generated_coverage, &actual_generated),
    ] {
        assert!(
            a.boolean(z, p::BooleanOp::Difference, &route.accuracy, &mut budget)
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    let independent_uncommanded = candidate
        .full_top_target
        .boolean(
            &actual_generated,
            p::BooleanOp::Difference,
            &route.accuracy,
            &mut budget,
        )
        .unwrap()
        .polygons;
    for (a, z) in [
        (&independent_uncommanded, &candidate.uncommanded_top),
        (&candidate.uncommanded_top, &independent_uncommanded),
    ] {
        assert!(
            a.boolean(z, p::BooleanOp::Difference, &route.accuracy, &mut budget)
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    let ordinary_roots = candidate
        .ordinary_foundation
        .as_ref()
        .expect("actual remaining top paths have a retained foundation report");
    let unsupported = ordinary_roots
        .models
        .iter()
        .filter(|row| {
            !matches!(
                &row.classification,
                f::FoundationClass::SelfSupported { .. }
            )
        })
        .map(|row| row.path_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(candidate.unsupported_top_paths, unsupported);
    let mut independently_qualified = independent_bridge_coverage.clone();
    for fill in &candidate.ordinary_fills {
        if fill
            .paths
            .iter()
            .all(|path| !unsupported.contains(&path.id))
        {
            independently_qualified = independently_qualified
                .boolean(
                    &fill.coverage,
                    p::BooleanOp::Union,
                    &route.accuracy,
                    &mut budget,
                )
                .unwrap()
                .polygons;
        }
    }
    let independent_unqualified = candidate
        .full_top_target
        .boolean(
            &independently_qualified,
            p::BooleanOp::Difference,
            &route.accuracy,
            &mut budget,
        )
        .unwrap()
        .polygons;
    for (a, z) in [
        (&independent_unqualified, &candidate.unqualified_top),
        (&candidate.unqualified_top, &independent_unqualified),
    ] {
        assert!(
            a.boolean(z, p::BooleanOp::Difference, &route.accuracy, &mut budget)
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
    }
    assert!(!candidate.complete_nominal_rooted_top);
    assert!(
        !candidate.unqualified_top.regions.is_empty()
            || candidate.ordinary_fills.iter().any(|fill| fill
                .issues
                .iter()
                .any(|issue| issue.code != "foundation_unclassified"))
    );

    // Remove each corridor's actual interior rooted rib in turn. The selected pair
    // must disappear without borrowing another bay or same-layer material;
    // independent pairs must retain their actual geometry.
    for removed_corridor in &candidate.corridors {
        let removed_id = &removed_corridor.prior_rib_ids[0];
        assert!(removed_corridor.bridge.witnesses.iter().any(|witness| {
            witness
                .anchors
                .iter()
                .any(|anchor| anchor.supporting_paths.contains(removed_id))
        }));
        let mut missing = paths.clone();
        assert!(missing.remove(removed_id).is_some());
        let missing_intent =
            d::DepositionPlan::new(&frozen, missing, vec![], &route.limits).unwrap();
        let missing_ids = missing_intent.paths.keys().cloned().collect::<Vec<_>>();
        let mut adverse_budget =
            p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let missing_roots = f::classify(
            &missing_intent,
            &missing_ids,
            &route.accuracy,
            &route.limits,
            &mut adverse_budget,
        )
        .unwrap();
        let mut bridge_adverse_budget =
            p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let geometric_refusal = fill::generate_bridges(
            &missing_intent,
            &missing_roots,
            &inputs[3].section.object.id,
            inputs[3].section.slab.index,
            &removed_corridor.bridge.target,
            &removed_corridor.bridge.policy,
            &route.limits,
            &mut bridge_adverse_budget,
        )
        .unwrap();
        assert!(geometric_refusal.paths.is_empty());
        assert!(
            geometric_refusal
                .attempts
                .iter()
                .all(|attempt| attempt.accepted_rows == 0)
        );
        assert!(
            geometric_refusal
                .attempts
                .iter()
                .flat_map(|attempt| &attempt.unsupported)
                .any(|failure| failure.code == "missing_rooted_anchor")
        );
        let refused = fill::generate_top_cover_candidate(
            &frozen,
            p::SectionPolicy::Profile,
            &inputs,
            &shell,
            &missing_intent,
            &missing_roots,
            &wider,
            &choice,
            &bridge_policy,
            &top_policy,
            &route.limits,
            &mut adverse_budget,
        )
        .unwrap();
        assert!(refused.missing_selected_prior_paths.contains(removed_id));
        assert!(
            refused
                .corridors
                .iter()
                .all(|corridor| corridor.prior_rib_ids != removed_corridor.prior_rib_ids)
        );
        assert!(refused.skipped_corridors.iter().any(|skip| {
            skip.prior_rib_ids == removed_corridor.prior_rib_ids
                && skip.reason == "missing_prior_root"
        }));
        for retained in candidate
            .corridors
            .iter()
            .filter(|corridor| !corridor.prior_rib_ids.contains(removed_id))
        {
            let still_present = refused
                .corridors
                .iter()
                .find(|corridor| corridor.prior_rib_ids == retained.prior_rib_ids)
                .expect("unaffected actual corridor must remain rooted");
            assert_eq!(
                still_present.bridge.target.regions,
                retained.bridge.target.regions
            );
            assert_eq!(
                still_present.bridge.coverage.regions,
                retained.bridge.coverage.regions
            );
        }
        assert!(!refused.complete_nominal_rooted_top);
        assert_eq!(
            refused.full_top_target.regions,
            candidate.full_top_target.regions
        );
    }
    // Opt-in comparison only: retain every original Y product and independently
    // regenerate the same complete-source ordinary targets with X rows. A
    // successful fill is still only a candidate until its actual roots and the
    // unchanged whole-top gates have been checked.
    if let Some(path) = std::env::var_os("FSLICER_TOP_AXIS_SCREEN_PATH") {
        let section_sha256 = m::canonical_hash(inputs[3].section).unwrap();
        let wall_sha256 = m::canonical_hash(inputs[3].walls).unwrap();
        let mut records = Vec::new();
        let mut deterministic = true;
        for (index, y) in candidate.ordinary_fills.iter().enumerate() {
            assert_eq!(
                y.source_sha256,
                inputs[3].section.object.geometry.artifact.sha256
            );
            assert_eq!(y.section_sha256, section_sha256);
            assert_eq!(y.wall_input_sha256, wall_sha256);
            assert_eq!(y.policy, top_policy);
            assert_eq!(
                y.target.regions.as_slice(),
                std::slice::from_ref(&candidate.ordinary_target.regions[index])
            );
            let mut x_policy = top_policy.clone();
            x_policy.axis = fill::Axis::X;
            let mut x_budget =
                p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
            let generated = fill::fill_region_profiled(
                &frozen,
                p::SectionPolicy::Profile,
                inputs[3],
                &y.target,
                fill::FillKind::Top,
                &features,
                &x_policy,
                &mut x_budget,
            );
            let mut repeat_budget =
                p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
            let repeated = fill::fill_region_profiled(
                &frozen,
                p::SectionPolicy::Profile,
                inputs[3],
                &y.target,
                fill::FillKind::Top,
                &features,
                &x_policy,
                &mut repeat_budget,
            );
            let generated_json = serde_json::to_value(&generated).unwrap();
            let repeated_json = serde_json::to_value(&repeated).unwrap();
            deterministic &= generated_json == repeated_json;
            let mut line_volume_mm3 = None;
            let mut foundation = Value::Null;
            if let Ok(x) = &generated {
                assert_eq!(
                    x.source_sha256,
                    inputs[3].section.object.geometry.artifact.sha256
                );
                assert_eq!(x.section_sha256, section_sha256);
                assert_eq!(x.wall_input_sha256, wall_sha256);
                assert_eq!(x.policy, x_policy);
                assert_eq!(
                    serde_json::to_value(&x.target).unwrap(),
                    serde_json::to_value(&y.target).unwrap()
                );
                assert_eq!(x.object_id, inputs[3].section.object.id);
                assert_eq!(x.slab, inputs[3].section.slab);
                let mut total = 0.;
                let mut selected = Vec::new();
                let mut actual_paths = previous.paths.clone();
                for bead in &x.paths {
                    assert_eq!(bead.object_id, inputs[3].section.object.id);
                    assert_eq!(bead.material_id, frozen_material.id);
                    assert_eq!(bead.tool, route.tool);
                    assert_eq!(bead.role, d::ExtrusionRole::Model);
                    let length: f64 = bead
                        .points
                        .windows(2)
                        .map(|pair| {
                            let a = pair[0].0;
                            let z = pair[1].0;
                            (z[0] - a[0]).hypot(z[1] - a[1]).hypot(z[2] - a[2])
                        })
                        .sum();
                    let exact = length * d::bead_area(&bead.bead).unwrap();
                    assert!(
                        (bead.desired_volume_mm3 - exact).abs()
                            <= 256. * f64::EPSILON * exact.max(1.)
                    );
                    total += exact;
                    selected.push(bead.id.clone());
                    assert!(actual_paths.insert(bead.id.clone(), bead.clone()).is_none());
                }
                assert!(
                    (x.volumes.desired_mm3.unwrap() - total).abs()
                        <= 256. * f64::EPSILON * total.max(1.)
                );
                line_volume_mm3 = Some(total);
                foundation = match d::DepositionPlan::new(
                    &frozen,
                    actual_paths,
                    previous.dependencies.clone(),
                    &route.limits,
                ) {
                    Ok(intent) => {
                        let mut root_budget =
                            p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
                        serde_json::to_value(f::classify(
                            &intent,
                            &selected,
                            &route.accuracy,
                            &route.limits,
                            &mut root_budget,
                        ))
                        .unwrap()
                    }
                    Err(error) => json!({"Err": error}),
                };
            }
            records.push(json!({
                "index": index,
                "original_y": y,
                "selected_x_policy": x_policy,
                "generation": generated_json,
                "repeat_generation": repeated_json,
                "exact_line_volume_mm3": line_volume_mm3,
                "prior_only_foundation": foundation,
            }));
        }
        let output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(PathBuf::from(path))
            .unwrap();
        serde_json::to_writer(
            output,
            &json!({
                "schema": "fslicer/top-axis-screen/1",
                "source_sha256": inputs[3].section.object.geometry.artifact.sha256,
                "section_sha256": section_sha256,
                "wall_sha256": wall_sha256,
                "requested_y_policy": top_policy,
                "components": records,
            }),
        )
        .unwrap();
        assert!(
            deterministic,
            "same-source X generation and exact errors must replay"
        );
    }
    drop(temp);
}

#[test]
fn complete_holed_plate_prior_aligned_choice_reaches_bound_intent_before_top_refusal() {
    let (temp, frozen) = holed_variable_plate_source();
    assert!(
        serde_json::to_value(policy())
            .unwrap()
            .get("prior_aligned_sparse")
            .is_none()
    );
    let mut invalid = policy();
    invalid.prior_aligned_sparse = true;
    assert_eq!(invalid.validate().unwrap_err().code, "sparse_prior_scope");
    let mut route = policy();
    route.solid = false;
    route.sparse_fraction = 0.25;
    route.prior_aligned_sparse = true;
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let mut retained = std::collections::BTreeMap::new();
    let error = n::compose(&frozen, &route, &machine(), &mut budget, |name, bytes| {
        if matches!(
            name,
            "fill-000001.json" | "fill-000002.json" | "intent.json" | "foundation.json"
        ) {
            retained.insert(name.to_owned(), bytes.to_vec());
        }
        Ok(())
    })
    .err()
    .expect("ordinary top over sparse still needs its own source-rooted route");
    assert_eq!(error.code, "unsupported_foundation");
    let first: Value = serde_json::from_slice(&retained["fill-000001.json"]).unwrap();
    let carried: Value = serde_json::from_slice(&retained["fill-000002.json"]).unwrap();
    assert_eq!(first["policy"]["axis"], "y");
    assert_eq!(carried["policy"]["axis"], "y");
    assert_eq!(carried["kind"]["sparse"]["fraction"], 0.25);
    assert_eq!(carried["prior_aligned_sparse"]["original_axis"], "x");
    assert_eq!(carried["prior_aligned_sparse"]["selected_axis"], "y");
    assert!(carried["prior_aligned_sparse"]["actual_intended_volume_ratio"].is_number());
    assert!(retained.contains_key("intent.json"));
    let foundation: f::FoundationReport =
        serde_json::from_slice(&retained["foundation.json"]).unwrap();
    let aligned_roots = foundation
        .model_roots
        .iter()
        .filter(|root| root.path_id.starts_with("fill:model:2:sparse:"))
        .collect::<Vec<_>>();
    assert!(!aligned_roots.is_empty());
    assert!(
        aligned_roots
            .iter()
            .all(|root| !matches!(&root.root, f::ModelRoot::Unsupported { .. })),
        "aligned L2 sparse paths have no unsupported foundation roots"
    );
    drop(temp);
}

#[test]
fn complete_holed_variable_slab_plate_keeps_actual_sparse_and_opening_through_emission() {
    let (temp, frozen) = holed_variable_plate_source();
    let mut route = policy();
    route.solid = false;
    route.sparse_fraction = 0.25;
    let stages = temp.0.join("holed-variable-plate-stages");
    fs::create_dir(&stages).unwrap();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let prepared = n::compose(&frozen, &route, &machine(), &mut budget, |name, bytes| {
        fs::write(stages.join(name), bytes).unwrap();
        Ok(())
    })
    .unwrap();
    let q = p::Quantizer::new(&route.accuracy).unwrap();
    let actual_slabs: Vec<_> = prepared
        .sections
        .slabs
        .iter()
        .map(|slab| (slab.bottom, slab.top))
        .collect();
    assert_eq!(
        actual_slabs,
        [(0., 0.2), (0.2, 0.36), (0.36, 0.52), (0.52, 0.72)]
            .map(|(bottom, top)| (q.tick(bottom).unwrap(), q.tick(top).unwrap()))
    );
    assert_eq!(
        prepared.sections.slabs.last().unwrap().source_top_mm,
        Some(0.72)
    );
    assert!(prepared.sections.slabs.last().unwrap().final_sliver);
    assert_eq!(prepared.surfaces.len(), 1);
    assert_eq!(prepared.surfaces[0].layers.len(), actual_slabs.len());
    assert_eq!(prepared.surfaces[0].quantized_top_thickness_mm, 0.16);
    assert_eq!(prepared.surfaces[0].quantized_bottom_thickness_mm, 0.2);
    assert_eq!(prepared.walls.layers.len(), actual_slabs.len());
    assert_eq!(prepared.quality.len(), actual_slabs.len());
    assert!(
        prepared
            .quality
            .iter()
            .all(|row| { row.accepted && row.checks.all_source_holes_empty })
    );
    let opening = prepared
        .intent
        .features
        .features
        .iter()
        .find(|feature| feature.id == "plate-through-opening")
        .expect("frozen source opening selector survives native composition");
    assert!(matches!(&opening.rule, d::CoverageRule::Empty { .. }));
    let mut check_budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let hole = p::PolygonSet::from_rings(
        vec![p::Ring {
            points: [
                [104.01, 103.01],
                [106.99, 103.01],
                [106.99, 105.99],
                [104.01, 105.99],
            ]
            .into_iter()
            .map(|xy| q.point(xy).unwrap())
            .collect(),
        }],
        &route.accuracy,
        &mut check_budget,
    )
    .unwrap();
    let mut saw_top = false;
    let mut saw_bottom = false;
    let mut saw_sparse = false;
    for (index, domains) in prepared.surfaces[0].layers.iter().enumerate() {
        let section = &prepared.sections.objects[0][index];
        let walls = &prepared.walls.layers[index];
        assert_eq!(section.slab, prepared.sections.slabs[index]);
        assert_eq!(section.polygons.regions.len(), 1);
        assert_eq!(section.polygons.regions[0].holes.len(), 1);
        assert!((section.polygons.area_mm2(&route.accuracy).unwrap() - 119.).abs() < 1e-8);
        assert!(
            walls
                .coverage
                .boolean(
                    &hole,
                    p::BooleanOp::Intersection,
                    &route.accuracy,
                    &mut check_budget
                )
                .unwrap()
                .polygons
                .regions
                .is_empty()
        );
        let roles = [
            &domains.top,
            &domains.bottom,
            &domains.internal_solid,
            &domains.sparse,
        ];
        saw_top |= !domains.top.regions.is_empty();
        saw_bottom |= !domains.bottom.regions.is_empty();
        saw_sparse |= !domains.sparse.regions.is_empty();
        for left in 0..roles.len() {
            for right in left + 1..roles.len() {
                assert!(
                    roles[left]
                        .boolean(
                            roles[right],
                            p::BooleanOp::Intersection,
                            &route.accuracy,
                            &mut check_budget
                        )
                        .unwrap()
                        .polygons
                        .regions
                        .is_empty()
                );
            }
        }
        let mut owned = roles[0].clone();
        for role in &roles[1..] {
            owned = owned
                .boolean(
                    role,
                    p::BooleanOp::Union,
                    &route.accuracy,
                    &mut check_budget,
                )
                .unwrap()
                .polygons;
        }
        for (whole, part) in [
            (&owned, &walls.residual_interior),
            (&walls.residual_interior, &owned),
        ] {
            assert!(
                whole
                    .boolean(
                        part,
                        p::BooleanOp::Difference,
                        &route.accuracy,
                        &mut check_budget
                    )
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty()
            );
        }
        for fill in prepared
            .fills
            .iter()
            .filter(|fill| fill.slab == section.slab)
        {
            assert!(fill.excess.regions.is_empty());
            assert!(
                fill.coverage
                    .boolean(
                        &hole,
                        p::BooleanOp::Intersection,
                        &route.accuracy,
                        &mut check_budget
                    )
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty()
            );
            let role = match fill.kind {
                fill::FillKind::Top => &domains.top,
                fill::FillKind::Bottom => &domains.bottom,
                fill::FillKind::InternalSolid => &domains.internal_solid,
                fill::FillKind::Sparse { .. } => &domains.sparse,
            };
            for (whole, part) in [(&fill.target, role), (role, &fill.target)] {
                assert!(
                    whole
                        .boolean(
                            part,
                            p::BooleanOp::Difference,
                            &route.accuracy,
                            &mut check_budget
                        )
                        .unwrap()
                        .polygons
                        .regions
                        .is_empty()
                );
            }
        }
    }
    assert!(saw_top && saw_bottom && saw_sparse);
    let purposes = prepared.intent.purposes.as_ref().unwrap();
    assert_eq!(purposes.paths.len(), prepared.intent.paths.len());
    for fill in &prepared.fills {
        for path in &fill.paths {
            assert_eq!(prepared.intent.paths.get(&path.id), Some(path));
            let proof = &purposes.paths[&path.id];
            assert_eq!(
                proof.purpose,
                d::NativePathPurpose::Fill { kind: fill.kind }
            );
            assert_eq!(proof.path_sha256, m::canonical_hash(path).unwrap());
        }
    }
    let path_volume: f64 = prepared
        .intent
        .paths
        .values()
        .map(|path| path.desired_volume_mm3)
        .sum();
    let emitted_volume: f64 = prepared
        .execution
        .events
        .iter()
        .zip(&prepared.execution.origins)
        .filter(|(_, origin)| origin.phase == l::Phase::Deposition)
        .map(|(event, _)| event.volumes.desired_mm3.unwrap())
        .sum();
    assert!((emitted_volume - path_volume).abs() < 1e-8);
    assert!((prepared.audit.desired_mm3 - path_volume).abs() < 1e-8);
    // Persist all three independent authority layers, then reopen each with
    // its public validator before emission. This is a real object reload, not
    // another call over the borrowed PreparedNative or a relocation claim.
    let frozen_path = stages.join("frozen-plan.json");
    let intent_path = stages.join("cold-intent.json");
    let execution_path = stages.join("cold-execution.json");
    frozen.publish(&frozen_path).unwrap();
    prepared
        .intent
        .publish(&intent_path, &route.limits)
        .unwrap();
    fs::write(
        &execution_path,
        serde_json::to_vec(&prepared.execution).unwrap(),
    )
    .unwrap();
    let reopened_source = m::FrozenPlan::read(&frozen_path).unwrap();
    let reopened_intent = d::DepositionPlan::read(&intent_path, &route.limits).unwrap();
    let reopened_execution = l::ExecutionPlan::read(&execution_path, &route.limits).unwrap();
    assert_eq!(reopened_source.request_sha256(), frozen.request_sha256());
    assert_eq!(reopened_intent, prepared.intent);
    assert_eq!(
        reopened_intent
            .manufacturing
            .single()
            .unwrap()
            .request_sha256(),
        reopened_source.request_sha256()
    );
    let d::ScheduleSource::Native {
        intent: scheduled_intent,
    } = &reopened_execution.schedule.source
    else {
        panic!("cold execution must schedule the reopened native intent");
    };
    assert_eq!(scheduled_intent.as_ref(), &reopened_intent);
    let cold_output = l::emit(&reopened_execution, &route.limits).unwrap();
    assert_eq!(cold_output, prepared.output);
    assert_eq!(
        l::audit(
            &reopened_execution,
            cold_output.gcode.as_bytes(),
            &cold_output.sidecar,
            &route.limits
        )
        .unwrap(),
        prepared.audit
    );
    assert!(prepared.audit.nominal_geometry_verified);
    assert!(!prepared.gates.iter().any(|gate| matches!(
        gate.code.as_str(),
        "nominal_layer_quality" | "foundation_unclassified" | "incomplete_solid"
    )));

    // Keep the complete original source, every ID and every other real path.
    // Move one generated sparse bead into the source-declared through-opening,
    // then rehash its volume, purpose attribution and plan. An old hash must
    // not be the reason this real deposited-material violation is refused.
    let sparse = prepared
        .fills
        .iter()
        .filter(|fill| matches!(fill.kind, fill::FillKind::Sparse { .. }))
        .flat_map(|fill| &fill.paths)
        .find(|path| path.points.len() == 2)
        .expect("actual sparse path for changed-material adverse");
    let mut forged = prepared.intent.clone();
    let changed = forged.paths.get_mut(&sparse.id).unwrap();
    changed.points[0].0[0] = 104.5;
    changed.points[0].0[1] = 104.5;
    changed.points[1].0[0] = 105.5;
    changed.points[1].0[1] = 104.5;
    assert_ne!(changed.points, sparse.points);
    assert!(
        changed.points.iter().all(|point| {
            (104.01..106.99).contains(&point.0[0]) && (103.01..105.99).contains(&point.0[1])
        }),
        "changed real bead centreline lies strictly in the declared opening"
    );
    assert!(hole.contains_point(q.point([105., 104.5]).unwrap()));
    let length = (changed.points[1].0[0] - changed.points[0].0[0])
        .hypot(changed.points[1].0[1] - changed.points[0].0[1]);
    changed.desired_volume_mm3 = length * d::bead_area(&changed.bead).unwrap();
    let changed_sha = m::canonical_hash(changed).unwrap();
    forged
        .purposes
        .as_mut()
        .unwrap()
        .paths
        .get_mut(&sparse.id)
        .unwrap()
        .path_sha256 = changed_sha.clone();
    assert_eq!(
        forged.purposes.as_ref().unwrap().paths[&sparse.id].path_sha256,
        changed_sha
    );
    forged.sha256 = forged.content_hash().unwrap();
    assert_ne!(forged.sha256, prepared.intent.sha256);
    assert_eq!(forged.sha256, forged.content_hash().unwrap());
    assert_eq!(
        forged.validate(&route.limits).unwrap_err().code,
        "opening_obstructed"
    );
}

#[test]
fn complete_analytical_spacer_exercises_real_native_libraries() {
    let (temp, frozen) = source(false);
    // Keep exact inputs beside retained stages if composition fails.
    let _inputs = options(&temp, &frozen);
    let stages = temp.0.join("native-stages");
    fs::create_dir(&stages).unwrap();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let mut saved = Vec::new();
    let prepared = n::compose(
        &frozen,
        &policy(),
        &machine(),
        &mut budget,
        |name, bytes| {
            fs::write(stages.join(name), bytes).unwrap();
            if name == "foundation.json" {
                let report: Value = serde_json::from_slice(bytes).unwrap();
                for root in report["model_roots"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|root| root["root"]["kind"] == "unsupported")
                    .take(12)
                {
                    eprintln!(
                        "Unsupported native foundation (full evidence at {}): {root}",
                        stages.display()
                    );
                }
            }
            saved.push(name.to_owned());
            Ok(())
        },
    )
    .unwrap();
    // The private freshly prepared route must produce byte-for-byte the same
    // output and independent audit as the public full semantic replay route.
    let cold_output = l::emit(&prepared.execution, &policy().limits).unwrap();
    assert_eq!(prepared.output, cold_output);
    let cold_audit = l::audit(
        &prepared.execution,
        cold_output.gcode.as_bytes(),
        &cold_output.sidecar,
        &policy().limits,
    )
    .unwrap();
    assert_eq!(prepared.audit, cold_audit);
    assert!(
        !prepared
            .gates
            .iter()
            .any(|g| g.code == "foundation_unclassified")
    );
    assert!(
        !prepared
            .gates
            .iter()
            .any(|g| g.code == "final_layer_adjusted")
    );
    assert!(
        prepared
            .fills
            .iter()
            .any(|f| f.issues.iter().any(|i| i.code == "foundation_unclassified")),
        "Original producer evidence remains, only the discharged route gate changes"
    );
    assert_eq!(prepared.sections.slabs.len(), 2);
    assert_eq!(prepared.walls.layers.len(), 2);
    assert!(prepared.fills.len() >= 2);
    assert_eq!(prepared.surfaces.len(), 1);
    assert!(prepared.fills.iter().all(|f| !f.paths.is_empty()));
    let expected = prepared
        .walls
        .layers
        .iter()
        .map(|w| w.paths.len())
        .sum::<usize>()
        + prepared.fills.iter().map(|f| f.paths.len()).sum::<usize>();
    assert_eq!(prepared.intent.paths.len(), expected);
    let purposes = prepared
        .intent
        .purposes
        .as_ref()
        .expect("Native compose must attach real generator proofs");
    assert!(!purposes.recipes.is_empty());
    assert!(
        purposes
            .recipes
            .iter()
            .all(|recipe| recipe.section_policy == prepared.sections.section_policy)
    );
    for wall in &prepared.walls.layers {
        for (id, path) in &wall.paths {
            let proof = &purposes.paths[id];
            assert_eq!(
                proof.purpose,
                d::NativePathPurpose::Wall {
                    offset_index: wall.wall_levels[id]
                }
            );
            assert_eq!(proof.path_sha256, m::canonical_hash(path).unwrap());
        }
    }
    let mut classified_top = false;
    let mut classified_bottom = false;
    for product in &prepared.fills {
        let surface = prepared
            .sections
            .objects
            .iter()
            .zip(&prepared.surfaces)
            .find(|(object, _)| {
                object
                    .first()
                    .is_some_and(|section| section.object.id == product.object_id)
            })
            .map(|(_, surface)| surface)
            .unwrap();
        // Exact recipe equality binds the full source-stack ShellPolicy used
        // by compose, the fill target/kind, and the original section policy.
        let mut expected_recipe = d::NativeGenerationRecipe::fill(
            product.object_id.clone(),
            product.slab.index,
            &policy().walls(),
            product.target.clone(),
            product.kind,
            &product.policy,
            &surface.policy,
            policy().solid,
        );
        expected_recipe.section_policy = prepared.sections.section_policy;
        assert!(purposes.recipes.contains(&expected_recipe));
        let generation_sha = m::canonical_hash(&expected_recipe).unwrap();
        let result_sha = m::canonical_hash(product).unwrap();
        for path in &product.paths {
            let proof = &purposes.paths[&path.id];
            assert_eq!(
                proof.purpose,
                d::NativePathPurpose::Fill { kind: product.kind }
            );
            assert_eq!(proof.path_sha256, m::canonical_hash(path).unwrap());
            assert_eq!(proof.generation_sha256, generation_sha);
            assert_eq!(proof.result_sha256, result_sha);
        }
        classified_top |= matches!(product.kind, threedp_rs::fill::FillKind::Top);
        classified_bottom |= matches!(product.kind, threedp_rs::fill::FillKind::Bottom);
    }
    assert!(classified_top && classified_bottom);
    let mut bound_commands = 0;
    let mut emitted_top = false;
    let mut emitted_bottom = false;
    for command in &prepared.output.sidecar.commands {
        if command.origin.phase == l::Phase::Deposition {
            if let Some(path) = &command.origin.native_path {
                assert_eq!(command.native_purpose.as_ref(), purposes.paths.get(path));
                bound_commands += usize::from(command.native_purpose.is_some());
                if let Some(proof) = &command.native_purpose {
                    emitted_top |= matches!(
                        proof.purpose,
                        d::NativePathPurpose::Fill {
                            kind: threedp_rs::fill::FillKind::Top
                        }
                    );
                    emitted_bottom |= matches!(
                        proof.purpose,
                        d::NativePathPurpose::Fill {
                            kind: threedp_rs::fill::FillKind::Bottom
                        }
                    );
                }
            }
        }
    }
    assert!(bound_commands > 0);
    assert!(emitted_top && emitted_bottom);
    assert!(prepared.foundation.models.len() > 2);
    assert!(prepared.audit.nominal_geometry_verified);
    assert!(prepared.audit.desired_mm3 > 0.);
    assert!(prepared.audit.deposited_command_mm3 > 0.);
    for (index, product) in prepared.fills.iter().enumerate() {
        for issue in product
            .issues
            .iter()
            .filter(|i| i.code != "foundation_unclassified")
        {
            if issue.code == "incomplete_solid" {
                let row = prepared
                    .quality
                    .iter()
                    .find(|row| row.object_id == product.object_id && row.slab == product.slab)
                    .unwrap();
                let strict = row
                    .strict_fills
                    .iter()
                    .find(|fill| fill.original_fill_index == index)
                    .unwrap();
                assert_eq!(strict.fill_sha256, m::canonical_hash(product).unwrap());
                assert_eq!(
                    strict.issues_sha256,
                    m::canonical_hash(&product.issues).unwrap()
                );
                assert!(!product.complete_nominal_solid);
                assert!(!strict.complete_nominal_solid);
                assert!(!product.unfilled.regions.is_empty());
                assert_eq!(strict.unfilled_regions, product.unfilled.regions.len());
                if row.accepted {
                    assert!(strict.nominal_residual_within_frozen_bounds);
                    assert!(row.checks.source_boundary_deficit);
                    assert!(row.checks.coverage_deficit_fraction);
                    assert!(row.checks.coverage_excess_fraction);
                    assert!(row.checks.whole_missing_confined_to_source_boundary);
                    assert!(row.checks.all_source_holes_empty);
                } else {
                    assert!(!strict.nominal_residual_within_frozen_bounds);
                    assert!(
                        prepared
                            .gates
                            .iter()
                            .any(|g| g.code == "nominal_layer_quality"
                                && g.message.contains(&product.object_id))
                    );
                    assert!(prepared.gates.iter().any(|g| g.stage == "fill"
                        && g.code == "incomplete_solid"
                        && g.message.contains(&format!("fill-{index:06}.json"))));
                }
            } else {
                assert!(prepared.gates.iter().any(|g| g.stage == "fill"
                    && g.code == issue.code
                    && g.message == issue.message));
            }
        }
    }
    for unresolved in &prepared.audit.unresolved {
        assert!(prepared.gates.iter().any(|g| g.stage == "lowering"
            && g.code == "unresolved_execution"
            && &g.message == unresolved));
    }
    assert_eq!(
        evidence::digest_bytes(prepared.output.gcode.as_bytes()),
        prepared.audit.gcode_sha256
    );
    assert!(prepared.output.gcode.contains("EXCLUDE_OBJECT_START"));
    assert!(saved.iter().any(|s| s == "foundation.json"));
    assert!(saved.iter().any(|s| s == "execution.json"));
    assert!(
        prepared
            .gates
            .iter()
            .any(|g| g.code == "comparative_bounds_unverified")
    );
    let scope = &prepared.audit.machine_comparison["bounded_machine_scope"];
    assert_eq!(scope["schema"], "3dp/native-machine-consequential-scope/1");
    assert_eq!(scope["state"], "checked_selected_fields");
    assert_eq!(scope["issues"], json!([]));
    assert!(
        !prepared
            .gates
            .iter()
            .any(|g| g.code == "machine_consequential_unverified")
    );
    assert_eq!(scope["gcode_sha256"], prepared.audit.gcode_sha256);
    assert_eq!(
        scope["reference_sha256"],
        prepared.execution.machine.reference_sha256
    );
    assert!(
        scope["unqualified_reference_differences"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    );
    assert!(
        scope["unqualified_reference_differences"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| {
                !matches!(
                    row.as_str(),
                    Some("feed_policy" | "acceleration_policy" | "extrusion_reset_policy")
                )
            })
    );
    assert!(!prepared.audit.complete);
    assert!(
        prepared
            .gates
            .iter()
            .any(|g| g.code == "unresolved_execution")
    );
    let checks = prepared.audit.machine_comparison["checks"]
        .as_array()
        .unwrap();
    let temperature = checks
        .iter()
        .find(|row| row["id"] == "temperature_policy")
        .unwrap();
    assert_eq!(temperature["state"], "source_rule_conformant");
    assert_eq!(
        temperature["qualification"]["rule"],
        "captured_redundant_bed_setpoint/v1"
    );
    assert_eq!(temperature["qualification"]["donor_equivalent"], false);
    assert_eq!(temperature["reference"].as_array().unwrap().len(), 4);
    assert_eq!(temperature["native"].as_array().unwrap().len(), 3);
    assert!(
        !prepared
            .audit
            .unresolved
            .iter()
            .any(|reason| { reason.starts_with("reference_difference/temperature_policy:") })
    );
    for (id, rule) in [
        ("feed_policy", "captured_q2_native_feed_cap/v1"),
        ("acceleration_policy", "captured_q2_m204_cap/v1"),
        ("extrusion_reset_policy", "native_g92_e0_reset/v1"),
    ] {
        let row = checks.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["state"], "source_rule_conformant", "{id}");
        assert_eq!(row["qualification"]["rule"], rule);
        assert_eq!(
            row["qualification"]["exact_output_sha256"],
            prepared.audit.gcode_sha256
        );
        assert_ne!(row["reference"], row["native"]);
        assert!(
            !prepared
                .audit
                .unresolved
                .iter()
                .any(|reason| reason.starts_with(&format!("reference_difference/{id}:")))
        );
    }
    for id in [
        "retraction_policy",
        "body_machine_actions",
        "terminal_body_actions",
    ] {
        let row = checks.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["state"], "unqualified_difference", "{id}");
        assert!(
            prepared
                .audit
                .unresolved
                .iter()
                .any(|reason| reason.starts_with(&format!("reference_difference/{id}:")))
        );
    }
    let mut stale = prepared.output.clone();
    let byte = stale.gcode.find("PRINT_START").unwrap();
    stale.gcode.replace_range(byte..byte + 1, "Q");
    // A changed exact output with the ORIGINAL sidecar cannot reach any
    // selected-field comparison, regardless of its apparent command meaning.
    assert_eq!(
        l::audit(
            &prepared.execution,
            stale.gcode.as_bytes(),
            &stale.sidecar,
            &d::Limits::default()
        )
        .unwrap_err()
        .code,
        "stale_hash"
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Startup,
        "PRINT_START ",
        "HOTEND=220",
        "HOTEND=221",
        // FS03 (I10): refused by the blocking temperature audit, which names
        // the PRINT_START argument that differs from the declared value.
        "print_start_argument_mismatch",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Ending,
        "M140 S0",
        "M140 S0",
        "M140 S1",
        // FS03 (I10): an end-template heater target must be the 0 shutdown.
        "temperature_mismatch",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Startup,
        "BOX_TEMP_SET ",
        "VT0=0",
        "VT0=1",
        "machine_difference",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Startup,
        "M104 S220",
        "M104 S220",
        "M104 S221",
        // FS03 (I10): a startup heater target must equal the declared value.
        "temperature_mismatch",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Cooling,
        "M106 P2 S0.000000000",
        "S0.000000000",
        "S1.000000000",
        "fan_mismatch",
    );
    let first_motion = prepared
        .output
        .sidecar
        .commands
        .iter()
        .filter(|row| row.origin.phase == l::Phase::Deposition)
        .map(|row| prepared.output.gcode.lines().nth(row.line - 1).unwrap())
        .find(|line| line.starts_with("G1 X") && line.contains("Z0.200000") && line.contains(" F"))
        .expect("complete first-layer deposition has an actual XYZ/F command");
    let x = first_motion
        .split_whitespace()
        .find(|part| part.starts_with('X'))
        .unwrap();
    let feed = first_motion
        .split_whitespace()
        .find(|part| part.starts_with('F'))
        .unwrap();
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Deposition,
        first_motion,
        "Z0.200000",
        "Z0.300000",
        "geometry_mismatch",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Deposition,
        first_motion,
        feed,
        "F60000.000000",
        "feed_mismatch",
    );
    // The independent geometry check precedes the captured bound check for a
    // changed emitted coordinate; either way the altered exact output refuses.
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Deposition,
        first_motion,
        x,
        "X999.000000",
        "geometry_mismatch",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Reset,
        "M83",
        "M83",
        "M82",
        "state_reset",
    );
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Reset,
        "G92 E0",
        "G92 E0",
        "G92 E1",
        "state_reset",
    );
    let acceleration_reset = prepared
        .output
        .sidecar
        .commands
        .iter()
        .filter(|row| row.origin.phase == l::Phase::Reset)
        .map(|row| prepared.output.gcode.lines().nth(row.line - 1).unwrap())
        .find(|line| line.starts_with("M204 S"))
        .expect("audited native acceleration reset");
    changed_machine_command_refuses(
        &prepared,
        l::Phase::Reset,
        acceleration_reset,
        acceleration_reset,
        "M204 S0",
        "state_reset",
    );
    // Consume the WHOLE actual composed native plan in both existing Engine
    // routes. All source/profile/machine gates above remain in force.
    assert_complete_native_simulation_equivalence(&prepared, &stages);
    // Deliberately require complete stage execution; a refusal cannot satisfy
    // this positive. Actual unresolved qualification is reported separately.
}

#[test]
fn native_compose_rechecks_changed_source_after_each_lowering_retention() {
    for changed_at in ["execution.json", "lowered-output.json"] {
        let (temp, frozen) = source(false);
        let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let mut retained = Vec::new();
        let error = n::compose(&frozen, &policy(), &machine(), &mut budget, |name, _| {
            retained.push(name.to_owned());
            if name == changed_at {
                let path = temp.0.join("cad/spacer.stl");
                let mut bytes = fs::read(&path).unwrap();
                bytes[0] ^= 1;
                fs::write(path, bytes).unwrap();
            }
            Ok(())
        })
        .err()
        .expect("changed original mesh must refuse before later lowering stages");
        assert_eq!(error.code, "stale_source", "changed after {changed_at}");
        assert!(retained.iter().any(|name| name == changed_at));
        assert!(!retained.iter().any(|name| name == "audit.json"));
        if changed_at == "execution.json" {
            assert!(!retained.iter().any(|name| name == "lowered-output.json"));
        }
    }
}

#[test]
fn snapped_shell_extent_requires_complete_source_replay_and_frozen_authorization() {
    use threedp_rs::{fill, walls};
    let (temp, frozen) = source_height(false, 0.361);
    let original = serde_json::to_vec(&frozen).unwrap();
    let configured = policy();
    let work = || p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let section_policy = p::SectionPolicy::DeclaredPinContacts;
    let sections =
        p::section_plan_with_policy(&frozen, &configured.accuracy, section_policy, &mut work())
            .unwrap();
    let walls = walls::generate_walls(
        &frozen,
        &sections,
        &configured.walls(),
        &configured.limits,
        &mut work(),
    )
    .unwrap();
    let inputs = sections.objects[0]
        .iter()
        .zip(&walls.layers)
        .map(|(section, walls)| fill::LayerInput { section, walls })
        .collect::<Vec<_>>();
    let shell = fill::ShellPolicy {
        top_thickness_mm: configured.top_thickness_mm,
        bottom_thickness_mm: configured.bottom_thickness_mm,
        accuracy: configured.accuracy.clone(),
    };
    // The public geometry-only API cannot infer authorization from the delta.
    assert_eq!(
        fill::classify_surfaces(&inputs, &shell, &mut work())
            .unwrap_err()
            .code,
        "shell_extent"
    );
    let actual = fill::classify_surfaces_with_source_snap(
        &inputs,
        &shell,
        &frozen,
        section_policy,
        &mut work(),
    )
    .unwrap();
    assert_eq!(actual.layers.len(), 2);
    assert_eq!(actual.layers[1].slab.source_top_mm, Some(0.361));
    assert_eq!(actual.layers[1].slab.top, 36000);
    assert_eq!(
        actual.layers[1].slab.top_quantization_delta_mm,
        0.36 - 0.361
    );
    for cropped in [&inputs[..1], &inputs[1..]] {
        assert_eq!(
            fill::classify_surfaces_with_source_snap(
                cropped,
                &shell,
                &frozen,
                section_policy,
                &mut work(),
            )
            .unwrap_err()
            .code,
            "shell_source_extent"
        );
    }
    let (_, features) = d::manufacturing_bindings(&frozen, &configured.limits).unwrap();
    let mut forged = sections.objects[0][1].clone();
    forged.slab.source_top_mm = Some(0.362);
    forged.slab.top_quantization_delta_mm = 0.36 - 0.362;
    assert!(forged.slab.top_quantization_delta_mm.abs() < shell.accuracy.max_boundary_error_mm);
    // Recreate actual wall/residual binding around the altered public slab;
    // refusal must come from exact source replay, not a stale wall hash.
    let forged_wall =
        walls::generate_layer_walls(&forged, &features, &configured.walls(), &mut work()).unwrap();
    let forged_inputs = [
        inputs[0],
        fill::LayerInput {
            section: &forged,
            walls: &forged_wall,
        },
    ];
    assert_eq!(
        fill::classify_surfaces_with_source_snap(
            &forged_inputs,
            &shell,
            &frozen,
            section_policy,
            &mut work(),
        )
        .unwrap_err()
        .code,
        "shell_source_extent"
    );
    let mut forbidden = frozen.request().declaration().clone();
    forbidden
        .layer_policy
        .as_mut()
        .unwrap()
        .snap_within_accuracy = false;
    let forbidden = m::freeze(&temp.0, forbidden).unwrap();
    assert_eq!(
        fill::classify_surfaces_with_source_snap(
            &inputs,
            &shell,
            &forbidden,
            section_policy,
            &mut work(),
        )
        .unwrap_err()
        .code,
        "shell_source_extent"
    );
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), original);
}

#[test]
fn authorized_subminimum_source_sliver_keeps_exact_top_without_inventing_a_gate() {
    // 0.40 - (0.20 + 0.16) = 0.04 mm, below captured minimum 0.08.
    // This is a new authored source, not a repair of any failed source. All
    // profile bytes, tolerances and resource allowances are the ordinary ones.
    let (temp, frozen) = source_height(false, 0.40);
    let original_source = fs::read(
        &frozen.request().declaration().objects[0]
            .geometry
            .artifact
            .path,
    )
    .unwrap();
    let original_frozen = serde_json::to_vec(&frozen).unwrap();
    let _inputs = options(&temp, &frozen);
    let stages = temp.0.join("native-stages");
    fs::create_dir(&stages).unwrap();
    let prepared = n::compose(
        &frozen,
        &policy(),
        &machine(),
        &mut p::WorkBudget::new(&frozen.request().declaration().resources).unwrap(),
        |name, bytes| {
            fs::write(stages.join(name), bytes).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        prepared.sections.final_layer_action,
        Some(p::FinalLayerAction::MergedPrevious)
    );
    let extent = &prepared.sections.source_extents[0];
    assert_eq!(extent.object_id, "model");
    assert_eq!(extent.top_mm, 0.40);
    assert_eq!(
        extent.source_sha256,
        evidence::digest_bytes(&original_source)
    );
    let final_slab = prepared.sections.slabs.last().unwrap();
    assert!(final_slab.final_sliver);
    assert_eq!(final_slab.source_top_mm, Some(0.40));
    assert_eq!(final_slab.top, 40000);
    assert_eq!(final_slab.top_quantization_delta_mm, 0.);
    // The frozen policy explicitly permits this merge, preserving the exact
    // top with a 0.20 mm final stratum inside unchanged [0.08, 0.28] bounds.
    assert_eq!(
        prepared
            .sections
            .layer_policy
            .as_ref()
            .unwrap()
            .references
            .thin_final_layer,
        m::ThinFinalLayer::MergePrevious
    );
    assert!(
        !prepared
            .gates
            .iter()
            .any(|g| g.code == "final_layer_adjusted")
    );
    assert!(prepared.audit.nominal_geometry_verified);
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), original_frozen);
    assert_eq!(
        fs::read(
            &frozen.request().declaration().objects[0]
                .geometry
                .artifact
                .path
        )
        .unwrap(),
        original_source
    );
    assert!(
        !prepared
            .gates
            .iter()
            .any(|g| g.code == "foundation_unclassified")
    );
    assert!(
        prepared
            .gates
            .iter()
            .any(|g| g.code == "comparative_bounds_unverified")
    );
}

#[test]
fn both_layouts_preserve_exact_bytes_and_relocated_archive() {
    for artwork in [false, true] {
        let (temp, frozen) = source(artwork);
        let options = options(&temp, &frozen);
        let original = fs::read(&options.plan).unwrap();
        let output = n::run(&options).unwrap();
        assert_eq!(output.payload["pipeline_completed"], true);
        let directory = PathBuf::from(output.payload["attempt"].as_str().unwrap());
        assert_eq!(
            directory.parent().unwrap(),
            temp.0.join(if artwork { "attempts" } else { "print" })
        );
        assert_eq!(
            fs::read(directory.join("frozen-plan.json")).unwrap(),
            original
        );
        let digest = output.payload["native_package"]["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        // Both real workspace layouts must expose the exact replayed native
        // blockers through a gate, while neither can draft print approval.
        let gcode = directory.join("native.gcode");
        let before_gate = readiness::slice_readiness(&directory);
        assert_eq!(before_gate["state"], "blocked");
        let gate_options = gate_render::RenderOptions {
            gcode: gcode.clone(),
            bundle: None,
            out_dir: None,
            printer_filename: Some("native-offline-0001-slice-native.gcode".into()),
            remote_metadata: None,
            printer_state: None,
            box_readback: None,
            rehearsal: false,
            force: false,
        };
        let gate = gate_render::render(&gate_options).unwrap();
        assert_eq!(gate.payload["bundle"], Value::Null);
        assert_eq!(gate.payload["native_package"]["sha256"], digest);
        assert!(gate.text.contains("BLOCKED:"));
        assert!(!gate.text.contains("Reply with --yes"));
        let unmet = gate.payload["gates_unmet"].as_array().unwrap();
        assert!(unmet.iter().any(|id| id == "native_selection_eligibility"));
        assert!(unmet.iter().any(|id| id == "native_estimate"));
        assert!(unmet.iter().any(|id| id == "native_material"));
        assert!(unmet.iter().any(|id| id == "selected_slice"));
        assert!(
            unmet
                .iter()
                .any(|id| id.as_str().is_some_and(|id| id.starts_with("native_gate/")))
        );
        assert_eq!(
            fs::read_to_string(directory.join("gate.txt")).unwrap(),
            gate.text
        );
        assert!(!directory.join("authorisation.draft.json").exists());
        assert!(!directory.join("authorisation.json").exists());
        assert_eq!(readiness::slice_readiness(&directory), before_gate);
        assert_eq!(
            gate_render::render(&gate_options).err().unwrap().code,
            "output_exists"
        );
        let original_gcode = fs::read(&gcode).unwrap();
        fs::write(&gcode, b"changed native final bytes\n").unwrap();
        assert_eq!(
            gate_render::render(&gate_options).err().unwrap().code,
            "native_provenance"
        );
        fs::write(&gcode, original_gcode).unwrap();
        let manifest_path = directory.join("native-package.json");
        let original_manifest = fs::read(&manifest_path).unwrap();
        fs::write(&manifest_path, b"changed manifest\n").unwrap();
        assert_eq!(
            gate_render::render(&gate_options).err().unwrap().code,
            "native_provenance"
        );
        fs::write(&manifest_path, original_manifest).unwrap();
        let explicit_bundle = gate_render::RenderOptions {
            bundle: Some(manifest_path),
            ..gate_options
        };
        assert_eq!(
            gate_render::render(&explicit_bundle).err().unwrap().code,
            "invalid_arguments"
        );
        let manifest: Value =
            serde_json::from_slice(&fs::read(directory.join("native-package.json")).unwrap())
                .unwrap();
        assert!(
            manifest["sources"]
                .as_object()
                .unwrap()
                .keys()
                .all(|path| Path::new(path).starts_with(&temp.0)),
            "all bound sources must be hidden with original root"
        );
        let relocated = Temp::new();
        copy(&directory, &relocated.0);
        // Removing original workspace access demonstrates that byte validation
        // does not silently fall back to original paths.
        let hidden = temp.0.with_extension("hidden");
        fs::rename(&temp.0, &hidden).unwrap();
        let declared = &frozen.request().declaration().resources;
        let ceiling = n::ReaderResources {
            memory_bytes: declared.memory_bytes,
            wall_time_seconds: declared.wall_time_seconds,
        };
        let inspection = n::inspect_package_with_resources(
            &relocated.0,
            &digest,
            &d::Limits::default(),
            &ceiling,
        );
        fs::rename(&hidden, &temp.0).unwrap();
        let inspection = inspection.unwrap();
        assert!(inspection.byte_integrity_verified);
        assert!(inspection.pipeline_completed);
        assert!(inspection.semantic_replay_verified);
        assert!(!inspection.selection_eligible);
        assert_eq!(
            inspection.workspace_layout,
            if artwork {
                m::WorkspaceKind::Artwork
            } else {
                m::WorkspaceKind::Engineered
            }
        );
        let limits_file = temp.0.join("reader-limits.json");
        let mut reader_limits = d::Limits::default();
        reader_limits.max_input_bytes = 1;
        write(&limits_file, &reader_limits);
        let restricted = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
            .arg("native-package")
            .arg(&relocated.0)
            .arg("--sha256")
            .arg(&digest)
            .arg("--limits")
            .arg(&limits_file)
            .output()
            .unwrap();
        assert_eq!(restricted.status.code(), Some(1));
        let envelope: Value = serde_json::from_slice(&restricted.stdout).unwrap();
        assert_eq!(envelope["schema"], "3dp/1");
        assert_eq!(envelope["error"]["code"], "resource_budget");
        for restricted in [
            n::ReaderResources {
                memory_bytes: ceiling.memory_bytes - 1,
                ..ceiling.clone()
            },
            n::ReaderResources {
                wall_time_seconds: ceiling.wall_time_seconds - 1,
                ..ceiling.clone()
            },
        ] {
            let error = n::read_package_with_resources(
                &relocated.0,
                &digest,
                &d::Limits::default(),
                &restricted,
            )
            .err()
            .unwrap();
            assert_eq!(error.code, "resource_budget");
            assert!(error.message.contains("reader ceilings"));
        }
        let resource_file = temp.0.join("reader-resources.json");
        write(
            &resource_file,
            &n::ReaderResources {
                memory_bytes: ceiling.memory_bytes - 1,
                ..ceiling.clone()
            },
        );
        let restricted = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
            .arg("native-package")
            .arg(&relocated.0)
            .arg("--sha256")
            .arg(&digest)
            .arg("--resources")
            .arg(&resource_file)
            .output()
            .unwrap();
        assert_eq!(restricted.status.code(), Some(1));
        let envelope: Value = serde_json::from_slice(&restricted.stdout).unwrap();
        assert_eq!(envelope["schema"], "3dp/1");
        assert_eq!(envelope["error"]["code"], "resource_budget");
        assert!(
            envelope["error"]["message"]
                .as_str()
                .unwrap()
                .contains("reader ceilings")
        );
        assert_eq!(
            fs::read(relocated.0.join("frozen-plan.json")).unwrap(),
            original
        );
        let saved = fs::read(directory.join("native-package.json")).unwrap();
        let again = n::run(&options).unwrap();
        assert_ne!(again.payload["attempt"], output.payload["attempt"]);
        assert_eq!(
            fs::read(directory.join("native-package.json")).unwrap(),
            saved
        );
        fs::write(relocated.0.join("native.gcode"), "G1 X0 Y0 E99\n").unwrap();
        assert_eq!(
            n::inspect_package(&relocated.0, &digest, &d::Limits::default())
                .unwrap_err()
                .exit_code,
            5
        );
    }
}

#[test]
fn authorized_source_top_snap_stays_useful_after_complete_native_composition() {
    // The unchanged captured snap policy resolves source top 0.361 to 0.36.
    // Its 0.001 mm movement is explicitly authorized by the frozen .005 mm
    // source-boundary tolerance. Preserve the exact evidence without inventing
    // a stricter route-level dimensional gate.
    let (temp, frozen) = source_height(false, 0.361);
    let original = serde_json::to_vec(&frozen).unwrap();
    let source = frozen.request().declaration().objects[0]
        .geometry
        .artifact
        .clone();
    let original_bytes = fs::read(&source.path).unwrap();
    let _inputs = options(&temp, &frozen);
    let stages = temp.0.join("native-stages");
    fs::create_dir(&stages).unwrap();
    let prepared = n::compose(
        &frozen,
        &policy(),
        &machine(),
        &mut p::WorkBudget::new(&frozen.request().declaration().resources).unwrap(),
        |name, bytes| {
            fs::write(stages.join(name), bytes).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(prepared.sections.source_extents[0].top_mm, 0.361);
    assert_eq!(
        prepared.sections.source_extents[0].source_sha256,
        source.sha256
    );
    assert_eq!(
        prepared.sections.final_layer_action,
        Some(p::FinalLayerAction::SnappedToBoundary)
    );
    let last = prepared.sections.slabs.last().unwrap();
    assert_eq!(last.source_top_mm, Some(0.361));
    assert_eq!(last.top, 36000);
    assert_eq!(last.top_quantization_delta_mm, 0.36 - 0.361);
    assert!(last.top_quantization_delta_mm.abs() > policy().accuracy.quantum_mm);
    assert!(
        prepared
            .sections
            .layer_policy
            .as_ref()
            .unwrap()
            .references
            .snap_within_accuracy
    );
    assert!(last.top_quantization_delta_mm.abs() <= policy().accuracy.max_boundary_error_mm);
    assert!(
        !prepared
            .gates
            .iter()
            .any(|g| g.stage == "layers" && g.code == "final_layer_adjusted")
    );
    assert!(prepared.audit.nominal_geometry_verified);
    assert!(!prepared.output.gcode.is_empty());
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), original);
    assert_eq!(fs::read(&source.path).unwrap(), original_bytes);
}

#[test]
fn sealed_run_needs_no_self_replay_and_the_native_package_verb_keeps_independent_reader_ceilings() {
    let (temp, original) = source(false);
    let default_ceiling = n::ReaderResources::default();
    let mut request = original.request().declaration().clone();
    // This is a reader-admission boundary case, not an increase to an existing
    // geometry fixture's work allowance to make its positive pass.
    request.resources.memory_bytes = default_ceiling.memory_bytes + 1;
    request.resources.wall_time_seconds = default_ceiling.wall_time_seconds + 1;
    let frozen = m::freeze(&temp.0, request).unwrap();
    let options = options(&temp, &frozen);
    let exact_plan = fs::read(&options.plan).unwrap();
    let output = n::run(&options).unwrap();
    assert_eq!(output.payload["pipeline_completed"], true);
    let directory = PathBuf::from(output.payload["attempt"].as_str().unwrap());
    let digest = output.payload["native_package"]["sha256"].as_str().unwrap();
    assert_eq!(
        fs::read(directory.join("frozen-plan.json")).unwrap(),
        exact_plan
    );
    let restricted = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .arg("native-package")
        .arg(&directory)
        .arg("--sha256")
        .arg(digest)
        .output()
        .unwrap();
    assert_eq!(restricted.status.code(), Some(1));
    let envelope: Value = serde_json::from_slice(&restricted.stdout).unwrap();
    assert_eq!(envelope["schema"], "3dp/1");
    assert_eq!(envelope["error"]["code"], "resource_budget");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reader ceilings")
    );
}
#[test]
fn cancellation_does_not_return_partial_success() {
    let (_temp, frozen) = source(false);
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    budget.cancel();
    assert_eq!(
        n::compose(&frozen, &policy(), &machine(), &mut budget, |_, _| Ok(()))
            .err()
            .unwrap()
            .exit_code,
        130
    );
}
#[test]
fn missing_environment_and_lock_conflict_are_typed() {
    let (temp, frozen) = source(false);
    let mut o = options(&temp, &frozen);
    o.workspace = temp.0.join("absent");
    assert_eq!(n::run(&o).err().unwrap().exit_code, 3);
    let o = options(&temp, &frozen);
    let _lock = evidence::JobLock::acquire(&temp.0).unwrap();
    assert_eq!(n::run(&o).err().unwrap().exit_code, 5);
}

#[test]
fn native_commands_discover_help_and_typed_argument_errors() {
    let bin = env!("CARGO_BIN_EXE_threedp-rs");
    for (args, code) in [
        (vec!["help", "slice-native"], 0),
        (vec!["help", "native-package"], 0),
        (vec!["slice-native", "--wrong"], 2),
        (vec!["native-package"], 2),
    ] {
        let output = std::process::Command::new(bin)
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(document["schema"], "3dp/1");
        assert_eq!(document["contract_version"], "1.1");
        assert!(document["ok"].is_boolean());
        assert!(document.get("errors").is_none());
        if code != 0 {
            assert!(document["error"].is_object());
            assert!(!document["recovery"].as_array().unwrap().is_empty());
        }
    }
    let output = std::process::Command::new(bin)
        .arg("capabilities")
        .output()
        .unwrap();
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    for name in ["slice-native", "native-package"] {
        assert!(
            document["commands"]
                .as_array()
                .unwrap()
                .contains(&json!(name))
        );
        assert!(document["arguments"][name].is_array());
    }
    assert_eq!(document["native_slice"]["external_slicer"], false);
    assert_eq!(document["native_slice"]["printer_dispatch"], false);
}

#[test]
fn failure_after_attempt_creation_keeps_exact_inputs_and_terminal_failure() {
    let (temp, frozen) = source(false);
    let options = options(&temp, &frozen);
    let mut p = policy();
    p.wall_width_mm = -1.;
    write(&options.policy, &p);
    let before = fs::read(&options.plan).unwrap();
    let failure = n::run(&options).err().unwrap();
    assert_eq!(failure.exit_code, 1);
    let directory = failure.attempt.unwrap();
    assert_eq!(
        fs::read(directory.join("frozen-plan.json")).unwrap(),
        before
    );
    assert!(directory.join("sections.json").is_file());
    let result: Value =
        serde_json::from_slice(&fs::read(directory.join("result.json")).unwrap()).unwrap();
    assert_eq!(result["state"], "failed");
    assert_eq!(result["ok"], false);
    assert!(!directory.join("native-package.json").exists());
}

#[cfg(unix)]
#[test]
fn relocated_replay_resolves_nested_relative_symlink_source_without_fallback() {
    let (temp, frozen) = source(false);
    let mut request = frozen.request().declaration().clone();
    let cad_path = temp.0.join("cad/spacer.cad-part.json");
    let mut cad: Value = serde_json::from_slice(&fs::read(&cad_path).unwrap()).unwrap();
    fs::create_dir_all(temp.0.join("cad/tree/deeper")).unwrap();
    fs::rename(
        temp.0.join("cad/spacer-source.json"),
        temp.0.join("cad/tree/spacer-source.json"),
    )
    .unwrap();
    std::os::unix::fs::symlink("tree/deeper", temp.0.join("cad/source-alias")).unwrap();
    // Following the directory symlink before .. resolves in cad/tree. A
    // lexical canonicalize-first implementation incorrectly looks in cad/.
    cad["source"]["path"] = json!("source-alias/../spacer-source.json");
    write(&cad_path, &cad);
    if let m::WorkspaceSource::Engineered { cad, .. } = &mut request.source {
        *cad = evidence::artifact(&cad_path).unwrap();
    }
    let frozen = m::freeze(&temp.0, request).unwrap();
    let options = options(&temp, &frozen);
    let output = n::run(&options).unwrap();
    let directory = PathBuf::from(output.payload["attempt"].as_str().unwrap());
    let relocated = Temp::new();
    copy(&directory, &relocated.0);
    let digest = output.payload["native_package"]["sha256"].as_str().unwrap();
    let hidden = temp.0.with_extension("hidden");
    fs::rename(&temp.0, &hidden).unwrap();
    let result = n::inspect_package(&relocated.0, digest, &d::Limits::default());
    fs::rename(&hidden, &temp.0).unwrap();
    assert!(result.unwrap().semantic_replay_verified);
    // A rehashed package with this edge removed must fail even while the
    // generating host and the actual symlink target are available again.
    let absent_alias = Temp::new();
    copy(&relocated.0, &absent_alias.0);
    let manifest_path = absent_alias.0.join("native-package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    assert!(
        manifest["aliases"]
            .as_object_mut()
            .unwrap()
            .remove(temp.0.join("cad/spacer-source.json").to_str().unwrap())
            .is_some()
    );
    write(&manifest_path, &manifest);
    let changed = evidence::digest(&manifest_path).unwrap();
    assert_eq!(
        n::inspect_package(&absent_alias.0, &changed, &d::Limits::default())
            .unwrap_err()
            .code,
        "stale_source"
    );
    // Source-directory symlinks in the received package are never followed.
    fs::rename(
        relocated.0.join("sources"),
        relocated.0.join("held-sources"),
    )
    .unwrap();
    std::os::unix::fs::symlink("held-sources", relocated.0.join("sources")).unwrap();
    assert_eq!(
        n::inspect_package(&relocated.0, digest, &d::Limits::default())
            .unwrap_err()
            .code,
        "package_path"
    );
}

// Retained FS00 pin import helper, using real bounded native 3MF extraction.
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
fn retained_pins(declared_gap: f64) -> (Temp, m::FrozenPlan) {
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
    fs::copy(
        repo.join("assets/fslicer/pin_fixture.py"),
        dir.join("cad/pin-source.py"),
    )
    .unwrap();
    cad["source"] = json!(evidence::artifact(&dir.join("cad/pin-source.py")).unwrap());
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
    // Exact captured profile extent: 0.20 + 49 * 0.16 = 8.04 mm.
    r.slabs.count = 50;
    // Same 512 MiB envelope as the foundation tests; source-read verification
    // reserves actual worst-case documents before geometric re-derivation.
    r.resources.memory_bytes = 512 * 1024 * 1024;
    let frozen = m::freeze(&dir, r).unwrap();
    (Temp(dir), frozen)
}

/// A whole new authored model island within the unchanged captured pin solid.
/// The extra narrow source selector forces real wall fragmentation while the
/// original full selector still covers every founded first-layer bead.
fn pinned_island() -> (Temp, m::FrozenPlan) {
    let (temp, original) = retained_pins(0.24);
    let mut request = original.request().declaration().clone();
    let model_path = temp.0.join("cad/pinned-island.stl");
    fs::write(
        &model_path,
        box_stl_bounds([112.2, 102.2, 6.04], [113.8, 105.8, 8.04]),
    )
    .unwrap();
    let mut geometry = request.objects[0].geometry.clone();
    geometry.artifact = evidence::artifact(&model_path).unwrap();
    request.objects[0].geometry = geometry.clone();
    request.finished_target.geometry = geometry.clone();
    if let m::FeatureMapping::Direct {
        geometry: source, ..
    } = &mut request.features[0].mapping
    {
        *source = geometry.clone();
    } else {
        panic!("actual direct model feature");
    }
    request.features[0].lineage = vec![geometry.artifact.sha256.clone()];
    let mut edge = request.features[0].clone();
    edge.id = "contact-edge".into();
    edge.description = "Explicit narrower pin-backed model edge".into();
    if let m::FeatureMapping::Direct { selector, .. } = &mut edge.mapping {
        *selector = m::Selector::Bounds {
            min_mm: [112., 102., 5.9],
            max_mm: [113., 106., 6.8],
        };
    }
    request.features.push(edge);
    let mut edge_contact = request.objects[1].pin_contacts[0].clone();
    edge_contact.model_feature = "contact-edge".into();
    request.objects[1].pin_contacts.push(edge_contact);
    let raw = fs::read_to_string(temp.0.join("brief/brief.md")).unwrap();
    let mut brief: Value = serde_json::from_str(
        raw.split("```json\n")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    brief["name"] = json!("pinned-model-island");
    brief["intent"] = json!(
        "Complete 1.6 x 3.6 x 2 mm model island over the actual captured pin solid; nominal software evidence only."
    );
    for (axis, size) in [("x_mm", 1.6), ("y_mm", 3.6), ("z_mm", 2.)] {
        brief["envelope"][axis]["value"] = json!(size);
    }
    fs::write(
        temp.0.join("brief/brief.md"),
        format!(
            "# Pinned island\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief).unwrap()
        ),
    )
    .unwrap();
    let brief = evidence::artifact(&temp.0.join("brief/brief.md")).unwrap();
    request.requirements[0].origin.document = brief.clone();
    write(
        &temp.0.join("cad/pinned-island-source.json"),
        &json!({"kind":"analytical-whole-model-fixture","bounds_mm":[[112.2,102.2,6.04],[113.8,105.8,8.04]],
            "pin_source_sha256":original.request().declaration().objects[1].geometry.artifact.sha256,
            "physical_evidence":false}),
    );
    let mut cad: Value =
        serde_json::from_slice(&fs::read(temp.0.join("cad/opening.cad-part.json")).unwrap())
            .unwrap();
    cad["brief"] = json!(brief);
    cad["source"] =
        json!(evidence::artifact(&temp.0.join("cad/pinned-island-source.json")).unwrap());
    cad["exports"] = json!([{"format":"stl","object_name":"model","file":geometry.artifact}]);
    write(&temp.0.join("cad/opening.cad-part.json"), &cad);
    request.source = m::WorkspaceSource::Engineered {
        brief,
        cad: evidence::artifact(&temp.0.join("cad/opening.cad-part.json")).unwrap(),
        export_index: 0,
    };
    let frozen = m::freeze(&temp.0, request).unwrap();
    (temp, frozen)
}

fn retained_model_wall_partitions(directory: &Path) -> Vec<Value> {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("wall-contact-partition-")
        })
        .filter_map(|path| {
            let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let is_model = value["paths"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["object_id"] == "model");
            is_model.then_some(value)
        })
        .collect()
}

#[test]
fn complete_pinned_island_wall_is_archived_and_replayed_with_outside_fragments() {
    let (temp, frozen) = pinned_island();
    let options = options(&temp, &frozen);
    let result = n::run(&options).unwrap();
    assert!(result.payload["pipeline_completed"].as_bool().unwrap());
    assert_eq!(
        result.exit_code, 1,
        "comparison/physical gates remain pending"
    );
    assert!(!result.payload["selection_eligible"].as_bool().unwrap());
    let directory = PathBuf::from(result.payload["attempt"].as_str().unwrap());
    let model_fills = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("fill-")
        })
        .map(|path| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap())
        .filter(|fill| fill["object_id"] == "model")
        .collect::<Vec<_>>();
    let layer_fill = |index| {
        model_fills
            .iter()
            .find(|fill| fill["slab"]["index"] == index)
            .unwrap()
    };
    let bottom = layer_fill(38);
    let middle = layer_fill(39);
    let upper = layer_fill(40);
    assert_eq!(bottom["kind"], "bottom");
    assert_eq!(middle["kind"], "internal_solid");
    assert_eq!(upper["kind"], "internal_solid");
    assert_eq!(bottom["policy"]["axis"], "x");
    assert_eq!(middle["policy"]["axis"], bottom["policy"]["axis"]);
    assert_eq!(upper["policy"]["axis"], middle["policy"]["axis"]);
    let middle_paths = middle["paths"].as_array().unwrap();
    let middle_rows = &middle_paths[middle["boundary_path_count"].as_u64().unwrap() as usize..];
    assert!(
        !middle_rows.is_empty(),
        "the complete prior layer retains actual funded rows"
    );
    let allocations = middle["general_solid"]["allocations"].as_array().unwrap();
    assert_eq!(allocations.len(), middle_paths.len());
    let intent: d::DepositionPlan =
        serde_json::from_slice(&fs::read(directory.join("intent.json")).unwrap()).unwrap();
    for (index, (allocation, path)) in allocations.iter().zip(middle_paths).enumerate() {
        assert_eq!(allocation["path_index"].as_u64(), Some(index as u64));
        assert_eq!(
            allocation["intended_volume_mm3"],
            path["desired_volume_mm3"]
        );
        let id = path["id"].as_str().unwrap();
        assert_eq!(
            serde_json::to_value(&intent.paths[id]).unwrap(),
            path.clone()
        );
    }
    let middle_volume = middle_paths
        .iter()
        .map(|path| path["desired_volume_mm3"].as_f64().unwrap())
        .sum::<f64>();
    let allocated_volume = allocations
        .iter()
        .map(|a| a["intended_volume_mm3"].as_f64().unwrap())
        .sum::<f64>();
    assert!((middle_volume - allocated_volume).abs() < 1e-12);
    assert!(
        (middle_volume
            - middle["general_solid"]["intended_volume_mm3"]
                .as_f64()
                .unwrap())
        .abs()
            < 1e-12
    );
    let foundation: Value =
        serde_json::from_slice(&fs::read(directory.join("foundation.json")).unwrap()).unwrap();
    assert_eq!(middle["slab"]["top"], upper["slab"]["bottom"]);
    let upper_paths = upper["paths"].as_array().unwrap();
    let upper_rows = &upper_paths[upper["boundary_path_count"].as_u64().unwrap() as usize..];
    assert!(
        !upper_rows.is_empty(),
        "actual ownership rows need substrate"
    );
    for path in upper_rows {
        let id = path["id"].as_str().unwrap();
        let root = foundation["model_roots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|root| root["path_id"] == id)
            .unwrap();
        assert_eq!(root["root"]["kind"], "pending_contact_process");
        let supporting = root["root"]["overlap"]["supporting_paths"]
            .as_array()
            .unwrap();
        assert!(supporting.iter().any(|prior| {
            let Some(prior_id) = prior.as_str() else {
                return false;
            };
            middle_rows.iter().any(|p| p["id"] == prior_id)
                && foundation["model_roots"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| {
                        r["path_id"] == prior_id && r["root"]["kind"] == "pending_contact_process"
                    })
        }));
    }
    let digest = result.payload["native_package"]["sha256"].as_str().unwrap();
    let reopened = n::read_package(&directory, digest, &d::Limits::default()).unwrap();
    assert!(reopened.inspection.semantic_replay_verified);
    assert_eq!(reopened.inspection.request_sha256, frozen.request_sha256());
    assert_eq!(
        reopened.inspection.candidate_sha256,
        frozen.candidate_sha256()
    );
    let tip = intent
        .features
        .features
        .iter()
        .find(|f| f.id == "pin-tip")
        .unwrap();
    let d::CoverageRule::SacrificialContacts {
        associations,
        minimum_path_mm,
    } = &tip.rule
    else {
        panic!("the shared physical pin-tip must retain both model contact associations")
    };
    assert_eq!(*minimum_path_mm, 0.);
    assert_eq!(
        associations
            .iter()
            .map(|a| a.model_feature_id.as_str())
            .collect::<Vec<_>>(),
        vec!["contact-bottom", "contact-edge"]
    );
    assert!(associations.iter().all(|a| a.model_object_id == "model"));
    assert_eq!(
        intent.manufacturing.single().unwrap().request_sha256(),
        frozen.request_sha256()
    );
    let wall_proofs: Vec<l::WallProvenance> =
        serde_json::from_slice(&fs::read(directory.join("wall-contact-provenance.json")).unwrap())
            .unwrap();
    assert!(
        !wall_proofs.is_empty(),
        "real source-split wall selected for pin contact"
    );
    let partitions = retained_model_wall_partitions(&directory);
    let partition = partitions
        .iter()
        .find(|p| p["original_wall_sha256"] == wall_proofs[0].wall_result_sha256)
        .unwrap();
    let pieces = partition["pieces"].as_array().unwrap();
    assert!(
        pieces.iter().any(|p| p["complete_contact_features"]
            .as_array()
            .unwrap()
            .is_empty()
            || !p["complete_contact_features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "contact-edge")),
        "outside narrow contact fragments remain"
    );
    let wall_process = reopened.execution.options.contact_process.as_ref().unwrap();
    assert_eq!(wall_process.schema, "3dp/contact-bottom-process/2");
    assert!(!wall_process.selected_walls.is_empty());
    assert!(
        wall_process
            .selected_walls
            .keys()
            .all(|id| intent.paths[id].role == d::ExtrusionRole::Model)
    );
    let first_wall = wall_process.selected_walls.keys().next().unwrap();
    let support_first = reopened
        .execution
        .schedule
        .events
        .iter()
        .position(|e| e.id == *first_wall)
        .unwrap();
    assert!(
        reopened.execution.schedule.events[..support_first]
            .iter()
            .any(|e| intent.paths[&e.id].role == d::ExtrusionRole::Support)
    );
    let emitted = &reopened.audit.native_process["emitted_contact_foundation"];
    assert!(
        emitted["foundation"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["path_id"] == *first_wall)
    );
    assert!(reopened.output.sidecar.commands.iter().any(|command| {
        command.origin.native_path.as_deref() == Some(first_wall.as_str())
            && command
                .process
                .as_ref()
                .is_some_and(|p| p.kind == l::NativeProcessKind::ContactBottomWall)
    }));
    let wrong_pin = Temp::new();
    copy(&directory, &wrong_pin.0);
    let pin_sha = &frozen.request().declaration().objects[1]
        .geometry
        .artifact
        .sha256;
    let blob = wrong_pin.0.join("sources").join(pin_sha);
    let mut bytes = fs::read(&blob).unwrap();
    bytes[0] ^= 1;
    fs::write(&blob, bytes).unwrap();
    assert_eq!(
        n::read_package(&wrong_pin.0, digest, &d::Limits::default())
            .err()
            .unwrap()
            .code,
        "stale_hash",
        "a planted changed original pin is never replayed"
    );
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

#[test]
fn retained_pin_contact_planes_regenerate_source_sections_and_fill_recipe() {
    use threedp_rs::{fill, walls};
    let (temp, frozen) = retained_pins(0.24);
    let before = serde_json::to_vec(&frozen).unwrap();
    let configured = policy();
    let original = p::section_plan(&frozen, &configured.accuracy, &mut budget()).unwrap();
    let sections = p::section_plan_with_policy(
        &frozen,
        &configured.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut budget(),
    )
    .unwrap();
    write(
        &temp.0.join("contact-sections.json"),
        &serde_json::to_value(&sections).unwrap(),
    );
    assert_eq!(original.slabs.len(), 50);
    assert_eq!(sections.slabs.len(), 51);
    assert_eq!(original.slabs[0], sections.slabs[0]);
    assert_eq!(
        original.slabs.last().unwrap().top,
        sections.slabs.last().unwrap().top
    );
    assert_eq!(sections.layer_policy, original.layer_policy);
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), before);
    assert_eq!(frozen.request().declaration().slabs.count, 50);
    let q = p::Quantizer::new(&configured.accuracy).unwrap();
    for (i, slab) in sections.slabs.iter().enumerate() {
        assert_eq!(slab.index as usize, i);
        assert!(q.mm(slab.top - slab.bottom) >= 0.08);
        assert!(q.mm(slab.top - slab.bottom) <= 0.28);
        if i > 0 {
            assert_eq!(slab.bottom, sections.slabs[i - 1].top);
        }
    }
    for slab in &original.slabs {
        assert!(sections.slabs.iter().any(|s| s.top == slab.top));
    }
    let recipe = sections.contact_layer_recipe.as_ref().unwrap();
    assert_eq!((recipe.base_count, recipe.derived_count), (50, 51));
    assert_eq!(recipe.inserted_planes, [604000]);
    assert_eq!(
        recipe.base_slabs_sha256,
        m::canonical_hash(&original.slabs).unwrap()
    );
    assert_eq!(
        recipe.derived_slabs_sha256,
        m::canonical_hash(&sections.slabs).unwrap()
    );
    let proof = &recipe.contacts[0];
    assert_eq!(proof.pin_top_mm, 5.8);
    assert_eq!(proof.model_bottom_mm, 6.04);
    assert_eq!(proof.contact.gap_mm, 0.24);
    assert_eq!(
        proof.model_bottom_tick - proof.pin_top_tick,
        proof.gap_ticks
    );
    assert!(!proof.pin_faces.is_empty() && !proof.model_faces.is_empty());
    assert_eq!(proof.pin_geometry, frozen.candidate().objects()[1].geometry);
    assert_eq!(
        proof.model_geometry,
        frozen.candidate().objects()[0].geometry
    );
    for geometry in [&proof.pin_geometry, &proof.model_geometry] {
        assert_eq!(
            evidence::artifact(&geometry.artifact.path).unwrap(),
            geometry.artifact
        );
    }
    let stack = sections
        .objects
        .iter()
        .find(|s| s[0].object.id == "model")
        .unwrap();
    let before_contact = &stack[37];
    let contact = &stack[38];
    assert_eq!(
        (before_contact.slab.bottom, before_contact.slab.top),
        (596000, 604000)
    );
    assert_eq!((contact.slab.bottom, contact.slab.top), (604000, 612000));
    // Section again from the actual unchanged source at the new samples. The
    // model's cantilever exists only above its 6.04 mm source underside.
    let mesh = p::load_object(
        &contact.object,
        &frozen.request().declaration().features,
        &configured.accuracy,
        &mut budget(),
    )
    .unwrap();
    let direct =
        p::section_mesh(&mesh, &sections.slabs, &configured.accuracy, &mut budget()).unwrap();
    assert_eq!(
        m::canonical_hash(&direct).unwrap(),
        m::canonical_hash(stack).unwrap()
    );
    assert_ne!(before_contact.polygons, contact.polygons);
    let (_, features) = d::manufacturing_bindings(&frozen, &configured.limits).unwrap();
    let wall = walls::generate_layer_walls(contact, &features, &configured.walls(), &mut budget())
        .unwrap();
    let fill_policy = configured.fill(contact.slab.index);
    let generated = fill::fill_region(
        fill::LayerInput {
            section: contact,
            walls: &wall,
        },
        &wall.residual_interior,
        fill::FillKind::InternalSolid,
        &features,
        &fill_policy,
        &mut budget(),
    )
    .unwrap();
    assert!(!generated.paths.is_empty());
    assert!(
        generated
            .paths
            .iter()
            .all(|path| path.stratum.top_z_mm == 6.12 && path.stratum.height_mm == 0.08)
    );
    let mut generation = l::FillGeneration::new(
        "model".into(),
        38,
        wall.residual_interior.clone(),
        l::ContactFillKind::InternalSolid,
        &configured.walls(),
        &fill_policy,
    )
    .unwrap();
    generation.section_policy = sections.section_policy;
    let (replayed, provenance) =
        l::generate_contact_fill(&frozen, &generation, &configured.limits).unwrap();
    assert_eq!(
        replayed.path_geometry_sha256,
        generated.path_geometry_sha256
    );
    assert_eq!(
        provenance.generation.section_policy,
        p::SectionPolicy::DeclaredPinContacts
    );
    generation.section_policy = p::SectionPolicy::Profile;
    let (wrong, _) = l::generate_contact_fill(&frozen, &generation, &configured.limits).unwrap();
    assert_ne!(wrong.path_geometry_sha256, generated.path_geometry_sha256);
}

#[test]
fn contact_layer_refinement_refuses_declared_gap_drift_without_moving_source() {
    let (_temp, frozen) = retained_pins(0.25);
    let exact = serde_json::to_vec(&frozen).unwrap();
    let refused = p::section_plan_with_policy(
        &frozen,
        &policy().accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut budget(),
    )
    .unwrap_err();
    assert_eq!(refused.code, "contact_plane_gap");
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), exact);
}

#[test]
fn retained_artwork_explicit_pins_preserve_source_and_refuse_unsupported_foundation() {
    let (temp, frozen) = retained_pins(0.24);
    let mut request = frozen.request().declaration().clone();
    // Build the existing artwork lifecycle around the unchanged 3MF model.
    // artwork_source retains its known input suffix through this fixture.
    artwork_source(&temp.0, &mut request);
    let frozen = m::freeze(&temp.0, request).unwrap();
    let original = frozen.request().declaration().objects.clone();
    assert_eq!(original.len(), 2);
    assert_eq!(original[1].role, m::ObjectRole::SacrificialPin);
    assert_eq!(
        frozen.request().declaration().resources.memory_bytes,
        512 * 1024 * 1024
    );
    let options = options(&temp, &frozen);
    let failure = n::run(&options).unwrap_err();
    assert_eq!(failure.code, "unsupported_foundation");
    let directory = failure
        .attempt
        .expect("failed native attempt must be retained");
    let result: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.join("result.json")).unwrap()).unwrap();
    assert_eq!(result["state"], "failed");
    assert_eq!(result["error"]["code"], "unsupported_foundation");
    assert!(!directory.join("native-package.json").exists());
    // The real source and its contact pieces survive even though most of the
    // shelf overhang cannot pass the independent foundation gate.
    let mut foundation: threedp_rs::native_foundation::FoundationReport =
        serde_json::from_slice(&fs::read(directory.join("foundation.json")).unwrap()).unwrap();
    let foundation_sha = std::mem::take(&mut foundation.sha256);
    assert_eq!(m::canonical_hash(&foundation).unwrap(), foundation_sha);
    assert_eq!(foundation.candidate_sha256, frozen.candidate_sha256());
    assert!(!foundation.pins.is_empty() && !foundation.model_roots.is_empty());
    assert!(foundation.model_roots.iter().any(|w| matches!(
        w.root,
        threedp_rs::native_foundation::ModelRoot::Unsupported { .. }
    )));
    let intent: d::DepositionPlan =
        serde_json::from_slice(&fs::read(directory.join("intent.json")).unwrap()).unwrap();
    assert_eq!(
        intent
            .manufacturing
            .single()
            .unwrap()
            .request()
            .declaration()
            .objects,
        original
    );
    let pins = intent
        .paths
        .values()
        .filter(|p| p.object_id == "designed_pins")
        .collect::<Vec<_>>();
    assert!(!pins.is_empty());
    assert!(pins.iter().all(|p| p.role == d::ExtrusionRole::Support));
    let purposes = intent
        .purposes
        .as_ref()
        .expect("Retained native route keeps generator purpose binding");
    assert!(
        purposes
            .recipes
            .iter()
            .all(|recipe| recipe.section_policy == p::SectionPolicy::DeclaredPinContacts)
    );
    assert!(
        pins.iter()
            .any(|path| purposes.paths.contains_key(&path.id))
    );
    for pin in pins
        .iter()
        .filter(|path| purposes.paths.contains_key(&path.id))
    {
        assert_eq!(
            purposes.paths[&pin.id].path_sha256,
            m::canonical_hash(pin).unwrap()
        );
    }

    // The failed attempt cannot claim scheduled commands or package replay.
    assert!(!directory.join("execution.json").exists());
    assert!(!directory.join("subspans.json").exists());
}

#[test]
fn retained_pin_wall_and_fill_producers_keep_support_role_and_exact_section_binding() {
    use threedp_rs::{fill, walls};
    let (_temp, frozen) = retained_pins(0.24);
    let configured = policy();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let sections = p::section_plan(&frozen, &configured.accuracy, &mut budget).unwrap();
    let pin = sections
        .objects
        .iter()
        .flatten()
        .find(|s| s.object.role == m::ObjectRole::SacrificialPin && s.slab.index == 0)
        .unwrap();
    let original = &frozen.request().declaration().objects[1];
    assert_eq!(&pin.object, original);
    let (_, features) = d::manufacturing_bindings(&frozen, &configured.limits).unwrap();
    let walls =
        walls::generate_layer_walls(pin, &features, &configured.walls(), &mut budget).unwrap();
    assert!(!walls.paths.is_empty());
    assert!(
        walls
            .paths
            .values()
            .all(|path| path.role == d::ExtrusionRole::Support && path.object_id == original.id)
    );
    let filled = fill::fill_region(
        fill::LayerInput {
            section: pin,
            walls: &walls,
        },
        &walls.residual_interior,
        fill::FillKind::InternalSolid,
        &features,
        &configured.fill(pin.slab.index),
        &mut budget,
    )
    .unwrap();
    assert!(!filled.paths.is_empty());
    assert!(
        filled
            .paths
            .iter()
            .all(|path| path.role == d::ExtrusionRole::Support && path.object_id == original.id)
    );
    assert_eq!(filled.source_sha256, original.geometry.artifact.sha256);
    assert_eq!(filled.slab, pin.slab);
    let mut protected = features.clone();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for path in &filled.paths {
        for point in &path.points {
            for axis in 0..2 {
                lo[axis] = lo[axis].min(point.0[axis] - path.bead.width_mm);
                hi[axis] = hi[axis].max(point.0[axis] + path.bead.width_mm);
            }
            lo[2] = lo[2].min(path.stratum.top_z_mm - path.bead.height_mm);
            hi[2] = hi[2].max(path.stratum.top_z_mm);
        }
    }
    protected.features.push(d::FeatureSelector {
        id: "forbid-actual-pin-fill".into(),
        object_id: original.id.clone(),
        geometry_sha256: original.geometry.artifact.sha256.clone(),
        bounds: d::BoundsMm {
            min: d::PointMm(lo),
            max: d::PointMm(hi),
        },
        rule: d::CoverageRule::Empty {
            forbidden_roles: vec![d::ObjectRole::SacrificialPin],
        },
    });
    let blocked = fill::fill_region(
        fill::LayerInput {
            section: pin,
            walls: &walls,
        },
        &walls.residual_interior,
        fill::FillKind::InternalSolid,
        &protected,
        &configured.fill(pin.slab.index),
        &mut budget,
    )
    .unwrap();
    assert!(blocked.issues.iter().any(|issue| {
        issue.code == "protected_opening_obstructed"
            && issue
                .feature_ids
                .iter()
                .any(|id| id == "forbid-actual-pin-fill")
    }));
    assert!(!blocked.complete_nominal_solid);
    // Accepting the declared pin role does not weaken exact source/wall binding.
    let mut stale_walls = walls.clone();
    stale_walls.section_sha256 = "0".repeat(64);
    let error = fill::fill_region(
        fill::LayerInput {
            section: pin,
            walls: &stale_walls,
        },
        &walls.residual_interior,
        fill::FillKind::InternalSolid,
        &features,
        &configured.fill(pin.slab.index),
        &mut budget,
    )
    .unwrap_err();
    assert_eq!(error.code, "fill_source_identity");
}

#[test]
fn missing_archived_source_refuses_even_if_original_still_exists() {
    let (temp, frozen) = source(false);
    let options = options(&temp, &frozen);
    let output = n::run(&options).unwrap();
    let directory = PathBuf::from(output.payload["attempt"].as_str().unwrap());
    let relocated = Temp::new();
    copy(&directory, &relocated.0);
    let manifest: Value =
        serde_json::from_slice(&fs::read(relocated.0.join("native-package.json")).unwrap())
            .unwrap();
    let (_, entry) = manifest["sources"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    let saved = relocated.0.join(entry["path"].as_str().unwrap());
    fs::remove_file(saved).unwrap();
    let failure = n::inspect_package(
        &relocated.0,
        output.payload["native_package"]["sha256"].as_str().unwrap(),
        &d::Limits::default(),
    )
    .unwrap_err();
    assert!([3, 5].contains(&failure.exit_code));
}

#[test]
fn retained_empty_pin_strata_keep_exact_residual_and_full_surface_stack() {
    use threedp_rs::{fill, walls};
    let (temp, frozen) = retained_pins(0.24);
    let original = serde_json::to_vec(&frozen).unwrap();
    let configured = policy();
    let sections = p::section_plan_with_policy(
        &frozen,
        &configured.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        &mut budget(),
    )
    .unwrap();
    let stack = sections
        .objects
        .iter()
        .find(|s| s[0].object.id == "designed_pins")
        .unwrap();
    assert_eq!(stack.len(), 51);
    let first_empty = stack
        .iter()
        .position(|s| s.polygons.regions.is_empty())
        .unwrap();
    assert_eq!(first_empty, 36);
    assert!(
        stack[first_empty..]
            .iter()
            .all(|s| s.polygons.regions.is_empty())
    );
    let (_, features) = d::manufacturing_bindings(&frozen, &configured.limits).unwrap();
    let mut work = budget();
    let walls = stack
        .iter()
        .map(|s| walls::generate_layer_walls(s, &features, &configured.walls(), &mut work).unwrap())
        .collect::<Vec<_>>();
    for (section, wall) in stack[first_empty..].iter().zip(&walls[first_empty..]) {
        assert!(wall.paths.is_empty());
        assert!(wall.coverage.regions.is_empty());
        assert!(wall.residual_interior.regions.is_empty());
        let mut exact_domain = section.polygons.clone();
        exact_domain.boundary_error_bound_mm = exact_domain
            .boundary_error_bound_mm
            .max(section.numerical_error_bound_mm);
        let expected = exact_domain
            .boolean(
                &wall.coverage,
                p::BooleanOp::Difference,
                &configured.accuracy,
                &mut work,
            )
            .unwrap();
        assert_eq!(wall.residual_interior, expected.polygons);
        assert!(wall.generated_topology.contains_key("residual_difference"));
        assert_eq!(
            wall.numerical_error_bound_mm,
            wall.residual_interior.boundary_error_bound_mm
        );
    }
    let inputs = stack
        .iter()
        .zip(&walls)
        .map(|(section, walls)| fill::LayerInput { section, walls })
        .collect::<Vec<_>>();
    let shells = fill::ShellPolicy {
        top_thickness_mm: configured.top_thickness_mm,
        bottom_thickness_mm: configured.bottom_thickness_mm,
        accuracy: configured.accuracy.clone(),
    };
    let surface = fill::classify_surfaces(&inputs, &shells, &mut work).unwrap();
    assert_eq!(surface.layers.len(), stack.len());
    write(&temp.0.join("pin-surfaces.json"), &surface);
    // Exact empty geometry is not permission to ignore forged uncertainty.
    let mut forged = walls.clone();
    forged[first_empty]
        .residual_interior
        .boundary_error_bound_mm += configured.accuracy.quantum_mm;
    let forged_inputs = stack
        .iter()
        .zip(&forged)
        .map(|(section, walls)| fill::LayerInput { section, walls })
        .collect::<Vec<_>>();
    let refusal = fill::classify_surfaces(&forged_inputs, &shells, &mut budget()).unwrap_err();
    assert_eq!(refusal.code, "fill_residual_changed");
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), original);
}

#[test]
fn zero_shell_exposed_solid_keeps_complete_output_without_false_internal_purpose() {
    // The existing real source binder constructs the complete 8x4x0.68 mm
    // spacer and all four captured-profile slabs. No source crop, artificial
    // layer product, profile change or budget increase is used here.
    let (temp, frozen) = source_height(false, 0.68);
    let frozen_sha = m::canonical_hash(&frozen).unwrap();
    let source_path = &frozen.request().declaration().objects[0]
        .geometry
        .artifact
        .path;
    let source_bytes = fs::read(source_path).unwrap();
    for (top, bottom, solid) in [(0., 0., true), (0., 0.68, false), (0.68, 0., false)] {
        let mut options = policy();
        options.top_thickness_mm = top;
        options.bottom_thickness_mm = bottom;
        options.solid = solid;
        let stages = temp.0.join(format!("zero-shell-{top}-{bottom}-{solid}"));
        fs::create_dir(&stages).unwrap();
        let prepared = n::compose(
            &frozen,
            &options,
            &machine(),
            &mut p::WorkBudget::new(&frozen.request().declaration().resources).unwrap(),
            |name, bytes| {
                fs::write(stages.join(name), bytes).unwrap();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(prepared.sections.objects.len(), 1);
        assert_eq!(prepared.sections.objects[0].len(), 4);
        assert_eq!(prepared.sections.slabs.len(), 4);
        assert!(prepared.audit.nominal_geometry_verified);
        assert!(prepared.sections.contact_layer_recipe.is_none());
        if solid {
            assert!(
                prepared
                    .fills
                    .iter()
                    .filter(|fill| fill.kind == threedp_rs::fill::FillKind::InternalSolid)
                    .count()
                    >= 2
            );
        }
        for fill in &prepared.fills {
            assert_eq!(
                fill.policy.axis,
                options.fill(fill.slab.index).axis,
                "a non-pinned complete solid retains the ordinary alternating axis"
            );
        }
        let last = prepared.sections.slabs.last().unwrap().index;
        let purposes = prepared.intent.purposes.as_ref().unwrap();
        let mut unbound_first = 0;
        let mut unbound_last = 0;
        let mut proved_internal = 0;
        let mut proved_surface = 0;
        let mut generated_count = 0;
        for wall in &prepared.walls.layers {
            for (id, path) in &wall.paths {
                generated_count += 1;
                assert_eq!(&prepared.intent.paths[id], path);
                assert_eq!(
                    purposes.paths[id].purpose,
                    d::NativePathPurpose::Wall {
                        offset_index: wall.wall_levels[id],
                    }
                );
            }
        }
        for product in &prepared.fills {
            let exposed_unproved = product.kind == threedp_rs::fill::FillKind::InternalSolid
                && ((product.slab.index == 0 && bottom == 0.)
                    || (product.slab.index == last && top == 0.));
            for path in &product.paths {
                generated_count += 1;
                // The omission applies to role evidence, never to generated
                // geometry, intended volume or source/feature memberships.
                assert_eq!(&prepared.intent.paths[&path.id], path);
                if exposed_unproved {
                    assert!(!purposes.paths.contains_key(&path.id));
                    if product.slab.index == 0 {
                        unbound_first += 1;
                    }
                    if product.slab.index == last {
                        unbound_last += 1;
                    }
                } else {
                    let proof = &purposes.paths[&path.id];
                    assert_eq!(proof.path_sha256, m::canonical_hash(path).unwrap());
                    assert_eq!(
                        proof.purpose,
                        d::NativePathPurpose::Fill { kind: product.kind }
                    );
                    if product.kind == threedp_rs::fill::FillKind::InternalSolid {
                        assert_eq!(proof.purpose.engine_role(), Some("Internal solid infill"));
                        proved_internal += 1;
                    } else {
                        assert!(matches!(
                            product.kind,
                            threedp_rs::fill::FillKind::Top | threedp_rs::fill::FillKind::Bottom
                        ));
                        proved_surface += 1;
                    }
                }
            }
        }
        assert_eq!(prepared.intent.paths.len(), generated_count);
        assert_eq!(unbound_first > 0, bottom == 0.);
        assert_eq!(unbound_last > 0, top == 0.);
        assert!(
            proved_internal > 0,
            "Actual interior slabs must retain useful purpose"
        );
        assert_eq!(proved_surface > 0, top > 0. || bottom > 0.);
        let mut unknown_commands = 0;
        let lines = prepared.output.gcode.lines().collect::<Vec<_>>();
        for command in &prepared.output.sidecar.commands {
            if command.origin.phase != l::Phase::Deposition {
                continue;
            }
            let id = command.origin.native_path.as_ref().unwrap();
            assert_eq!(command.native_purpose.as_ref(), purposes.paths.get(id));
            if !purposes.paths.contains_key(id) {
                assert_eq!(lines[command.line - 5], "; FEATURE: Unknown");
                unknown_commands += 1;
            }
        }
        assert!(unknown_commands >= unbound_first + unbound_last);
        assert_eq!(
            frozen_sha,
            m::canonical_hash(&prepared.intent.manufacturing).unwrap()
        );
        assert_eq!(source_bytes, fs::read(source_path).unwrap());
    }
}

// Predeclared FS03 decimal-output allowances, shared with sim_direct's small
// cases. This full-object check never crops to a layer, feature or path subset.
fn assert_complete_native_simulation_equivalence(prepared: &n::PreparedNative, stages: &Path) {
    use std::collections::BTreeSet;
    use threedp_rs::sim_engine::{direct as x, run::SimOptions};
    const COORD_MM: f64 = 1.1e-6;
    const VOLUME_MM3: f64 = 1e-6;
    const TIME_S: f64 = 1e-5;
    const FIELD_ABS: f64 = 1e-5;
    let opts = SimOptions {
        thermal: "lumped".into(),
        ambient_c: Some(35.),
        element_mm: 0.5,
        raster_mm: 0.1,
        max_elements: 200_000,
        ..Default::default()
    };
    assert!(opts.region.is_none());
    let input = x::DirectOptions::default();
    let before = m::canonical_hash(&prepared.execution).unwrap();
    let direct = x::simulate_execution(&prepared.execution, &opts, &input).unwrap();
    let emitted =
        x::simulate_emitted(&prepared.execution, &prepared.output, &opts, &input).unwrap();
    // Existing test's immutable failure workspace keeps these exact paired
    // diagnostics if any whole-plan invariant below fails.
    write(&stages.join("fs09-direct-report.json"), &direct.report);
    write(&stages.join("fs09-emitted-report.json"), &emitted.report);
    assert_eq!(m::canonical_hash(&prepared.execution).unwrap(), before);
    assert_eq!(
        direct.report["model_input_sha256"],
        emitted.report["model_input_sha256"]
    );
    assert!(!direct.view.is_empty());
    assert_eq!(direct.view.len(), emitted.view.len());
    assert_eq!(direct.view.cls, emitted.view.cls);
    assert_eq!(direct.view.outer, emitted.view.outer);
    assert_eq!(direct.view.tool, emitted.view.tool);
    for (field, a, b, tolerance) in [
        ("x0", &direct.view.x0, &emitted.view.x0, COORD_MM),
        ("y0", &direct.view.y0, &emitted.view.y0, COORD_MM),
        ("x1", &direct.view.x1, &emitted.view.x1, COORD_MM),
        ("y1", &direct.view.y1, &emitted.view.y1, COORD_MM),
        ("z", &direct.view.z, &emitted.view.z, COORD_MM),
        (
            "height",
            &direct.view.height,
            &emitted.view.height,
            COORD_MM,
        ),
        ("width", &direct.view.width, &emitted.view.width, FIELD_ABS),
        ("area", &direct.view.area, &emitted.view.area, FIELD_ABS),
        ("time", &direct.view.t, &emitted.view.t, TIME_S),
        (
            "substrate",
            &direct.view.substrate_c,
            &emitted.view.substrate_c,
            FIELD_ABS,
        ),
        ("weld", &direct.view.weld, &emitted.view.weld, FIELD_ABS),
        (
            "support",
            &direct.view.support,
            &emitted.view.support,
            FIELD_ABS,
        ),
        ("sag", &direct.view.sag, &emitted.view.sag, FIELD_ABS),
        (
            "flow_ratio",
            &direct.view.flow_ratio,
            &emitted.view.flow_ratio,
            FIELD_ABS,
        ),
    ] {
        for (index, (x, y)) in a.iter().zip(b).enumerate() {
            assert!(
                (x - y).abs() <= tolerance,
                "whole native {field}[{index}]: {x} vs {y}, bound {tolerance}; artifacts {}",
                stages.display()
            );
        }
    }
    let expected = prepared
        .execution
        .events
        .iter()
        .zip(&prepared.execution.origins)
        .filter(|(_, o)| o.phase == l::Phase::Deposition)
        .map(|(e, _)| (e.id.clone(), e.layer))
        .collect::<BTreeSet<_>>();
    assert!(!expected.is_empty());
    let expected_layers = expected
        .iter()
        .map(|(_, layer)| *layer)
        .collect::<BTreeSet<_>>();
    assert_eq!(expected_layers.len(), prepared.sections.slabs.len());
    assert!(expected_layers.len() > 1);
    for report in [&direct.report, &emitted.report] {
        let actual = report["deposition_input"]["moves"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| {
                let id = row["origin"]["layer_source_event_id"].as_str()?;
                let layer = usize::try_from(row["origin"]["layer"].as_u64()?).unwrap();
                (row["process"]["extrusion_mm"].as_f64().unwrap_or(0.) > 0.
                    && expected.contains(&(id.to_owned(), layer)))
                .then_some((id.to_owned(), layer))
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "Every original deposited event/layer must reach Engine input"
        );
        assert_eq!(report["optimizer_eligibility"]["eligible"], false);
        assert_eq!(report["execution_scope"]["complete"], false);
        assert!(
            !report["execution_scope"]["reasons"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(report["timing"]["total_time_s"].is_null());
        assert!(report["volume_accounting"]["simulated_delivered_mm3"].is_number());
    }
    for field in [
        "desired_known_mm3",
        "commanded_signed_known_mm3",
        "deposited_command_known_mm3",
        "simulated_delivered_mm3",
    ] {
        let a = direct.report["volume_accounting"][field].as_f64().unwrap();
        let b = emitted.report["volume_accounting"][field].as_f64().unwrap();
        assert!(
            (a - b).abs() <= VOLUME_MM3,
            "whole native {field}: {a} vs {b}"
        );
    }
    assert!(
        (direct.report["volume_accounting"]["desired_known_mm3"]
            .as_f64()
            .unwrap()
            - prepared.audit.desired_mm3)
            .abs()
            <= VOLUME_MM3
    );
    // Simulation cannot erase the captured-machine qualification gaps retained
    // by the whole native composition and independent final-output audit.
    assert!(!prepared.audit.complete && !prepared.audit.unresolved.is_empty());
}

// Source-declared contact partition tests are additive; the whole analytical
// direct-simulation hook and the original whole-pin acceptance remain unchanged.
fn contact_partition_recipe(
    frozen: &m::FrozenPlan,
    b: &mut p::WorkBudget,
) -> (l::FillGeneration, Vec<d::NativePath>, Vec<d::Dependency>) {
    use threedp_rs::{fill, walls};
    let configured = policy();
    let sections = p::section_plan_with_policy(
        frozen,
        &configured.accuracy,
        p::SectionPolicy::DeclaredPinContacts,
        b,
    )
    .unwrap();
    assert_eq!(sections.slabs.len(), 51);
    let object = sections
        .objects
        .iter()
        .find(|s| s[0].object.id == "model")
        .unwrap();
    let (_, features) = d::manufacturing_bindings(frozen, &configured.limits).unwrap();
    let wall_stack = object
        .iter()
        .map(|section| {
            walls::generate_layer_walls(section, &features, &configured.walls(), b).unwrap()
        })
        .collect::<Vec<_>>();
    let inputs = object
        .iter()
        .zip(&wall_stack)
        .map(|(section, walls)| fill::LayerInput { section, walls })
        .collect::<Vec<_>>();
    let shell = fill::ShellPolicy {
        top_thickness_mm: configured.top_thickness_mm,
        bottom_thickness_mm: configured.bottom_thickness_mm,
        accuracy: configured.accuracy.clone(),
    };
    let surface = fill::classify_surfaces(&inputs, &shell, b).unwrap();
    assert_eq!(
        (object[38].slab.bottom, object[38].slab.top),
        (604000, 612000)
    );
    assert!(!surface.layers[38].bottom.regions.is_empty());
    let mut recipe = l::FillGeneration::new(
        "model".into(),
        38,
        surface.layers[38].bottom.clone(),
        l::ContactFillKind::Bottom,
        &configured.walls(),
        &configured.fill(38),
    )
    .unwrap();
    recipe.section_policy = p::SectionPolicy::DeclaredPinContacts;
    recipe.fill_path_policy = fill::FillPathPolicy::DeclaredContacts;
    // Keep the complete real pin wall stack from the SAME FS04 product.
    // FS02 requires positive role-appropriate pin-tip coverage even when the
    // declared minimum is zero. This is not complete pin fill/foundation proof.
    let mut pin_paths = Vec::new();
    let mut pin_dependencies = Vec::new();
    for section in sections
        .objects
        .iter()
        .flatten()
        .filter(|s| s.object.role == m::ObjectRole::SacrificialPin)
    {
        let mut wall =
            walls::generate_layer_walls(section, &features, &configured.walls(), b).unwrap();
        assert_eq!(wall.source_sha256, section.object.geometry.artifact.sha256);
        for id in &wall.path_order {
            let path = wall.paths.remove(id).unwrap();
            assert_eq!(path.object_id, section.object.id);
            assert_eq!(path.role, d::ExtrusionRole::Support);
            pin_paths.push(path);
        }
        assert!(wall.paths.is_empty());
        pin_dependencies.extend(wall.dependencies);
    }
    assert!(
        pin_paths.iter().any(|p| p
            .memberships
            .iter()
            .flatten()
            .any(|m| { m.feature_id == "pin-tip" && m.end_fraction > m.start_fraction })),
        "Actual complete pin wall stack must cover its unchanged source tip feature"
    );
    (recipe, pin_paths, pin_dependencies)
}
fn partition_purpose(generation: &l::FillGeneration) -> d::NativeGenerationRecipe {
    use threedp_rs::fill;
    let configured = policy();
    let shell = fill::ShellPolicy {
        top_thickness_mm: configured.top_thickness_mm,
        bottom_thickness_mm: configured.bottom_thickness_mm,
        accuracy: configured.accuracy.clone(),
    };
    let mut recipe = d::NativeGenerationRecipe::fill(
        "model".into(),
        38,
        &configured.walls(),
        generation.target.clone(),
        fill::FillKind::Bottom,
        &configured.fill(38),
        &shell,
        configured.solid,
    );
    recipe.section_policy = generation.section_policy;
    recipe.fill_path_policy = generation.fill_path_policy;
    recipe
}
#[test]
fn retained_complete_source_contact_partition_preserves_all_line_material_and_replays() {
    use threedp_rs::fill;
    let (_temp, frozen) = retained_pins(0.24);
    let frozen_bytes = serde_json::to_vec(&frozen).unwrap();
    let source_bytes = frozen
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
    let limits = d::Limits::default();
    let mut b = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let (generation, pin_paths, pin_dependencies) = contact_partition_recipe(&frozen, &mut b);
    let (original, partition, proof) =
        l::generate_contact_fill_with_budget(&frozen, &generation, &limits, &mut b).unwrap();
    let partition =
        partition.expect("Actual complete shelf fill crosses its source-declared contact feature");
    let original_bytes = serde_json::to_vec(&original).unwrap();
    assert_eq!(
        partition.manufacturing_request_sha256,
        frozen.request_sha256()
    );
    assert_eq!(partition.candidate_sha256, frozen.candidate_sha256());
    assert_eq!(
        partition.original_fill_sha256,
        m::canonical_hash(&original).unwrap()
    );
    let mut partition_body = serde_json::to_value(&partition).unwrap();
    partition_body["sha256"] = json!("");
    assert_eq!(
        m::canonical_hash(&partition_body).unwrap(),
        partition.sha256
    );
    assert_eq!(
        proof.frozen_plan_sha256,
        m::canonical_hash(&frozen).unwrap()
    );
    assert_eq!(proof.result_sha256, partition.original_fill_sha256);
    assert_eq!(
        proof.contact_partition_sha256.as_deref(),
        Some(partition.sha256.as_str())
    );
    assert_eq!(proof.path_geometry_sha256, partition.sha256);
    assert_eq!(
        proof.generation.fill_path_policy,
        fill::FillPathPolicy::DeclaredContacts
    );
    assert!(partition.pieces.iter().any(|p| {
        p.complete_contact_features
            .contains(&"contact-bottom".into())
    }));
    assert!(
        partition
            .pieces
            .iter()
            .any(|p| p.complete_contact_features.is_empty())
    );
    assert!(
        partition.pieces.iter().any(|p| {
            p.source_box_capsule_features
                .contains(&"contact-bottom".into())
        }),
        "Actual unchanged source fill must retain a full-capsule inner fragment"
    );
    assert!(
        partition.pieces.iter().any(|p| {
            !p.complete_contact_features.is_empty() && p.source_box_capsule_features.is_empty()
        }),
        "Feature-boundary material must remain separate from the inset capsule"
    );
    let mut admitted = std::collections::BTreeMap::new();
    for path in &partition.paths {
        assert!(admitted.insert(path.id.clone(), path.clone()).is_none());
        assert_eq!(path.stratum.top_z_mm, 6.12);
        assert_eq!(path.bead.height_mm, 0.08);
        assert_eq!(path.role, d::ExtrusionRole::Model);
    }
    for parent in &original.paths {
        let pieces = partition
            .pieces
            .iter()
            .filter(|p| p.original_path_id == parent.id)
            .collect::<Vec<_>>();
        if pieces.is_empty() {
            assert_eq!(admitted.get(&parent.id), Some(parent));
            continue;
        }
        assert!(!admitted.contains_key(&parent.id));
        let mut total = 0.;
        for span in 0..parent.points.len() - 1 {
            let fragments = pieces
                .iter()
                .filter(|p| p.original_span == span)
                .collect::<Vec<_>>();
            assert_eq!(fragments.first().unwrap().start_fraction, 0.);
            assert_eq!(fragments.last().unwrap().end_fraction, 1.);
            for adjacent in fragments.windows(2) {
                assert_eq!(adjacent[0].end_fraction, adjacent[1].start_fraction);
                assert_eq!(
                    admitted[&adjacent[0].path_id].points[1],
                    admitted[&adjacent[1].path_id].points[0]
                );
                assert!(
                    partition
                        .dependencies
                        .iter()
                        .any(|e| e.before == adjacent[0].path_id && e.after == adjacent[1].path_id)
                );
            }
            assert_eq!(
                admitted[&fragments[0].path_id].points[0],
                parent.points[span]
            );
            assert_eq!(
                admitted[&fragments.last().unwrap().path_id].points[1],
                parent.points[span + 1]
            );
            for fragment in fragments {
                assert_eq!(
                    fragment.original_path_sha256,
                    m::canonical_hash(parent).unwrap()
                );
                let path = &admitted[&fragment.path_id];
                assert_eq!(path.bead, parent.bead);
                assert_eq!(path.material_id, parent.material_id);
                assert_eq!(path.tool, parent.tool);
                total += path.desired_volume_mm3;
                for feature in &fragment.source_box_capsule_features {
                    assert!(fragment.complete_contact_features.contains(feature));
                    let radius = path.bead.width_mm / 2.;
                    // Independent nominal capsule extrema; source feature and
                    // radius are unchanged, and no deposited-pin claim follows.
                    for point in &path.points {
                        assert!(point.0[0] - radius >= 112. && point.0[0] + radius <= 114.);
                        assert!(point.0[1] - radius >= 102. && point.0[1] + radius <= 106.);
                    }
                }
                for feature in &fragment.complete_contact_features {
                    assert!(path.memberships.iter().all(|m| {
                        m.iter().any(|m| {
                            &m.feature_id == feature
                                && m.start_fraction == 0.
                                && m.end_fraction == 1.
                        })
                    }));
                }
            }
        }
        assert!(
            (total - parent.desired_volume_mm3).abs()
                <= 64. * f64::EPSILON * parent.desired_volume_mm3.max(1.)
        );
    }
    let original_volume: f64 = original.paths.iter().map(|p| p.desired_volume_mm3).sum();
    let split_volume: f64 = partition.paths.iter().map(|p| p.desired_volume_mm3).sum();
    assert!((original_volume - split_volume).abs() <= 64. * f64::EPSILON * original_volume.max(1.));
    for path in &pin_paths {
        assert!(admitted.insert(path.id.clone(), path.clone()).is_none());
    }
    let mut dependencies = partition.dependencies.clone();
    dependencies.extend(pin_dependencies);
    let partition_result = m::canonical_hash(&(&original, &partition)).unwrap();
    let declared = partition
        .paths
        .iter()
        .map(|path| d::DeclaredPurpose {
            recipe: 0,
            path,
            // The fill producer declares the kind of the product it made.
            purpose: d::NativePathPurpose::Fill { kind: original.kind },
            result_sha256: partition_result.clone(),
        })
        .collect::<Vec<_>>();
    let intent = d::DepositionPlan::new(&frozen, admitted, dependencies, &limits)
        .unwrap()
        .with_purposes(&[partition_purpose(&generation)], &declared, &limits, &mut b)
        .unwrap();
    let bound = intent.purposes.as_ref().unwrap();
    assert_eq!(bound.paths.len(), partition.paths.len());
    for path in &partition.paths {
        assert_eq!(
            bound.paths[&path.id].path_sha256,
            m::canonical_hash(path).unwrap()
        );
        assert_eq!(
            bound.paths[&path.id].purpose,
            d::NativePathPurpose::Fill {
                kind: fill::FillKind::Bottom
            }
        );
    }
    intent.validate_with_budget(&limits, &mut b).unwrap();
    // The FS03 public reimport and its internal process replay use this same
    // source producer; all proof/product identities reproduce on the same budget.
    let (again, again_partition, again_proof) =
        l::generate_contact_fill_with_budget(&frozen, &generation, &limits, &mut b).unwrap();
    assert_eq!(again_proof, proof);
    assert_eq!(serde_json::to_vec(&again).unwrap(), original_bytes);
    assert_eq!(
        m::canonical_hash(&again_partition.unwrap()).unwrap(),
        m::canonical_hash(&partition).unwrap()
    );
    assert_eq!(serde_json::to_vec(&original).unwrap(), original_bytes);
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), frozen_bytes);
    for (path, bytes) in source_bytes {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}
#[test]
fn contact_partition_declarations_refuse_cropped_or_changed_material_and_lowering_refuses_lost_order() {
    let (_temp, frozen) = retained_pins(0.24);
    let limits = d::Limits::default();
    let mut b = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let (generation, pin_paths, pin_dependencies) = contact_partition_recipe(&frozen, &mut b);
    let (original, partition, proof) =
        l::generate_contact_fill_with_budget(&frozen, &generation, &limits, &mut b).unwrap();
    let partition = partition.unwrap();
    let recipe = partition_purpose(&generation);
    let result = m::canonical_hash(&(&original, &partition)).unwrap();
    // The fill producer's declarations: every partition fragment as generated.
    let declared = partition
        .paths
        .iter()
        .map(|path| d::DeclaredPurpose {
            recipe: 0,
            path,
            purpose: d::NativePathPurpose::Fill { kind: original.kind },
            result_sha256: result.clone(),
        })
        .collect::<Vec<_>>();
    let outside = partition
        .pieces
        .iter()
        .find(|p| p.complete_contact_features.is_empty())
        .unwrap();
    let inside = partition
        .pieces
        .iter()
        .find(|p| !p.complete_contact_features.is_empty())
        .unwrap();
    for action in 0..3 {
        let mut paths = partition
            .paths
            .iter()
            .map(|p| (p.id.clone(), p.clone()))
            .collect::<std::collections::BTreeMap<_, _>>();
        for path in &pin_paths {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
        let mut dependencies = partition.dependencies.clone();
        dependencies.extend(pin_dependencies.clone());
        if action == 0 {
            paths.remove(&outside.path_id);
            dependencies.retain(|e| e.before != outside.path_id && e.after != outside.path_id);
        } else if action == 1 {
            let path = paths.get_mut(&inside.path_id).unwrap();
            // Consistently funded shorter line, still a complete contact member.
            let delta = [
                path.points[1].0[0] - path.points[0].0[0],
                path.points[1].0[1] - path.points[0].0[1],
            ];
            path.points[0].0[0] += delta[0] * 0.01;
            path.points[0].0[1] += delta[1] * 0.01;
            let length = (path.points[1].0[0] - path.points[0].0[0])
                .hypot(path.points[1].0[1] - path.points[0].0[1]);
            path.desired_volume_mm3 = length * d::bead_area(&path.bead).unwrap();
        } else {
            dependencies.remove(0);
        }
        // new() computes a valid new intent hash; a fresh hash cannot hide
        // missing or changed material against the producer's declarations.
        let intent = d::DepositionPlan::new(&frozen, paths, dependencies, &limits).unwrap();
        let declaration = intent
            .clone()
            .with_purposes(&[recipe.clone()], &declared, &limits, &mut b);
        match action {
            0 => assert_eq!(declaration.unwrap_err().code, "purpose_path_missing"),
            1 => assert_eq!(declaration.unwrap_err().code, "purpose_path_mismatch"),
            // Traversal order is not a purpose; compose checks it against the
            // partition before declaring, and FS03 checks it again below.
            _ => assert!(declaration.is_ok()),
        }
        if action != 1 {
            // A genuinely separate consumer: a fresh valid changed intent,
            // actual foundation and actual native schedule. FS03 must reach its
            // partition check before accepting the selected contact.
            let selected = vec![inside.path_id.clone()];
            let foundation = threedp_rs::native_foundation::classify(
                &intent,
                &selected,
                &policy().accuracy,
                &limits,
                &mut b,
            )
            .unwrap();
            let order = pin_paths
                .iter()
                .chain(partition.paths.iter())
                .filter(|p| intent.paths.contains_key(&p.id))
                .map(|p| p.id.clone())
                .collect::<Vec<_>>();
            let schedule = d::ScheduledPlan::from_native(&intent, &order, &limits).unwrap();
            let failure = l::resolve_contact_process(
                &schedule,
                &foundation,
                &selected,
                std::slice::from_ref(&proof),
                &machine(),
                &limits,
            )
            .unwrap_err();
            assert_eq!(
                failure.code,
                if action == 0 {
                    "contact_partition_incomplete"
                } else {
                    "contact_partition_order"
                },
                "{failure:?}"
            );
        }
    }
}
#[test]
fn contact_partition_uses_source_gap_and_existing_work_cancellation_limits() {
    let (_temp, frozen) = retained_pins(0.24);
    let limits = d::Limits::default();
    let mut b = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let (generation, _, _) = contact_partition_recipe(&frozen, &mut b);
    b.cancel();
    let failure =
        l::generate_contact_fill_with_budget(&frozen, &generation, &limits, &mut b).unwrap_err();
    assert_eq!(failure.code, "cancelled");
    let (_wrong, drifted) = retained_pins(0.25);
    let original = serde_json::to_vec(&drifted).unwrap();
    let mut b = p::WorkBudget::new(&drifted.request().declaration().resources).unwrap();
    assert_eq!(
        l::generate_contact_fill_with_budget(&drifted, &generation, &limits, &mut b)
            .unwrap_err()
            .code,
        "contact_plane_gap"
    );
    assert_eq!(serde_json::to_vec(&drifted).unwrap(), original);
}
#[test]
fn whole_shelf_retains_contact_partitions_and_actual_unsupported_foundations() {
    let (temp, frozen) = retained_pins(0.24);
    let mut b = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let stages = temp.0.join("contact-partition-stages");
    fs::create_dir(&stages).unwrap();
    let result = n::compose(&frozen, &policy(), &machine(), &mut b, |name, bytes| {
        fs::write(stages.join(name), bytes).unwrap();
        Ok(())
    });
    // B1 actual pin fill and all unsupported shelf bridge spans remain hard.
    assert_eq!(
        result
            .err()
            .expect("Whole shelf is not qualified by a path split")
            .code,
        "unsupported_foundation"
    );
    let foundation: threedp_rs::native_foundation::FoundationReport =
        serde_json::from_slice(&fs::read(stages.join("foundation.json")).unwrap()).unwrap();
    assert!(
        !foundation.contact_foundations.is_empty(),
        "Source-declared contact pieces reach the unchanged complete-member predicate"
    );
    assert!(foundation.contact_foundations.iter().any(|w| matches!(
        &w.classification,
        threedp_rs::native_foundation::FoundationClass::ContactFoundedPendingProcess { coverage, .. }
            if coverage.status == threedp_rs::native_foundation::CoverageStatus::Covered
    )), "Actual unchanged rooted pin material must prove at least one inner contact; inspect {}",
        stages.join("foundation.json").display());
    assert!(foundation.model_roots.iter().any(|w| matches!(
        w.root,
        threedp_rs::native_foundation::ModelRoot::Unsupported { .. }
    )));
    let intent: d::DepositionPlan =
        serde_json::from_slice(&fs::read(stages.join("intent.json")).unwrap()).unwrap();
    for witness in &foundation.contact_foundations {
        let path = &intent.paths[&witness.path_id];
        assert!(path.memberships.iter().all(|s| {
            s.iter().any(|m| {
                m.feature_id == "contact-bottom" && m.start_fraction == 0. && m.end_fraction == 1.
            })
        }));
        assert_eq!(witness.path_sha256, m::canonical_hash(path).unwrap());
        assert!(
            witness
                .candidate_contacts
                .iter()
                .all(|c| c.declared_gap_mm == 0.24)
        );
    }
    assert!(fs::read_dir(&stages).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("contact-partition-")
    }));
}

fn source_section_bridge_request(
    case: &bridge_fixture::Case,
    policy: &n::NativePolicy,
    budget: &mut p::WorkBudget,
) -> n::NativeBridgeRequest {
    let sections = p::section_plan(&case.frozen, &policy.accuracy, budget).unwrap();
    let wall = walls::generate_walls(
        &case.frozen,
        &sections,
        &policy.walls(),
        &policy.limits,
        budget,
    )
    .unwrap();
    let birth = wall
        .layers
        .iter()
        .find(|layer| layer.slab.index == case.bridge_layer)
        .unwrap();
    assert!(
        !birth.paths.is_empty(),
        "normal birth-layer perimeter stays present"
    );
    let window = bridge_fixture::polygon([103., 100.], [113., 106.]);
    let source = sections
        .objects
        .iter()
        .flatten()
        .find(|s| s.slab == birth.slab && s.object.id == birth.object_id)
        .unwrap();
    let target = window
        .boolean(
            &source.polygons,
            p::BooleanOp::Intersection,
            &policy.accuracy,
            budget,
        )
        .unwrap()
        .polygons;
    assert!(!target.regions.is_empty());
    n::NativeBridgeRequest {
        object_id: "model".into(),
        layer_index: case.bridge_layer,
        target,
        policy: bridge_fixture::policy(),
    }
}

fn retain_bridge_failure_stages(
    case: &bridge_fixture::Case,
    stages: &std::collections::BTreeMap<String, Vec<u8>>,
) {
    let dir = case.dir.join("retained-stages");
    fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in stages {
        fs::write(dir.join(name), bytes).unwrap();
    }
    eprintln!("Bridge stages retained at {}", dir.display());
}

#[test]
fn complete_original_bridge_source_replaces_birth_fill_and_replays_actual_process() {
    let case = bridge_fixture::fixture(8., false);
    let mut policy = policy();
    // Keep the normal complete source and its original one-wall geometry.
    policy.scheduler.nozzle_tip_contact_component = Some("nozzle".into());
    let mut operation = bridge_fixture::budget();
    let request = source_section_bridge_request(&case, &policy, &mut operation);
    let mut stages = std::collections::BTreeMap::new();
    let prepared = n::compose_with_bridge(
        &case.frozen,
        &policy,
        &request,
        &machine(),
        &mut operation,
        |name, bytes| {
            assert!(stages.insert(name.to_owned(), bytes.to_vec()).is_none());
            Ok(())
        },
    );
    if let Err(error) = &prepared {
        retain_bridge_failure_stages(&case, &stages);
        eprintln!(
            "Bridge request target boundary error {:.9} mm; first failure {}: {}",
            request.target.boundary_error_bound_mm, error.code, error.message
        );
    }
    let prepared = prepared.unwrap();
    assert_eq!(
        case.frozen.request().declaration().resources,
        bridge_fixture::resources()
    );
    assert_eq!(prepared.sections.objects.len(), 1);
    assert_eq!(prepared.sections.objects[0].len(), 4);
    // compose can return Ok with retained strict quality=false. Save the same
    // named stages before that assertion so a failing full-source case has
    // operands without requiring the slower package route.
    if prepared.quality.iter().any(|q| !q.accepted) {
        retain_bridge_failure_stages(&case, &stages);
    }
    assert!(
        prepared.quality.iter().all(|q| q.accepted),
        "{:#?}",
        prepared.quality
    );
    let bridge = prepared
        .bridge
        .as_ref()
        .expect("actual circular birth product");
    assert!(!bridge.paths.is_empty());
    assert!(bridge.attempts.iter().any(|a| a.accepted_rows > 0));
    assert_eq!(bridge.selected_axis, fill::Axis::X);
    assert_eq!(bridge.paths.len(), 37, "anchored row inventory changed");
    assert_eq!(bridge.witnesses.len(), bridge.paths.len());
    assert_eq!(
        bridge.junction_paths.len(),
        2,
        "both internal source edges need a junction"
    );
    assert_eq!(
        bridge.junction_certificates.len(),
        bridge.junction_paths.len()
    );
    assert!(bridge.junction_overlap_area_mm2 > 0.);
    assert_eq!(
        bridge.junction_overlap_area_mm2,
        bridge.junction_overlap.area_mm2(&policy.accuracy).unwrap()
    );
    let q = p::Quantizer::new(&policy.accuracy).unwrap();
    let radius = q.tick(bridge.policy.diameter_mm / 2.).unwrap();
    let target_lo = bridge
        .target
        .regions
        .iter()
        .flat_map(|r| &r.outer.points)
        .map(|p| p.x)
        .min()
        .unwrap();
    let target_hi = bridge
        .target
        .regions
        .iter()
        .flat_map(|r| &r.outer.points)
        .map(|p| p.x)
        .max()
        .unwrap();
    let prior = &stages["bridge-prior-intent.json"];
    let prior: d::DepositionPlan = serde_json::from_slice(prior).unwrap();
    let mut junction_sides = std::collections::BTreeSet::new();
    for (path, certificate) in bridge
        .junction_paths
        .iter()
        .zip(&bridge.junction_certificates)
    {
        assert_eq!(certificate.path_id, path.id);
        assert_eq!(path.role, d::ExtrusionRole::Bridge);
        assert_eq!(path.points.len(), 2);
        assert!(
            certificate
                .supporting_paths
                .iter()
                .all(|id| prior.paths.contains_key(id))
        );
        assert!(!certificate.supporting_paths.is_empty());
        assert_eq!(prepared.intent.paths.get(&path.id), Some(path));
        assert!(prepared.intent.dependencies.iter().any(
            |edge| edge.after == path.id && certificate.supporting_paths.contains(&edge.before)
        ));
        let x0 = q.tick(path.points[0].0[0]).unwrap();
        let x1 = q.tick(path.points[1].0[0]).unwrap();
        assert_eq!(x0, x1, "junction follows an internal straight edge");
        assert!(junction_sides.insert(x0));
        assert!(
            x0 - radius == target_lo || x0 + radius == target_hi,
            "junction footprint must touch its exact target edge"
        );
        assert!(
            prepared
                .foundation
                .models
                .iter()
                .any(|model| model.path_id == path.id
                    && matches!(&model.classification,
                f::FoundationClass::SupportedJunctionPendingProcess { witness }
                    if witness == certificate))
        );
        assert!(
            prepared
                .intent
                .purposes
                .as_ref()
                .unwrap()
                .paths
                .get(&path.id)
                .is_some_and(|a| matches!(a.purpose, d::NativePathPurpose::SupportedJunction))
        );
        let process = prepared.execution.options.bridge_process.as_ref().unwrap();
        assert_eq!(
            process.seeds[&path.id].kind,
            l::NativeProcessKind::SupportedJunction
        );
    }
    assert_eq!(junction_sides.len(), 2);
    assert!(junction_sides.contains(&(target_lo + radius)));
    assert!(junction_sides.contains(&(target_hi - radius)));
    let line_volume: f64 = bridge
        .paths
        .iter()
        .chain(&bridge.junction_paths)
        .map(|p| p.desired_volume_mm3)
        .sum();
    assert!(
        (bridge.desired_volume_mm3 - line_volume).abs() < 1e-8,
        "every junction line is charged once"
    );
    assert!(
        bridge.excess.regions.is_empty(),
        "junctions remain inside bridge-owned target"
    );
    for row in &bridge.paths {
        assert!(
            prepared
                .intent
                .purposes
                .as_ref()
                .unwrap()
                .paths
                .get(&row.id)
                .is_some_and(|a| matches!(a.purpose, d::NativePathPurpose::AnchoredBridge))
        );
        assert_eq!(
            prepared
                .execution
                .options
                .bridge_process
                .as_ref()
                .unwrap()
                .seeds[&row.id]
                .kind,
            l::NativeProcessKind::AnchoredBridge
        );
    }
    assert_eq!(prepared.foundation.bridge_foundations.len(), 1);
    assert!(
        prepared.intent.purposes.is_some(),
        "ordinary remaining fill must replay"
    );
    assert!(
        prepared
            .execution
            .options
            .bridge_process
            .as_ref()
            .is_some_and(|p| !p.seeds.is_empty())
    );
    let birth = &prepared.surfaces[0].layers[case.bridge_layer as usize];
    let birth_fills: Vec<_> = prepared
        .fills
        .iter()
        .filter(|fill| fill.slab.index == case.bridge_layer)
        .collect();
    assert_eq!(birth_fills.len(), 6, "all carved top regions stay retained");
    let backed: Vec<_> = birth_fills
        .iter()
        .filter(|f| f.junction_backing.is_some())
        .collect();
    assert_eq!(
        backed.len(),
        2,
        "only two pillar components use actual J0 backing"
    );
    for product in &backed {
        let proof = product.junction_backing.as_ref().unwrap();
        assert_eq!(proof.generation_sha256, bridge.sha256);
        assert_eq!(proof.junction_path_ids.len(), bridge.junction_paths.len());
        assert_eq!(
            proof.overlap_nominal_area_mm2,
            proof.overlap.area_mm2(&policy.accuracy).unwrap()
        );
        assert!(proof.overlap_nominal_area_mm2 > 0.);
        assert_eq!(
            proof.bridge_overlap_nominal_area_mm2,
            proof.bridge_overlap.area_mm2(&policy.accuracy).unwrap()
        );
        assert!(proof.bridge_overlap_nominal_area_mm2 > 0.);
        let independently_replayed_overlap = product
            .coverage
            .boolean(
                &bridge.coverage,
                p::BooleanOp::Intersection,
                &policy.accuracy,
                &mut bridge_fixture::budget(),
            )
            .unwrap()
            .polygons;
        assert_eq!(proof.bridge_overlap, independently_replayed_overlap);
        assert_eq!(
            m::canonical_hash(&proof.bridge_overlap).unwrap(),
            m::canonical_hash(&independently_replayed_overlap).unwrap()
        );
        assert_eq!(
            proof.bridge_overlap_nominal_area_mm2,
            independently_replayed_overlap
                .area_mm2(&policy.accuracy)
                .unwrap()
        );
        assert_eq!(
            proof.bridge_overlap_area_height_proxy_mm3,
            proof.bridge_overlap_nominal_area_mm2 * q.mm(product.slab.top - product.slab.bottom)
        );
        assert!(
            proof
                .overlap_distance
                .as_ref()
                .is_some_and(|d| d.maximum_distance_upper_bound_mm <= policy.wall_overlap_mm)
        );
        assert!(product.excess.regions.is_empty());
        assert!(matches!(
            product.general_solid.as_ref().map(|g| &g.center_rule),
            Some(fill::CenterRule::BackedRectangleCorners { .. })
                | Some(fill::CenterRule::BackedRectangleComponents { .. })
        ));
    }
    // Prove a continuous seam only along the actual straight contour span.
    // Extending this rectangle to the component's rounded end caps would
    // demand material outside both real circular sweeps.
    for product in backed {
        let target_min = product
            .target
            .regions
            .iter()
            .flat_map(|region| &region.outer.points)
            .map(|point| point.x)
            .min();
        let target_max = product
            .target
            .regions
            .iter()
            .flat_map(|region| &region.outer.points)
            .map(|point| point.x)
            .max();
        let edge = if target_max == Some(target_lo) {
            target_lo
        } else if target_min == Some(target_hi) {
            target_hi
        } else {
            panic!("backed fill must own one actual bridge partition edge");
        };
        let junction = bridge
            .junction_paths
            .iter()
            .min_by_key(|path| q.tick(path.points[0].0[0]).unwrap().abs_diff(edge))
            .unwrap();
        assert_eq!(junction.points.len(), 2);
        let junction_x = q.tick(junction.points[0].0[0]).unwrap();
        assert_eq!(junction_x, q.tick(junction.points[1].0[0]).unwrap());
        let contour = &product.paths[0];
        let straight = contour
            .points
            .windows(2)
            .filter(|pair| pair[0].0[0] == pair[1].0[0] && pair[0].0[1] != pair[1].0[1])
            .min_by_key(|pair| q.tick(pair[0].0[0]).unwrap().abs_diff(junction_x))
            .expect("actual boundary contour has a straight seam span");
        let contour_x = q.tick(straight[0].0[0]).unwrap();
        assert!(contour_x.min(junction_x) < edge && edge < contour_x.max(junction_x));
        let contour_y = [
            q.tick(straight[0].0[1]).unwrap(),
            q.tick(straight[1].0[1]).unwrap(),
        ];
        let junction_y = [
            q.tick(junction.points[0].0[1]).unwrap(),
            q.tick(junction.points[1].0[1]).unwrap(),
        ];
        let y_lo = contour_y[0]
            .min(contour_y[1])
            .max(junction_y[0].min(junction_y[1]));
        let y_hi = contour_y[0]
            .max(contour_y[1])
            .min(junction_y[0].max(junction_y[1]));
        assert!(y_lo < y_hi);
        let x_lo = contour_x.min(junction_x);
        let x_hi = contour_x.max(junction_x);
        let mut seam_budget = bridge_fixture::budget();
        let corridor = p::PolygonSet::from_rings(
            vec![p::Ring {
                points: vec![
                    p::Point { x: x_lo, y: y_lo },
                    p::Point { x: x_hi, y: y_lo },
                    p::Point { x: x_hi, y: y_hi },
                    p::Point { x: x_lo, y: y_hi },
                ],
            }],
            &policy.accuracy,
            &mut seam_budget,
        )
        .unwrap();
        let missing_from = |bridge_coverage: &p::PolygonSet| {
            let mut budget = bridge_fixture::budget();
            let combined = product
                .coverage
                .boolean(
                    bridge_coverage,
                    p::BooleanOp::Union,
                    &policy.accuracy,
                    &mut budget,
                )
                .unwrap()
                .polygons;
            corridor
                .boolean(
                    &combined,
                    p::BooleanOp::Difference,
                    &policy.accuracy,
                    &mut budget,
                )
                .unwrap()
                .polygons
        };
        assert!(
            missing_from(&bridge.coverage).regions.is_empty(),
            "actual fill plus bridge must cover the whole straight seam corridor"
        );
        let overlap = &product.junction_backing.as_ref().unwrap().overlap;
        let actual_overlap = product
            .coverage
            .boolean(
                &bridge.junction_coverage,
                p::BooleanOp::Intersection,
                &policy.accuracy,
                &mut bridge_fixture::budget(),
            )
            .unwrap()
            .polygons;
        assert_eq!(&actual_overlap, overlap);
        assert_eq!(
            m::canonical_hash(&actual_overlap).unwrap(),
            m::canonical_hash(overlap).unwrap()
        );
        assert!(overlap.area_mm2(&policy.accuracy).unwrap() > 0.);
        assert_eq!(overlap.regions.len(), 1);
        assert!(overlap.regions[0].holes.is_empty());
        // The one-tick-inside-bridge scanline proves continuous positive
        // fill/J0 overlap through the straight seam. Intersections are exact
        // rational tick positions; half-open x crossings count a vertex once.
        let scan_x = edge + if contour_x < junction_x { 1 } else { -1 };
        let ring = &overlap.regions[0].outer.points;
        let mut cuts = Vec::<(i128, i128)>::new();
        for (a, z) in ring
            .iter()
            .zip(ring.iter().cycle().skip(1))
            .take(ring.len())
        {
            if (a.x <= scan_x && scan_x < z.x) || (z.x <= scan_x && scan_x < a.x) {
                let den = i128::from(z.x - a.x);
                let num = i128::from(a.y) * den + i128::from(scan_x - a.x) * i128::from(z.y - a.y);
                cuts.push(if den < 0 { (-num, -den) } else { (num, den) });
            }
        }
        cuts.sort_unstable_by(|a, z| (a.0 * z.1).cmp(&(z.0 * a.1)));
        assert_eq!(
            cuts.len(),
            2,
            "actual J0 overlap must have one continuous seam interval"
        );
        assert!(
            cuts[0].0 <= i128::from(y_lo) * cuts[0].1 && cuts[1].0 >= i128::from(y_hi) * cuts[1].1,
            "actual fill/J0 overlap must span the whole straight seam interval"
        );

        // Shift only the test operand away by more than the measured fill
        // beyond-target reach. The same continuous check must locate a real
        // gap; no new generated path, root or acceptance allowance is made.
        let distance = product
            .junction_backing
            .as_ref()
            .unwrap()
            .overlap_distance
            .as_ref()
            .unwrap()
            .maximum_distance_upper_bound_mm;
        let shift = q.tick(distance).unwrap().checked_add(1).unwrap()
            * if contour_x < junction_x { 1 } else { -1 };
        let mut shifted_bridge = bridge.coverage.clone();
        for region in &mut shifted_bridge.regions {
            for point in &mut region.outer.points {
                point.x = point.x.checked_add(shift).unwrap();
            }
            for hole in &mut region.holes {
                for point in &mut hole.points {
                    point.x = point.x.checked_add(shift).unwrap();
                }
            }
        }
        for point in &mut shifted_bridge.generated_hole_contacts {
            point.x = point.x.checked_add(shift).unwrap();
        }
        shifted_bridge
            .validate(&policy.accuracy, &mut seam_budget)
            .unwrap();
        assert!(
            !missing_from(&shifted_bridge).regions.is_empty(),
            "a shifted real bridge sweep must expose a continuous seam gap"
        );
    }
    assert!(
        birth_fills
            .iter()
            .all(|fill| fill.target.regions.len() == 1)
    );
    let carved_top = birth
        .top
        .boolean(
            &bridge.target,
            p::BooleanOp::Difference,
            &policy.accuracy,
            &mut bridge_fixture::budget(),
        )
        .unwrap()
        .polygons;
    assert_eq!(carved_top.regions.len(), birth_fills.len());
    for (index, fill) in birth_fills.iter().enumerate() {
        assert_eq!(fill.target.regions[0], carved_top.regions[index]);
        assert_eq!(fill.target.quantum_mm, carved_top.quantum_mm);
        assert_eq!(
            fill.target.boundary_error_bound_mm,
            carved_top.boundary_error_bound_mm
        );
    }
    assert_eq!(
        birth_fills
            .iter()
            .filter(|fill| fill.paths.is_empty())
            .count(),
        4
    );
    assert!(
        birth_fills
            .iter()
            .filter(|fill| fill.paths.is_empty())
            .all(|fill| {
                fill.issues
                    .iter()
                    .any(|issue| issue.code == "incomplete_solid")
            })
    );
    for (index, left) in birth_fills.iter().enumerate() {
        for right in &birth_fills[index + 1..] {
            assert!(
                left.target
                    .boolean(
                        &right.target,
                        p::BooleanOp::Intersection,
                        &policy.accuracy,
                        &mut bridge_fixture::budget(),
                    )
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty(),
                "carved surface components must not overlap"
            );
            assert!(
                left.coverage
                    .boolean(
                        &right.coverage,
                        p::BooleanOp::Intersection,
                        &policy.accuracy,
                        &mut bridge_fixture::budget(),
                    )
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty(),
                "independent region beads must not double-deposit"
            );
        }
    }
    let mut remaining = p::PolygonSet::empty();
    for fill in birth_fills {
        let overlap = fill
            .target
            .boolean(
                &bridge.target,
                p::BooleanOp::Intersection,
                &policy.accuracy,
                &mut bridge_fixture::budget(),
            )
            .unwrap()
            .polygons;
        assert!(
            overlap.regions.is_empty(),
            "ordinary birth fill doubles bridge ownership"
        );
        remaining = remaining
            .boolean(
                &fill.target,
                p::BooleanOp::Union,
                &policy.accuracy,
                &mut bridge_fixture::budget(),
            )
            .unwrap()
            .polygons;
    }
    let mut original = birth.top.clone();
    for domain in [&birth.bottom, &birth.internal_solid, &birth.sparse] {
        original = original
            .boolean(
                domain,
                p::BooleanOp::Union,
                &policy.accuracy,
                &mut bridge_fixture::budget(),
            )
            .unwrap()
            .polygons;
    }
    let expected_remaining = original
        .boolean(
            &bridge.target,
            p::BooleanOp::Difference,
            &policy.accuracy,
            &mut bridge_fixture::budget(),
        )
        .unwrap()
        .polygons;
    let missing = expected_remaining
        .boolean(
            &remaining,
            p::BooleanOp::Difference,
            &policy.accuracy,
            &mut bridge_fixture::budget(),
        )
        .unwrap()
        .polygons;
    let added = remaining
        .boolean(
            &expected_remaining,
            p::BooleanOp::Difference,
            &policy.accuracy,
            &mut bridge_fixture::budget(),
        )
        .unwrap()
        .polygons;
    assert!(
        missing.regions.is_empty() && added.regions.is_empty(),
        "every ordinary birth component must exactly partition the unowned source domain"
    );
    let partition = prepared
        .bridge_wall_partition
        .as_ref()
        .expect("selected FS05 wall");
    assert_eq!(partition.bridge_generation_sha256, bridge.sha256);
    assert_eq!(
        prepared.quality[case.bridge_layer as usize]
            .selected_wall_partition_sha256
            .as_deref(),
        Some(partition.sha256.as_str())
    );
    let source_wall = prepared
        .walls
        .layers
        .iter()
        .find(|w| w.slab.index == case.bridge_layer)
        .unwrap();
    assert_eq!(
        partition.original_wall_sha256,
        m::canonical_hash(source_wall).unwrap()
    );
    for fill in prepared
        .fills
        .iter()
        .filter(|fill| fill.slab.index == case.bridge_layer)
    {
        assert_eq!(fill.object_id, source_wall.object_id);
        assert_eq!(fill.source_sha256, source_wall.source_sha256);
        assert_eq!(fill.section_sha256, source_wall.section_sha256);
        assert_eq!(fill.wall_input_sha256, partition.original_wall_sha256);
        assert!(matches!(fill.kind, fill::FillKind::Top));
    }
    for id in source_wall.paths.keys() {
        assert!(
            !prepared.intent.paths.contains_key(id),
            "full birth wall would double-deposit"
        );
    }
    assert!(!partition.pieces.is_empty());
    for source_path in source_wall.paths.values() {
        let pieces: Vec<_> = partition
            .pieces
            .iter()
            .filter(|piece| piece.original_path_id == source_path.id)
            .collect();
        assert!(!pieces.is_empty());
        for span in 0..source_path.points.len() - 1 {
            let fragments: Vec<_> = pieces
                .iter()
                .filter(|piece| piece.original_span == span)
                .collect();
            assert!(!fragments.is_empty());
            assert_eq!(fragments.first().unwrap().start_fraction, 0.);
            assert_eq!(fragments.last().unwrap().end_fraction, 1.);
            for pair in fragments.windows(2) {
                assert_eq!(pair[0].end_fraction, pair[1].start_fraction);
            }
        }
        let volume: f64 = pieces.iter().map(|piece| piece.desired_volume_mm3).sum();
        assert!((volume - source_path.desired_volume_mm3).abs() < 1e-8);
    }
    assert!(partition.bridge_owned_wall_volume_mm3 > 0.);
    assert!(partition.retained_wall_volume_mm3 > 0.);
    assert!(
        (partition.original_wall_volume_mm3
            - partition.retained_wall_volume_mm3
            - partition.bridge_owned_wall_volume_mm3)
            .abs()
            < 1e-8
    );
    assert!(
        (partition.replacement_material_delta_mm3 - partition.bridge_row_volume_mm3
            + partition.bridge_owned_wall_volume_mm3)
            .abs()
            < 1e-8
    );
    for piece in &partition.pieces {
        if piece.retained_path_id.is_none() {
            assert!(
                !prepared.intent.paths.contains_key(&piece.path_id),
                "bridge-owned wall material must not also be deposited"
            );
            let parent = &source_wall.paths[&piece.original_path_id];
            let span = &parent.points[piece.original_span..=piece.original_span + 1];
            for fraction in [
                piece.start_fraction,
                (piece.start_fraction + piece.end_fraction) / 2.,
                piece.end_fraction,
            ] {
                let point = [
                    span[0].0[0] + fraction * (span[1].0[0] - span[0].0[0]),
                    span[0].0[1] + fraction * (span[1].0[1] - span[0].0[1]),
                ];
                let nearest = bridge
                    .paths
                    .iter()
                    .map(|row| {
                        let a = row.points[0].0;
                        let z = row.points[1].0;
                        let dx = z[0] - a[0];
                        let dy = z[1] - a[1];
                        let t = (((point[0] - a[0]) * dx + (point[1] - a[1]) * dy)
                            / (dx * dx + dy * dy))
                            .clamp(0., 1.);
                        (point[0] - a[0] - t * dx).hypot(point[1] - a[1] - t * dy)
                    })
                    .fold(f64::INFINITY, f64::min);
                assert!(
                    nearest <= parent.bead.width_mm / 2.,
                    "owned point {point:?} lacks an accepted bridge row: {nearest}"
                );
            }
        }
        if let Some(id) = &piece.retained_path_id {
            let actual = prepared
                .intent
                .paths
                .get(id)
                .expect("selected wall fragment");
            assert_eq!(actual.desired_volume_mm3, piece.desired_volume_mm3);
            assert_eq!(actual.role, d::ExtrusionRole::Model);
        }
    }
    assert!(
        prepared
            .intent
            .paths
            .values()
            .filter(|p| p.role == d::ExtrusionRole::Model
                && p.stratum.top_z_mm
                    == p::Quantizer::new(&policy.accuracy)
                        .unwrap()
                        .mm(prepared.sections.slabs[case.bridge_layer as usize].top))
            .flat_map(|p| p.points.windows(2))
            .all(|segment| segment[0].0[0].max(segment[1].0[0]) <= 104.
                || segment[0].0[0].min(segment[1].0[0]) >= 112.),
        "no birth-layer ordinary Model segment may overlap the open 8 mm air gap"
    );
    assert_eq!(bridge.selected_axis, fill::Axis::X);
    for slab in &prepared.sections.slabs {
        let q = p::Quantizer::new(&policy.accuracy).unwrap();
        assert!(
            prepared
                .intent
                .paths
                .values()
                .any(|path| path.stratum.top_z_mm == q.mm(slab.top))
        );
    }
    assert!(
        prepared
            .intent
            .paths
            .values()
            .any(|path| path.role == d::ExtrusionRole::Bridge)
    );
    let saved: d::DepositionPlan = serde_json::from_slice(&stages["intent.json"]).unwrap();
    saved.validate(&policy.limits).unwrap();
    assert_eq!(saved, prepared.intent);
    // A recipe rewritten to name a different J0 product after its paths were
    // declared no longer matches the generation those declarations name.
    let mut forged_intent = prepared.intent.clone();
    let mut binding = serde_json::to_value(forged_intent.purposes.as_ref().unwrap()).unwrap();
    let mut changed = 0;
    for recipe in binding["recipes"].as_array_mut().unwrap() {
        if recipe["product"].is_object()
            && !recipe["product"]["fill"]["junction_backing_generation"].is_null()
        {
            recipe["product"]["fill"]["junction_backing_generation"] =
                json!("forged-junction-generation");
            changed += 1;
            break;
        }
    }
    assert_eq!(changed, 1);
    forged_intent.purposes = Some(serde_json::from_value(binding).unwrap());
    forged_intent.sha256 = forged_intent.content_hash().unwrap();
    assert_eq!(
        forged_intent.validate(&policy.limits).unwrap_err().code,
        "purpose_generation_mismatch"
    );
    let audited = l::audit(
        &prepared.execution,
        prepared.output.gcode.as_bytes(),
        &prepared.output.sidecar,
        &policy.limits,
    )
    .unwrap();
    assert!(audited.nominal_geometry_verified);
    let junction_id = &bridge.junction_paths[0].id;
    assert!(matches!(
        &prepared
            .foundation
            .models
            .iter()
            .find(|m| &m.path_id == junction_id)
            .unwrap()
            .classification,
        f::FoundationClass::SupportedJunctionPendingProcess { .. }
    ));
    let mut forged_process = prepared
        .execution
        .options
        .bridge_process
        .as_ref()
        .unwrap()
        .clone();
    forged_process.seeds.get_mut(junction_id).unwrap().kind = l::NativeProcessKind::AnchoredBridge;
    forged_process.sha256 = forged_process.content_hash().unwrap();
    assert_eq!(
        forged_process
            .verify(
                &prepared.intent,
                &prepared.foundation,
                &machine(),
                &policy.limits,
                &mut bridge_fixture::budget()
            )
            .unwrap_err()
            .code,
        "bridge_process_mismatch"
    );
    let bridge_scope = audited
        .unresolved
        .iter()
        .find(|reason| reason.starts_with("bridge_process/scope:"))
        .expect("bridge scope stays physically open");
    assert!(prepared.gates.iter().any(|gate| gate.stage == "lowering"
        && gate.code == "unresolved_execution"
        && gate.message == bridge_scope.as_str()));
    assert_eq!(
        audited.native_process["emitted_bridge_foundation"]["state"],
        "explicit_circular_candidate_reproved"
    );
    let expected: f64 = prepared
        .intent
        .paths
        .values()
        .map(|p| p.desired_volume_mm3)
        .sum();
    assert!((audited.desired_mm3 - expected).abs() < 1e-8);
    assert!(
        !audited.complete,
        "physical/machine qualification remains open"
    );
    assert!(
        prepared
            .gates
            .iter()
            .any(|g| g.code == "comparative_bounds_unverified")
    );
}

#[test]
fn complete_original_bridge_source_uses_actual_rooted_pillar_fill_widths() {
    let case = bridge_fixture::fixture(8., false);
    let mut policy = policy();
    policy.scheduler.nozzle_tip_contact_component = Some("nozzle".into());
    let mut operation = bridge_fixture::budget();
    let request = source_section_bridge_request(&case, &policy, &mut operation);
    let mut stages = std::collections::BTreeMap::new();
    // This is a bridge producer regression. Later whole-source quality and
    // resource gates remain the separate complete positive above.
    let _whole = n::compose_with_bridge(
        &case.frozen,
        &policy,
        &request,
        &machine(),
        &mut operation,
        |name, bytes| {
            assert!(stages.insert(name.to_owned(), bytes.to_vec()).is_none());
            Ok(())
        },
    );
    let prior: serde_json::Value = serde_json::from_slice(
        stages
            .get("bridge-prior-intent.json")
            .expect("actual prior deposition retained"),
    )
    .unwrap();
    let foundation: serde_json::Value = serde_json::from_slice(
        stages
            .get("bridge-prior-foundation.json")
            .expect("actual prior foundation retained"),
    )
    .unwrap();
    let q = p::Quantizer::new(&policy.accuracy).unwrap();
    let off_grid_rooted = foundation["model_roots"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|root| {
            let Some(id) = root["path_id"].as_str() else {
                return false;
            };
            if !id.starts_with("fill:model:2:internal_solid:")
                || root["top_z_mm"] != serde_json::json!(0.52)
                || root["root"]["kind"] != "prior_model_deposition"
            {
                return false;
            }
            let width = prior["paths"][id]["bead"]["width_mm"]
                .as_f64()
                .expect("actual rooted fill width");
            q.mm(q.tick(width).unwrap()) != width
        })
        .count();
    assert_eq!(
        off_grid_rooted, 22,
        "the original two-pillar fills are present"
    );
    let bridge: serde_json::Value = serde_json::from_slice(
        stages
            .get("bridge.json")
            .expect("actual bridge stage retained"),
    )
    .unwrap();
    assert_eq!(bridge["selected_axis"], "x");
    let accepted = bridge["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|attempt| attempt["axis"] == "x")
        .unwrap()["accepted_rows"]
        .as_u64()
        .unwrap();
    assert_eq!(
        accepted, 37,
        "actual rooted-width X bridge row count changed"
    );
    let anchored_by_actual_fills = bridge["witnesses"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|witness| {
            witness["anchors"].as_array().unwrap().iter().all(|anchor| {
                anchor["supporting_paths"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|id| {
                        id.as_str()
                            .unwrap()
                            .starts_with("fill:model:2:internal_solid:")
                    })
            })
        })
        .count();
    assert!(
        anchored_by_actual_fills >= 25,
        "only {anchored_by_actual_fills} rows use both actual rooted pillar fills"
    );
}

#[test]
fn complete_source_without_real_right_pillar_never_mints_a_bridge_anchor() {
    let case = bridge_fixture::fixture_without_right_pillar(8.);
    let mut policy = policy();
    policy.scheduler.nozzle_tip_contact_component = Some("nozzle".into());
    let mut operation = bridge_fixture::budget();
    let request = source_section_bridge_request(&case, &policy, &mut operation);
    let mut stages = std::collections::BTreeMap::new();
    let outcome = n::compose_with_bridge(
        &case.frozen,
        &policy,
        &request,
        &machine(),
        &mut operation,
        |name, bytes| {
            stages.insert(name.to_owned(), bytes.to_vec());
            Ok(())
        },
    );
    retain_bridge_failure_stages(&case, &stages);
    let error = outcome
        .err()
        .expect("missing real right pillar must refuse");
    if error.code != "missing_rooted_anchor" {
        if let Some(bytes) = stages.get("bridge.json") {
            let product: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            eprintln!(
                "Bridge attempts before unexpected {}: {}",
                error.code,
                serde_json::to_string_pretty(&product["attempts"]).unwrap()
            );
        }
    }
    assert_eq!(error.code, "missing_rooted_anchor");
    assert!(stages.contains_key("bridge-prior-foundation.json"));
    let product: serde_json::Value = serde_json::from_slice(&stages["bridge.json"]).unwrap();
    assert!(product["paths"].as_array().unwrap().is_empty());
    assert!(
        product["junction_paths"].as_array().unwrap().is_empty(),
        "zero accepted rows cannot mint supported junctions"
    );
    assert!(
        !product["unfilled"]["regions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let attempts = product["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["axis"], "y");
    assert_eq!(attempts[1]["axis"], "x");
    assert!(attempts.iter().all(|attempt| {
        attempt["accepted_rows"] == 0
            && attempt["unsupported"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["code"] == "missing_rooted_anchor")
    }));
    assert!(
        attempts[1]["unsupported"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["code"] == "missing_rooted_anchor")
    );
    assert!(
        product["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attempt| {
                attempt["unsupported"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["code"] == "missing_rooted_anchor")
            })
    );
    assert!(!stages.contains_key("intent.json"));
    assert!(!stages.contains_key("schedule.json"));
    assert!(!stages.contains_key("lowered-output.json"));
}
