//! Actual FS01/FS04 profile sections exercise the diagnostic for shorter
//! objects. FS01 permits one finished model plus declared pins, not a second
//! finished model. This stage test therefore uses a separately authored pin;
//! it does not claim contact, foundation, or complete route qualification.
use super::*;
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
fn sections(pin_top: f64, snap: bool) -> (Source, m::FrozenPlan, p::SectionedPlan) {
    let crate_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source =
        Source(std::env::temp_dir().join(format!("fs08-layer-scope-{}", uuid::Uuid::new_v4())));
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
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let sections = p::section_plan(&frozen, &p::AccuracyPolicy::default(), &mut budget).unwrap();
    fs::write(
        source.0.join("frozen.json"),
        serde_json::to_vec_pretty(&frozen).unwrap(),
    )
    .unwrap();
    fs::write(
        source.0.join("sections.json"),
        serde_json::to_vec_pretty(&sections).unwrap(),
    )
    .unwrap();
    (source, frozen, sections)
}

#[test]
fn shorter_object_uses_actual_declared_top_bound_and_keeps_located_losses() {
    // Real FS04 sections, not edited slabs: .30 is sampled at .28 and deposited
    // to .36. .359 shares that occupied top but fits the authorized .005 bound.
    for (top, snap, expected_gate) in [
        (0.30, true, true),
        (0.359, true, false),
        (0.359, false, true),
        (0.09, true, true),
    ] {
        let (_source, frozen, sections) = sections(top, snap);
        let before = serde_json::to_vec(&sections).unwrap();
        let original = serde_json::to_vec(&frozen).unwrap();
        let extent = sections
            .source_extents
            .iter()
            .find(|e| e.object_id == "shorter-pin")
            .unwrap();
        assert_eq!(extent.top_mm, top);
        let pin = &frozen.request().declaration().objects[1];
        assert_eq!(extent.source_sha256, pin.geometry.artifact.sha256);
        assert_eq!(
            crate::evidence::artifact(&pin.geometry.artifact.path).unwrap(),
            pin.geometry.artifact
        );
        let stack = sections
            .objects
            .iter()
            .find(|s| s[0].object.id == "shorter-pin")
            .unwrap();
        let last = stack.iter().rev().find(|s| !s.polygons.regions.is_empty());
        if top == 0.09 {
            assert!(last.is_none());
        } else {
            assert_eq!(last.unwrap().slab.top, 36000);
        }
        let mut gates = Vec::new();
        retain_layer_gates(&sections, &mut gates);
        assert_eq!(gates.len(), usize::from(expected_gate), "{gates:?}");
        if expected_gate {
            let gate = &gates[0];
            assert_eq!(gate.code, "final_layer_adjusted");
            assert!(gate.message.contains("shorter-pin"));
            assert!(gate.message.contains(&extent.source_sha256));
            if top == 0.09 {
                assert!(gate.message.contains("no occupied output stratum"));
            } else {
                for detail in [
                    format!("exact top {top}"),
                    "printed top 0.36".into(),
                    "layer 1".into(),
                    format!(
                        "accepted_top_delta={}",
                        if snap {
                            sections.accuracy.max_boundary_error_mm
                        } else {
                            sections.accuracy.quantum_mm
                        }
                    ),
                ] {
                    assert!(gate.message.contains(&detail), "{gate:?}");
                }
            }
        }
        assert_eq!(serde_json::to_vec(&sections).unwrap(), before);
        assert_eq!(serde_json::to_vec(&frozen).unwrap(), original);
    }
}
