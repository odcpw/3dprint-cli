//! Actual model + separately declared pin sources exercise one FS04 pass and
//! complete per-object shell classification. This is source/partition evidence,
//! not contact, foundation, physical qualification or whole-route acceptance.
use super::{self as p, *};
use crate::{deposition as d, fill, manufacturing as m, walls};
use std::{fmt::Write as _, fs, path::Path};

struct Source(std::path::PathBuf);
impl Drop for Source {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained layer-scope test source: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}
fn pin_stl(top: f64) -> String {
    let vertices = [
        [3., 3., 0.],
        [5., 3., 0.],
        [5., 5., 0.],
        [3., 5., 0.],
        [3., 3., top],
        [5., 3., top],
        [5., 5., top],
        [3., 5., top],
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
    let mut text = String::from("solid shorter_pin\n");
    for face in faces {
        text.push_str("facet normal 0 0 0\nouter loop\n");
        for i in face {
            let [x, y, z] = vertices[i];
            writeln!(text, "vertex {x} {y} {z}").unwrap();
        }
        text.push_str("endloop\nendfacet\n");
    }
    text.push_str("endsolid shorter_pin\n");
    text
}
fn source(pin_top: f64, snap: bool) -> (Source, m::FrozenPlan) {
    let crate_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = Source(
        std::env::temp_dir().join(format!("fs08-source-snap-reuse-{}", uuid::Uuid::new_v4())),
    );
    copy(&crate_root.join("src/manufacturing/example"), &source.0);
    let mut request: m::PlanRequest =
        serde_json::from_slice(&fs::read(source.0.join("request.json")).unwrap()).unwrap();
    let original_budget = request.resources.clone();
    // New declared placement, without changing either source mesh. The actual
    // ring underside is pin_top + the same explicit .24 mm gap in every case.
    request.objects[0].geometry.part_to_plate[2][3] = pin_top + 0.24;
    request.finished_target.geometry = request.objects[0].geometry.clone();
    for feature in &mut request.features {
        if let m::FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
            *geometry = request.objects[0].geometry.clone();
        }
    }
    let pin_file = source.0.join("cad/shorter-pin.stl");
    fs::write(&pin_file, pin_stl(pin_top)).unwrap();
    let geometry = m::Geometry {
        artifact: crate::evidence::artifact(&pin_file).unwrap(),
        units: "mm".into(),
        source_to_part: m::IDENTITY,
        part_to_plate: m::IDENTITY,
    };
    let feature = |id: &str, object: &str, geometry: &m::Geometry, low, high| m::Feature {
        id: id.into(),
        object_id: object.into(),
        description: "Authored layer diagnostic contact region".into(),
        lineage: vec!["layer-scope-fixture".into()],
        mapping: m::FeatureMapping::Direct {
            geometry: geometry.clone(),
            selector: m::Selector::Bounds {
                min_mm: low,
                max_mm: high,
            },
        },
    };
    request.features.push(feature(
        "ring-bottom",
        "model",
        &request.objects[0].geometry,
        [3., 3., -0.01],
        [5., 5., 0.01],
    ));
    request.features.push(feature(
        "short-tip",
        "shorter-pin",
        &geometry,
        [3., 3., pin_top - 0.01],
        [5., 5., pin_top + 0.01],
    ));
    request.objects.push(m::ManufacturingObject {
        id: "shorter-pin".into(),
        instance_id: "shorter-pin-1".into(),
        role: m::ObjectRole::SacrificialPin,
        geometry,
        material_id: request.material.id.clone(),
        pin_contacts: vec![m::PinContact {
            pin_feature: "short-tip".into(),
            model_feature: "ring-bottom".into(),
            gap_mm: 0.24,
            removal_stage: m::AcceptanceStage::AfterRemoval,
        }],
    });
    let profiles = crate_root.parent().unwrap().join("profiles/qidi-q2");
    request.machine.profile =
        crate::evidence::artifact(&profiles.join("machine-q2-0.4.json")).unwrap();
    request.process.profile =
        crate::evidence::artifact(&profiles.join("process-0.16-optimal.json")).unwrap();
    let field = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    request.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: field(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: field(m::LayerProfile::Process, "/layer_height"),
        minimum_height: field(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: field(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: snap,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    // Explicit capacity for this new source, at most 2.60 mm tall. The original
    // example's 64 MiB / 60 s / 1 MiB allowances are kept, not expanded.
    request.slabs.count = 16;
    assert_eq!(request.resources, original_budget);
    let frozen = m::freeze(&source.0, request).unwrap();
    (source, frozen)
}

fn wall_policy() -> walls::WallPolicy {
    walls::WallPolicy {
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
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn shell_policy() -> fill::ShellPolicy {
    fill::ShellPolicy {
        top_thickness_mm: 0.16,
        bottom_thickness_mm: 0.2,
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn generate_walls(
    frozen: &m::FrozenPlan,
    source: &SourceSections,
    b: &mut WorkBudget,
) -> Vec<Vec<walls::LayerWalls>> {
    let (_, features) = d::manufacturing_bindings(frozen, &d::Limits::default()).unwrap();
    source
        .sections()
        .objects
        .iter()
        .map(|object| {
            object
                .iter()
                .map(|section| {
                    walls::generate_layer_walls(section, &features, &wall_policy(), b).unwrap()
                })
                .collect()
        })
        .collect()
}

#[test]
fn snapped_multiple_objects_reuse_one_source_pass_under_aggregate_input_limit() {
    // Ring top is 2.599 mm and explicitly snaps to 2.60; the shorter pin has
    // the same complete common stack, including its actual empty upper strata.
    let (_directory, frozen) = source(0.359, true);
    let original = serde_json::to_vec(&frozen).unwrap();
    let request = frozen.request().declaration();
    assert_eq!(request.resources.memory_bytes, 64 * 1024 * 1024);
    assert_eq!(request.resources.max_input_bytes, 1024 * 1024);
    let mut b = WorkBudget::new(&request.resources).unwrap();
    let source = section_plan_source_with_policy(
        &frozen,
        &AccuracyPolicy::default(),
        SectionPolicy::Profile,
        &mut b,
    )
    .unwrap();
    assert_eq!(
        source.sections().final_layer_action,
        Some(FinalLayerAction::SnappedToBoundary)
    );
    assert_eq!(source.sections().objects.len(), 2);
    assert_eq!(source.sections().request_sha256, frozen.request_sha256());
    assert_eq!(
        source.sections().candidate_sha256,
        frozen.candidate_sha256()
    );
    let walls = generate_walls(&frozen, &source, &mut b);
    // For these actual ASCII STL sources, FS04 reads each mesh once and the
    // two captured profiles twice (resolve, then independent profiled replay).
    // FS01 document arenas are separately bounded by validation_reads. Consume
    // the remaining GEOMETRY input allowance once, in this SAME WorkBudget.
    let mesh_bytes: u64 = request
        .objects
        .iter()
        .map(|o| fs::metadata(&o.geometry.artifact.path).unwrap().len())
        .sum();
    let profile_bytes = fs::metadata(&request.machine.profile.path).unwrap().len()
        + fs::metadata(&request.process.profile.path).unwrap().len();
    b.input(request.resources.max_input_bytes - mesh_bytes - 2 * profile_bytes)
        .unwrap();
    assert_eq!(b.input(1).unwrap_err().code, "resource_budget");
    let mut classified = Vec::new();
    for (object, walls) in source.sections().objects.iter().zip(&walls) {
        let inputs = object
            .iter()
            .zip(walls)
            .map(|(section, walls)| fill::LayerInput { section, walls })
            .collect::<Vec<_>>();
        let product =
            fill::classify_surfaces_from_source(&inputs, &shell_policy(), &source, &mut b).unwrap();
        assert_eq!(product.layers.len(), object.len());
        assert_eq!(
            product.layers.last().unwrap().slab,
            object.last().unwrap().slab
        );
        assert!(
            product
                .layers
                .iter()
                .all(|l| l.source_sha256 == object[0].object.geometry.artifact.sha256)
        );
        classified.push(product);
        assert_eq!(b.input(1).unwrap_err().code, "resource_budget");
    }
    assert_eq!(classified.len(), 2);
    let model = &source.sections().objects[0];
    let inputs = model
        .iter()
        .zip(&walls[0])
        .map(|(section, walls)| fill::LayerInput { section, walls })
        .collect::<Vec<_>>();
    // Public callers still pay actual source replay; no retained-product or
    // cache loophole turns the exhausted allowance into another source pass.
    assert_eq!(
        fill::classify_surfaces_with_source_snap(
            &inputs,
            &shell_policy(),
            &frozen,
            SectionPolicy::Profile,
            &mut b,
        )
        .unwrap_err()
        .code,
        "resource_budget"
    );
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), original);
}

#[test]
fn snap_authorization_is_independent_of_identical_section_equality() {
    let (_directory, frozen) = source(0.359, true);
    let mut b = WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let source = section_plan_source_with_policy(
        &frozen,
        &AccuracyPolicy::default(),
        SectionPolicy::Profile,
        &mut b,
    )
    .unwrap();
    let walls = generate_walls(&frozen, &source, &mut b);
    let inputs = source.sections().objects[0]
        .iter()
        .zip(&walls[0])
        .map(|(section, walls)| fill::LayerInput { section, walls })
        .collect::<Vec<_>>();
    let original_sections = serde_json::to_vec(&source.sections().objects).unwrap();
    assert!(fill::classify_surfaces_from_source(&inputs, &shell_policy(), &source, &mut b).is_ok());
    for change_action in [true, false] {
        b.temporary(|b| {
            b.metadata(source.sections())?;
            // Only this child test module can build or alter the private
            // authority. There is no production API for this construction.
            let mut altered = SourceSections {
                sections: source.sections().clone(),
            };
            if change_action {
                altered.sections.final_layer_action = Some(FinalLayerAction::Exact);
            } else {
                altered
                    .sections
                    .layer_policy
                    .as_mut()
                    .unwrap()
                    .references
                    .snap_within_accuracy = false;
            }
            assert_eq!(
                serde_json::to_vec(&altered.sections.objects).unwrap(),
                original_sections
            );
            // Different section addresses also exercise bounded equality, not
            // the internal same-borrow fast path. Equality succeeds; only the
            // independent action/authorization condition denies the snap.
            let failure =
                fill::classify_surfaces_from_source(&inputs, &shell_policy(), &altered, b)
                    .unwrap_err();
            assert_eq!(failure.code, "shell_extent");
            Ok(((), 0))
        })
        .unwrap();
    }
}
