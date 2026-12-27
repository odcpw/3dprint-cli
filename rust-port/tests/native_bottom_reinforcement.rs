//! Explicit added bottom material on the complete shifted opening source.
//! The original X raster and its unsupported-root negative remain intact.
use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};
use threedp_rs::{
    deposition as d, evidence, fill, manufacturing as m, native_foundation as foundation,
    planar as p, walls,
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Bottom reinforcement fixture retained at {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let destination = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &destination);
        } else {
            fs::copy(entry.path(), destination).unwrap();
        }
    }
}
fn source() -> (Temp, m::FrozenPlan) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = Temp(std::env::temp_dir().join(format!(
        "fs06-bottom-reinforcement-{}", uuid::Uuid::new_v4(),
    )));
    copy_tree(&root.join("src/manufacturing/example"), &temp.0);
    let mut request: m::PlanRequest = serde_json::from_slice(
        &fs::read(temp.0.join("request.json")).unwrap(),
    ).unwrap();
    request.machine.profile = evidence::artifact(
        &root.join("../profiles/qidi-q2/machine-q2-0.4.json"),
    ).unwrap();
    request.process.profile = evidence::artifact(
        &root.join("../profiles/qidi-q2/process-0.16-optimal.json"),
    ).unwrap();
    request.material.profile = evidence::artifact(
        &root.join("../profiles/qidi-q2/filament-generic-pla.json"),
    ).unwrap();
    request.slabs.count = 20;
    let profile = |source, pointer: &str| m::LayerValueRef {
        profile: source, pointer: pointer.into(),
    };
    request.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: profile(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: profile(m::LayerProfile::Process, "/layer_height"),
        minimum_height: profile(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: profile(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    let mut shift = m::IDENTITY;
    shift[0][3] = 100.;
    shift[1][3] = 100.;
    request.finished_target.geometry.part_to_plate = shift;
    request.objects[0].geometry.part_to_plate = shift;
    for feature in &mut request.features {
        if let m::FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
            geometry.part_to_plate = shift;
        }
    }
    let frozen = m::freeze(&temp.0, request).unwrap();
    (temp, frozen)
}
fn budget(plan: &m::FrozenPlan) -> p::WorkBudget {
    p::WorkBudget::new(&plan.request().declaration().resources).unwrap()
}
fn wall_policy() -> walls::WallPolicy {
    walls::WallPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        count: 2,
        spacing_mm: 0.42,
        order: walls::WallOrder::InnerFirst,
        join: p::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        max_boundary_deviation_mm: 0.1,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn fill_policy() -> fill::FillPolicy {
    fill::FillPolicy {
        width_mm: 0.42,
        nozzle_diameter_mm: 0.4,
        arc_tolerance_mm: 0.001,
        wall_overlap_mm: 0.05,
        phase_mm: 0.1,
        overlap_check_step_mm: 0.01,
        axis: fill::Axis::X,
        tool: 0,
        accuracy: p::AccuracyPolicy::default(),
    }
}
fn classify_l1(
    frozen: &m::FrozenPlan,
    bottom_walls: &walls::LayerWalls,
    base: &fill::FillResult,
    added: &[d::NativePath],
    l1_walls: &walls::LayerWalls,
    l1: &fill::FillResult,
) -> foundation::FoundationReport {
    let mut paths = BTreeMap::new();
    for path in bottom_walls.paths.values()
        .chain(base.paths.iter())
        .chain(added.iter())
        .chain(l1_walls.paths.values())
        .chain(l1.paths.iter())
    {
        assert!(paths.insert(path.id.clone(), path.clone()).is_none());
    }
    let mut dependencies = bottom_walls.dependencies.clone();
    dependencies.extend(l1_walls.dependencies.clone());
    let plan = d::DepositionPlan::new(frozen, paths, dependencies, &d::Limits::default()).unwrap();
    let selected = l1.paths.iter().map(|path| path.id.clone()).collect::<Vec<_>>();
    foundation::classify(
        &plan, &selected, &fill_policy().accuracy, &d::Limits::default(),
        &mut budget(frozen),
    ).unwrap()
}

#[test]
fn complete_x_bottom_extra_material_supports_three_real_roots_without_changing_the_base() {
    let (_temp, frozen) = source();
    let mut work = budget(&frozen);
    let sections = p::section_plan(&frozen, &fill_policy().accuracy, &mut work).unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &d::Limits::default()).unwrap();
    let bottom_section = sections.objects[0].iter().find(|s| s.slab.index == 0).unwrap();
    let l1_section = sections.objects[0].iter().find(|s| s.slab.index == 1).unwrap();
    let walls_policy = wall_policy();
    let bottom_walls = walls::generate_layer_walls(
        bottom_section, &features, &walls_policy, &mut work,
    ).unwrap();
    let l1_walls = walls::generate_layer_walls(
        l1_section, &features, &walls_policy, &mut work,
    ).unwrap();
    let policy = fill_policy();
    let base = fill::fill_region_profiled(
        &frozen, p::SectionPolicy::Profile,
        fill::LayerInput { section: bottom_section, walls: &bottom_walls },
        &bottom_walls.residual_interior, fill::FillKind::Bottom,
        &features, &policy, &mut work,
    ).unwrap();
    let original_hash = m::canonical_hash(&base).unwrap();
    assert_eq!(base.source_sha256,
        "53b23a4da0a0976c1560825480d03e653c1599d6dcfa4141be3d2b6dbab11882");
    // The canonical section includes the frozen artifact's absolute workspace
    // path, so its hash changes between UUID fixture directories. Check the
    // authored 10 mm square ring, 4 mm hole, shift and profile slab directly.
    let q = p::Quantizer::new(&policy.accuracy).unwrap();
    let mut shifted = m::IDENTITY;
    shifted[0][3] = 100.;
    shifted[1][3] = 100.;
    assert_eq!(bottom_section.object.geometry.source_to_part, m::IDENTITY);
    assert_eq!(bottom_section.object.geometry.part_to_plate, shifted);
    assert_eq!(bottom_section.slab.index, 0);
    assert_eq!((bottom_section.slab.bottom, bottom_section.slab.section, bottom_section.slab.top),
        (q.tick(0.).unwrap(), q.tick(0.1).unwrap(), q.tick(0.2).unwrap()));
    let ring = |points: [[f64; 2]; 4]| p::Ring {
        points: points.into_iter().map(|point| q.point(point).unwrap()).collect(),
    };
    let outer = ring([[95., 95.], [105., 95.], [105., 105.], [95., 105.]]);
    let mut hole = ring([[98., 98.], [102., 98.], [102., 102.], [98., 102.]]);
    hole.points.reverse();
    let mut geometry_budget = budget(&frozen);
    let authored_section = p::PolygonSet::from_rings(
        vec![outer, hole], &policy.accuracy, &mut geometry_budget,
    ).unwrap();
    assert_eq!(bottom_section.polygons.regions.len(), 1);
    assert_eq!(bottom_section.polygons.regions[0].holes.len(), 1);
    for (left, right) in [
        (&bottom_section.polygons, &authored_section),
        (&authored_section, &bottom_section.polygons),
    ] {
        assert!(left.boolean(right, p::BooleanOp::Difference,
            &policy.accuracy, &mut geometry_budget).unwrap().polygons.regions.is_empty(),
            "the complete source section differs from the authored square ring");
    }
    assert_eq!(base.section_sha256, m::canonical_hash(bottom_section).unwrap());
    assert_eq!(bottom_walls.section_sha256, base.section_sha256);
    assert_eq!(base.wall_input_sha256, m::canonical_hash(&bottom_walls).unwrap());
    assert_eq!(bottom_walls.source_sha256, base.source_sha256);
    assert_eq!(base.target, bottom_walls.residual_interior);
    assert!((base.volumes.desired_mm3.unwrap() - 7.524833786189171).abs() < 1e-9);
    let mut l1_policy = fill_policy();
    l1_policy.axis = fill::Axis::Y;
    let l1 = fill::fill_region_profiled(
        &frozen, p::SectionPolicy::Profile,
        fill::LayerInput { section: l1_section, walls: &l1_walls },
        &l1_walls.residual_interior,
        fill::FillKind::Sparse { fraction: 0.25 },
        &features, &l1_policy, &mut work,
    ).unwrap();
    let ordinary = classify_l1(&frozen, &bottom_walls, &base, &[], &l1_walls, &l1);
    let original_unrooted = ordinary.model_roots.iter().filter(|root|
        root.path_id.starts_with("fill:model:1:sparse:")
            && matches!(&root.root,
            foundation::ModelRoot::Unsupported { code, .. }
                if code == "insufficient_proved_local_width_overlap")
    ).map(|root| root.path_id.clone()).collect::<Vec<_>>();
    assert_eq!(original_unrooted.len(), 3, "the unchanged X-bottom has three real roots absent");

    // This separate explicit operation reopens the same frozen source and
    // charges all replay, geometry and retained output to its original budget.
    let added = fill::generate_bottom_reinforcement_profiled(
        &frozen, p::SectionPolicy::Profile,
        fill::LayerInput { section: bottom_section, walls: &bottom_walls },
        &walls_policy, &bottom_walls.residual_interior, &features,
        &policy, &base, &mut budget(&frozen),
    ).unwrap();
    assert_eq!(m::canonical_hash(&base).unwrap(), original_hash);
    assert_eq!(added.base_fill_sha256, original_hash);
    assert_eq!(added.source_sha256, base.source_sha256);
    assert_eq!(added.section_sha256, base.section_sha256);
    assert_eq!(added.wall_input_sha256, base.wall_input_sha256);
    assert!(!added.selection_eligible);
    assert!(!added.paths.is_empty());
    assert!(added.paths.iter().all(|p| p.bead.width_mm == policy.width_mm));
    assert!(added.added_desired_volume_mm3 > 0.);
    let independently_summed_mm3: f64 = added.paths.iter().map(|path| {
        assert_eq!(path.points.len(), 2);
        let a = path.points[0].0;
        let z = path.points[1].0;
        let length = (z[0] - a[0]).hypot(z[1] - a[1]);
        let line_volume = length * d::bead_area(&path.bead).unwrap();
        assert!((path.desired_volume_mm3 - line_volume).abs() < 1e-12);
        line_volume
    }).sum();
    assert!((added.added_desired_volume_mm3 - independently_summed_mm3).abs() < 1e-12);
    assert_eq!(added.baseline_desired_volume_mm3, base.volumes.desired_mm3.unwrap());
    assert_eq!(added.total_desired_volume_mm3,
        added.baseline_desired_volume_mm3 + added.added_desired_volume_mm3);
    assert!(added.remaining_unfilled.area_mm2(&policy.accuracy).unwrap()
        < base.unfilled.area_mm2(&policy.accuracy).unwrap());
    assert!(added.nominal_overlap_with_base_mm2 >= 0.);
    // Independent exact authored-aperture oracle: recover the source hole
    // outline, then remove any source material lying on its closed boundary.
    assert_eq!(bottom_section.polygons.regions.len(), 1);
    assert_eq!(bottom_section.polygons.regions[0].holes.len(), 1);
    let mut hole_ring = bottom_section.polygons.regions[0].holes[0].clone();
    hole_ring.points.reverse();
    let mut hole_budget = budget(&frozen);
    let hole_outline = p::PolygonSet::from_rings(
        vec![hole_ring], &policy.accuracy, &mut hole_budget,
    ).unwrap();
    let authored_void = hole_outline.boolean(
        &bottom_section.polygons, p::BooleanOp::Difference,
        &policy.accuracy, &mut hole_budget,
    ).unwrap().polygons;
    assert!(authored_void.area_mm2(&policy.accuracy).unwrap() > 0.);
    for swept in [&added.added_coverage, &added.combined_coverage] {
        let intrusion = swept.boolean(
            &authored_void, p::BooleanOp::Intersection,
            &policy.accuracy, &mut hole_budget,
        ).unwrap().polygons;
        assert!(intrusion.regions.is_empty(),
            "actual added or combined sweep enters the original source hole");
    }
    let rooted = classify_l1(&frozen, &bottom_walls, &base, &added.paths, &l1_walls, &l1);
    for id in &original_unrooted {
        let root = rooted.model_roots.iter().find(|root| &root.path_id == id).unwrap();
        assert!(matches!(&root.root,
            foundation::ModelRoot::PriorModelDeposition { .. }),
            "the exact original L1 root remains unsupported: {id}");
    }
    // Removing the added commands restores the original real adverse; the
    // candidate is not a silent repair of ordinary fill or a gate waiver.
    let removed = classify_l1(&frozen, &bottom_walls, &base, &[], &l1_walls, &l1);
    for id in &original_unrooted {
        let root = removed.model_roots.iter().find(|root| &root.path_id == id).unwrap();
        assert!(matches!(&root.root,
            foundation::ModelRoot::Unsupported { code, .. }
                if code == "insufficient_proved_local_width_overlap"));
    }

    // A base built with omitted source-bound feature selectors is a different
    // product even if its STL, wall residual and numeric policy are unchanged.
    let stale = fill::fill_region_profiled(
        &frozen, p::SectionPolicy::Profile,
        fill::LayerInput { section: bottom_section, walls: &bottom_walls },
        &bottom_walls.residual_interior, fill::FillKind::Bottom,
        &d::FeatureSet::default(), &policy, &mut budget(&frozen),
    ).unwrap();
    let refusal = fill::generate_bottom_reinforcement_profiled(
        &frozen, p::SectionPolicy::Profile,
        fill::LayerInput { section: bottom_section, walls: &bottom_walls },
        &walls_policy, &bottom_walls.residual_interior, &features,
        &policy, &stale, &mut budget(&frozen),
    ).unwrap_err();
    assert_eq!(refusal.code, "stale_source");
}
