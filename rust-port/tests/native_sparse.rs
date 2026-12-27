//! Profile-bound sparse lattice on the entire retained opening mesh.
//! Nominal geometry/line accounting only; no foundation or physical density claim.
use std::{
    fs,
    path::{Path, PathBuf},
};
use threedp_rs::{
    deposition as d, evidence, fill, manufacturing as m, native_foundation as f, planar as p, walls,
};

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
impl Drop for Temp {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Sparse fixture retained at {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn copy_tree(a: &Path, b: &Path) {
    fs::create_dir_all(b).unwrap();
    for e in fs::read_dir(a).unwrap() {
        let e = e.unwrap();
        let out = b.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &out);
        } else {
            fs::copy(e.path(), out).unwrap();
        }
    }
}
fn source() -> (Temp, m::FrozenPlan) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = Temp(std::env::temp_dir().join(format!("fs06-sparse-{}", uuid::Uuid::new_v4())));
    copy_tree(&root.join("src/manufacturing/example"), &temp.0);
    let mut r: m::PlanRequest =
        serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
    r.machine.profile =
        evidence::artifact(&root.join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
    r.process.profile =
        evidence::artifact(&root.join("../profiles/qidi-q2/process-0.16-optimal.json")).unwrap();
    r.material.profile =
        evidence::artifact(&root.join("../profiles/qidi-q2/filament-generic-pla.json")).unwrap();
    r.slabs.count = 20;
    let reference = |profile, pointer: &str| m::LayerValueRef {
        profile,
        pointer: pointer.into(),
    };
    r.layer_policy = Some(m::ProfileLayerPolicy {
        first_height: reference(m::LayerProfile::Process, "/initial_layer_print_height"),
        regular_height: reference(m::LayerProfile::Process, "/layer_height"),
        minimum_height: reference(m::LayerProfile::Machine, "/min_layer_height/0"),
        maximum_height: reference(m::LayerProfile::Machine, "/max_layer_height/0"),
        snap_within_accuracy: true,
        thin_final_layer: m::ThinFinalLayer::MergePrevious,
    });
    let mut shift = m::IDENTITY;
    shift[0][3] = 100.;
    shift[1][3] = 100.;
    r.finished_target.geometry.part_to_plate = shift;
    r.objects[0].geometry.part_to_plate = shift;
    for feature in &mut r.features {
        if let m::FeatureMapping::Direct { geometry, .. } = &mut feature.mapping {
            geometry.part_to_plate = shift;
        }
    }
    let frozen = m::freeze(&temp.0, r).unwrap();
    (temp, frozen)
}
fn budget(f: &m::FrozenPlan) -> p::WorkBudget {
    p::WorkBudget::new(&f.request().declaration().resources).unwrap()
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
fn shell_policy() -> fill::ShellPolicy {
    fill::ShellPolicy {
        top_thickness_mm: 0.,
        bottom_thickness_mm: 0.,
        accuracy: p::AccuracyPolicy::default(),
    }
}

#[test]
fn three_consecutive_sparse_layers_replay_actual_ordered_predecessors() {
    let (_temp, frozen) = source();
    let wall_policy = wall_policy();
    let mut work = budget(&frozen);
    let sections = p::section_plan(&frozen, &fill_policy().accuracy, &mut work).unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &d::Limits::default()).unwrap();
    let stack = &sections.objects[0];
    let mut paths = std::collections::BTreeMap::new();
    let mut dependencies = Vec::new();
    let mut recipes = Vec::new();
    let mut kept_walls = Vec::new();
    let mut products = Vec::<fill::FillResult>::new();
    for section in stack
        .iter()
        .filter(|section| (1..=3).contains(&section.slab.index))
    {
        let wall =
            walls::generate_layer_walls(section, &features, &wall_policy, &mut work).unwrap();
        for path in wall.paths.values() {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
        dependencies.extend(wall.dependencies.clone());
        recipes.push(d::NativeGenerationRecipe::walls(
            section.object.id.clone(),
            section.slab.index,
            &wall_policy,
        ));
        let mut requested = fill_policy();
        requested.axis = if products.is_empty() {
            fill::Axis::Y
        } else {
            fill::Axis::X
        };
        let kind = fill::FillKind::Sparse { fraction: 0.25 };
        let product = if let Some(previous) = products.last() {
            fill::fill_prior_aligned_profiled(
                &frozen,
                p::SectionPolicy::Profile,
                fill::LayerInput {
                    section,
                    walls: &wall,
                },
                &wall.residual_interior,
                kind,
                &features,
                &requested,
                previous,
                &mut work,
            )
            .unwrap()
            .0
        } else {
            fill::fill_region_profiled(
                &frozen,
                p::SectionPolicy::Profile,
                fill::LayerInput {
                    section,
                    walls: &wall,
                },
                &wall.residual_interior,
                kind,
                &features,
                &requested,
                &mut work,
            )
            .unwrap()
        };
        assert!(!product.paths.is_empty());
        assert_eq!(product.policy.axis, fill::Axis::Y);
        for path in &product.paths {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
        let mut recipe = d::NativeGenerationRecipe::fill(
            section.object.id.clone(),
            section.slab.index,
            &wall_policy,
            product.target.clone(),
            product.kind,
            &product.policy,
            &shell_policy(),
            false,
        )
        .with_profile_sparse_lattice()
        .unwrap();
        if let Some(choice) = &product.prior_aligned_sparse {
            recipe = recipe
                .with_prior_aligned_sparse(choice, &requested)
                .unwrap();
        }
        recipes.push(recipe);
        kept_walls.push(wall);
        products.push(product);
    }
    assert_eq!(products.len(), 3);
    // Each layer's wall recipe precedes its fill recipe: indices 2i and 2i+1.
    let declared = kept_walls
        .iter()
        .zip(&products)
        .enumerate()
        .flat_map(|(i, (wall, product))| {
            let mut v = declare_walls(2 * i, wall);
            v.extend(declare_fill(2 * i + 1, product));
            v
        })
        .collect::<Vec<_>>();
    assert!(products[0].prior_aligned_sparse.is_none());
    assert!(products[1].prior_aligned_sparse.is_some());
    assert!(products[2].prior_aligned_sparse.is_some());
    // The replay chain also has actual slab-0 material beneath its ordinary
    // first sparse layer. Test rooted width for both aligned descendants,
    // independently of purpose's exact-path provenance proof below.
    let bottom_section = stack
        .iter()
        .find(|section| section.slab.index == 0)
        .unwrap();
    let bottom_walls =
        walls::generate_layer_walls(bottom_section, &features, &wall_policy, &mut work).unwrap();
    let bottom = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        fill::LayerInput {
            section: bottom_section,
            walls: &bottom_walls,
        },
        &bottom_walls.residual_interior,
        fill::FillKind::Bottom,
        &features,
        &fill_policy(),
        &mut work,
    )
    .unwrap();
    assert!(!bottom.paths.is_empty());
    // One-run diagnostic for the original X-bottom row-end void. The root
    // chooses a fresh output path; ordinary test runs write nothing.
    if let Some(path) = std::env::var_os("FSLICER_X_BOTTOM_FILL_CAPTURE") {
        let output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap();
        serde_json::to_writer(output, &bottom).unwrap();
    }
    let mut rooted_paths = paths.clone();
    for path in bottom_walls.paths.values().chain(bottom.paths.iter()) {
        assert!(rooted_paths.insert(path.id.clone(), path.clone()).is_none());
    }
    let mut rooted_dependencies = dependencies.clone();
    rooted_dependencies.extend(bottom_walls.dependencies.clone());
    let rooted_plan = d::DepositionPlan::new(
        &frozen,
        rooted_paths,
        rooted_dependencies,
        &d::Limits::default(),
    )
    .unwrap();
    let selected = products[1..]
        .iter()
        .flat_map(|product| product.paths.iter())
        .map(|path| path.id.clone())
        .collect::<Vec<_>>();
    let rooted = f::classify(
        &rooted_plan,
        &selected,
        &fill_policy().accuracy,
        &d::Limits::default(),
        &mut budget(&frozen),
    )
    .unwrap();
    assert_eq!(rooted.models.len(), selected.len());
    fs::write(
        _temp.0.join("three-layer-rooted-foundation.json"),
        serde_json::to_vec_pretty(&rooted).unwrap(),
    )
    .unwrap();
    fs::write(
        _temp.0.join("three-layer-actual-paths.json"),
        serde_json::to_vec_pretty(&rooted_plan.paths).unwrap(),
    )
    .unwrap();
    for model in &rooted.models {
        if let f::FoundationClass::Unsupported { code, .. } = &model.classification {
            let root = rooted
                .model_roots
                .iter()
                .find(|root| root.path_id == model.path_id);
            eprintln!(
                "Unsupported aligned path {}: class {}, root {}",
                model.path_id,
                code,
                serde_json::to_string(&root).unwrap()
            );
        }
    }
    // The X-bottom control has real unbacked L1 material. Find a horizontal
    // diameter inside each refused L1 centreline whose entire segment misses
    // every actual L0 capsule's expanded segment box. This is a conservative
    // zero-coverage witness, independent of the foundation proof's midpoint.
    let bed_paths = bottom_walls
        .paths
        .values()
        .chain(bottom.paths.iter())
        .collect::<Vec<_>>();
    let horizontal_void = |current: &d::NativePath| {
        let x = current.points[0].0[0];
        assert!(current.points.iter().all(|p| p.0[0] == x));
        let lo = current.points.first().unwrap().0[1];
        let hi = current.points.last().unwrap().0[1];
        let radius = current.bead.width_mm / 2.;
        let mut cuts = vec![lo, hi];
        for prior in &bed_paths {
            let r = prior.bead.width_mm / 2.;
            for segment in prior.points.windows(2) {
                cuts.push(segment[0].0[1].min(segment[1].0[1]) - r);
                cuts.push(segment[0].0[1].max(segment[1].0[1]) + r);
            }
        }
        cuts.sort_by(f64::total_cmp);
        cuts.dedup();
        cuts.windows(2).find_map(|gap| {
            let y = (gap[0] + gap[1]) / 2.;
            if y <= lo || y >= hi {
                return None;
            }
            bed_paths
                .iter()
                .all(|prior| {
                    let r = prior.bead.width_mm / 2.;
                    prior.points.windows(2).all(|segment| {
                        let a = segment[0].0;
                        let z = segment[1].0;
                        y < a[1].min(z[1]) - r
                            || y > a[1].max(z[1]) + r
                            || x + radius < a[0].min(z[0]) - r
                            || x - radius > a[0].max(z[0]) + r
                    })
                })
                .then_some([x, y])
        })
    };
    let unrooted_l1 = rooted
        .model_roots
        .iter()
        .filter(|root| {
            root.path_id.starts_with("fill:model:1:sparse:")
                && matches!(&root.root, f::ModelRoot::Unsupported { code, .. }
                if code == "insufficient_proved_local_width_overlap")
        })
        .collect::<Vec<_>>();
    assert_eq!(unrooted_l1.len(), 3);
    for root in unrooted_l1 {
        let point = horizontal_void(&rooted_plan.paths[&root.path_id])
            .expect("X-bottom has a source-derived interior zero-coverage diameter");
        eprintln!("X-bottom unbacked L1 {} at {:?}", root.path_id, point);
    }
    assert_eq!(
        rooted
            .models
            .iter()
            .filter(|model| matches!(
                &model.classification,
                f::FoundationClass::Unsupported { code, .. }
                    if code == "insufficient_proved_local_width_overlap"
            ))
            .count(),
        6
    );
    assert_eq!(
        rooted
            .models
            .iter()
            .filter(|model| matches!(
                &model.classification,
                f::FoundationClass::SelfSupported { .. }
            ))
            .count(),
        selected.len() - 6
    );

    // Choose the perpendicular bottom raster through the same complete source.
    // Only a real native foundation report can establish that its slab-0 paths
    // root the ordinary L1 base and both aligned descendants.
    let mut y_policy = fill_policy();
    y_policy.axis = fill::Axis::Y;
    let y_bottom = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        fill::LayerInput {
            section: bottom_section,
            walls: &bottom_walls,
        },
        &bottom_walls.residual_interior,
        fill::FillKind::Bottom,
        &features,
        &y_policy,
        &mut budget(&frozen),
    )
    .unwrap();
    assert!(!y_bottom.paths.is_empty());
    assert_eq!(y_bottom.target.regions, bottom.target.regions);
    let mut y_paths = paths.clone();
    for path in bottom_walls.paths.values().chain(y_bottom.paths.iter()) {
        assert!(y_paths.insert(path.id.clone(), path.clone()).is_none());
    }
    let mut y_dependencies = dependencies.clone();
    y_dependencies.extend(bottom_walls.dependencies.clone());
    let y_plan =
        d::DepositionPlan::new(&frozen, y_paths, y_dependencies, &d::Limits::default()).unwrap();
    let y_rooted = f::classify(
        &y_plan,
        &selected,
        &fill_policy().accuracy,
        &d::Limits::default(),
        &mut budget(&frozen),
    )
    .unwrap();
    fs::write(
        _temp.0.join("three-layer-y-bottom-foundation.json"),
        serde_json::to_vec_pretty(&y_rooted).unwrap(),
    )
    .unwrap();
    fs::write(
        _temp.0.join("three-layer-y-bottom-paths.json"),
        serde_json::to_vec_pretty(&y_plan.paths).unwrap(),
    )
    .unwrap();
    let l1_roots = y_rooted
        .model_roots
        .iter()
        .filter(|root| root.path_id.starts_with("fill:model:1:sparse:"))
        .collect::<Vec<_>>();
    assert_eq!(l1_roots.len(), products[0].paths.len());
    assert!(
        l1_roots
            .iter()
            .all(|root| matches!(&root.root, f::ModelRoot::PriorModelDeposition { .. }))
    );
    assert_eq!(y_rooted.models.len(), selected.len());
    assert!(y_rooted.models.iter().all(|model| matches!(
        &model.classification,
        f::FoundationClass::SelfSupported { .. }
    )));
    let plan = d::DepositionPlan::new(
        &frozen,
        paths.clone(),
        dependencies.clone(),
        &d::Limits::default(),
    )
    .unwrap();
    let bound = plan
        .with_purposes(&recipes, &declared, &d::Limits::default(), &mut budget(&frozen))
        .unwrap();
    for path in &products[2].paths {
        assert!(
            bound
                .purposes
                .as_ref()
                .unwrap()
                .paths
                .contains_key(&path.id)
        );
    }
    let mut missing = paths;
    assert!(missing.remove(&products[1].paths[0].id).is_some());
    let missing_plan =
        d::DepositionPlan::new(&frozen, missing, dependencies, &d::Limits::default()).unwrap();
    // The producer declared the predecessor; an intent without it cannot
    // carry that declaration (structural check, no regeneration).
    let error = missing_plan
        .with_purposes(&recipes, &declared, &d::Limits::default(), &mut budget(&frozen))
        .err()
        .expect("an intermediate predecessor path must remain present");
    assert_eq!(error.code, "purpose_path_missing");
}

#[test]
fn whole_profile_stack_keeps_one_sparse_lattice_actual_beads_and_declared_purpose() {
    let (_temp, frozen) = source();
    let source_before = evidence::artifact(Path::new(
        &frozen.candidate().objects()[0].geometry.artifact.path,
    ))
    .unwrap();
    let frozen_before = serde_json::to_vec(&frozen).unwrap();
    let w = wall_policy();
    let policy = fill_policy();
    let a = &policy.accuracy;
    let q = p::Quantizer::new(a).unwrap();
    let mut b = budget(&frozen);
    let sections = p::section_plan(&frozen, a, &mut b).unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &d::Limits::default()).unwrap();
    assert_eq!(sections.source_extents[0].top_mm, 2.);
    assert_eq!(q.mm(sections.slabs.last().unwrap().top), 2.);
    assert!(sections.slabs.len() > 5);
    assert!(sections.slabs.iter().any(|s| q.mm(s.top - s.bottom) == 0.2));
    assert!(
        sections
            .slabs
            .iter()
            .any(|s| q.mm(s.top - s.bottom) == 0.16)
    );
    let stack = &sections.objects[0];
    let mut paths = std::collections::BTreeMap::new();
    let mut recipes = Vec::new();
    let mut kept = Vec::new();
    let mut dependencies = Vec::new();
    let mut heights = std::collections::BTreeMap::<i64, f64>::new();
    let reference_spacing = 0.42 - 0.16 * (1. - std::f64::consts::PI / 4.);
    let expected_ticks = (reference_spacing / 0.25 / a.quantum_mm).floor() as i64;
    let expected_phase = q.tick(policy.phase_mm).unwrap();
    let mut layer_count = 0;
    for section in stack {
        let wall = walls::generate_layer_walls(section, &features, &w, &mut b).unwrap();
        let target = &wall.residual_interior;
        assert!(!target.regions.is_empty());
        for path in wall.paths.values() {
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
        dependencies.extend(wall.dependencies.clone());
        recipes.push(d::NativeGenerationRecipe::walls(
            "model".into(),
            section.slab.index,
            &w,
        ));
        let result = fill::fill_region_profiled(
            &frozen,
            p::SectionPolicy::Profile,
            fill::LayerInput {
                section,
                walls: &wall,
            },
            target,
            fill::FillKind::Sparse { fraction: 0.25 },
            &features,
            &policy,
            &mut b,
        )
        .unwrap();
        layer_count += 1;
        let r = result.sparse_lattice.as_ref().unwrap();
        assert_eq!(r.request_sha256, frozen.request_sha256());
        assert_eq!(r.candidate_sha256, frozen.candidate_sha256());
        assert_eq!(r.reference_height_mm, 0.16);
        assert_eq!(r.reference_width_mm, 0.42);
        assert_eq!(r.reference_height_source.profile, m::LayerProfile::Process);
        assert_eq!(r.reference_height_source.pointer, "/layer_height");
        assert_eq!(
            r.reference_width_origin,
            "explicit_native_fill_policy.width_mm"
        );
        assert_eq!(r.actual_bead_width_mm, policy.width_mm);
        let h = q.mm(section.slab.top - section.slab.bottom);
        assert_eq!(r.actual_bead_height_mm, h);
        assert_eq!(r.pitch_ticks, Some(expected_ticks));
        assert_eq!(r.phase_ticks, expected_phase);
        assert_eq!(result.actual_spacing_mm, Some(q.mm(expected_ticks)));
        assert_eq!(result.actual_phase_mm, q.mm(expected_phase));
        let area = h * (policy.width_mm - h) + std::f64::consts::PI * h * h / 4.;
        let reference_density = reference_spacing / q.mm(expected_ticks);
        let actual_density = area / (h * q.mm(expected_ticks));
        assert!((r.reference_nominal_strip_density - reference_density).abs() < 1e-12);
        assert!((r.actual_nominal_strip_density - actual_density).abs() < 1e-12);
        if h == 0.16 {
            assert!(
                (r.actual_nominal_strip_density - r.reference_nominal_strip_density).abs() < 1e-12
            );
        } else {
            assert!(r.actual_nominal_strip_density < r.reference_nominal_strip_density);
        }
        heights.insert(section.slab.top - section.slab.bottom, actual_density);
        let mut line_volume = 0.;
        assert!(!result.paths.is_empty());
        for path in &result.paths {
            assert_eq!(path.bead.height_mm, h);
            assert_eq!(path.bead.width_mm, policy.width_mm);
            assert_eq!(path.bead.cross_section, d::CrossSection::RoundedRectangle);
            assert_eq!(path.points.len(), 2);
            let [start, end] = [path.points[0].0, path.points[1].0];
            assert_eq!(start[1], end[1]);
            assert_eq!(
                (q.tick(start[1]).unwrap() - expected_phase).rem_euclid(expected_ticks),
                0
            );
            assert_eq!(start[2], q.mm(section.slab.top));
            let expected = (end[0] - start[0]).abs() * area;
            assert!((path.desired_volume_mm3 - expected).abs() < 1e-12);
            line_volume += expected;
            assert!(paths.insert(path.id.clone(), path.clone()).is_none());
        }
        assert!((result.volumes.desired_mm3.unwrap() - line_volume).abs() < 1e-10);
        assert!(
            (r.finite_target_intended_volume_ratio.unwrap()
                - line_volume / (target.area_mm2(a).unwrap() * h))
                .abs()
                < 1e-12
        );
        assert!(result.excess.regions.is_empty());
        // The real source has an opening; neither sparse sweep nor the union
        // of disconnected rows is allowed to turn its empty interior solid.
        let outside = result
            .coverage
            .boolean(&section.polygons, p::BooleanOp::Difference, a, &mut b)
            .unwrap();
        assert!(outside.polygons.regions.is_empty());
        assert!(!result.complete_nominal_solid);
        assert!(result.foundation_classification_required);
        assert!(
            result
                .issues
                .iter()
                .any(|i| i.code == "foundation_unclassified")
        );
        assert!(result.volumes.commanded_mm3.is_none());
        assert!(result.volumes.simulated_delivered_mm3.is_none());
        recipes.push(
            d::NativeGenerationRecipe::fill(
                "model".into(),
                section.slab.index,
                &w,
                target.clone(),
                result.kind,
                &policy,
                &shell_policy(),
                false,
            )
            .with_profile_sparse_lattice()
            .unwrap(),
        );
        kept.push((wall, result));
    }
    assert_eq!(layer_count, sections.slabs.len());
    // Each layer's wall recipe precedes its fill recipe: indices 2i and 2i+1.
    let declared = kept
        .iter()
        .enumerate()
        .flat_map(|(i, (wall, result))| {
            let mut v = declare_walls(2 * i, wall);
            v.extend(declare_fill(2 * i + 1, result));
            v
        })
        .collect::<Vec<_>>();
    assert_ne!(
        heights[&q.tick(0.2).unwrap()],
        heights[&q.tick(0.16).unwrap()]
    );
    let plain =
        d::DepositionPlan::new(&frozen, paths, dependencies, &d::Limits::default()).unwrap();
    // The producers declare each path's purpose; the intent checks the
    // declarations structurally against the paths it carries.
    let attributed = plain
        .with_purposes(&recipes, &declared, &d::Limits::default(), &mut budget(&frozen))
        .unwrap();
    assert_eq!(
        attributed.purposes.as_ref().unwrap().paths.len(),
        attributed.paths.len()
    );
    let reopened: d::DepositionPlan =
        serde_json::from_slice(&serde_json::to_vec(&attributed).unwrap()).unwrap();
    reopened
        .validate_with_budget(&d::Limits::default(), &mut budget(&frozen))
        .unwrap();
    let mut forged = reopened.clone();
    let fill_id = reopened
        .purposes
        .as_ref()
        .unwrap()
        .paths
        .iter()
        .find(|(_, a)| {
            matches!(
                a.purpose,
                d::NativePathPurpose::Fill {
                    kind: fill::FillKind::Sparse { .. }
                }
            )
        })
        .unwrap()
        .0
        .clone();
    let first = forged.paths.get_mut(&fill_id).unwrap();
    for point in &mut first.points {
        point.0[1] += a.quantum_mm;
    }
    forged.sha256.clear();
    forged.sha256 = forged.content_hash().unwrap();
    assert_eq!(
        forged
            .validate_with_budget(&d::Limits::default(), &mut budget(&frozen))
            .unwrap_err()
            .code,
        "purpose_path_mismatch"
    );
    // A recipe rewritten after its paths were declared no longer matches the
    // generation the attributions name (structural check, no regeneration).
    let mut json = serde_json::to_value(&reopened).unwrap();
    let recipe = json["purposes"]["recipes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["product"]["fill"]["profile_sparse_lattice"] == true)
        .unwrap();
    recipe["product"]["fill"]["policy"]["width_mm"] = serde_json::json!(0.43);
    let mut changed_policy: d::DepositionPlan = serde_json::from_value(json).unwrap();
    changed_policy.sha256.clear();
    changed_policy.sha256 = changed_policy.content_hash().unwrap();
    assert_eq!(
        changed_policy
            .validate_with_budget(&d::Limits::default(), &mut budget(&frozen))
            .unwrap_err()
            .code,
        "purpose_generation_mismatch"
    );
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), frozen_before);
    assert_eq!(
        evidence::artifact(Path::new(&source_before.path)).unwrap(),
        source_before
    );
}

#[test]
fn rehashed_changed_reference_and_bounded_stops_are_not_silent_current_slab_fallbacks() {
    let (temp, frozen) = source();
    let policy = fill_policy();
    let mut b = budget(&frozen);
    let sections = p::section_plan(&frozen, &policy.accuracy, &mut b).unwrap();
    let (_, features) = d::manufacturing_bindings(&frozen, &d::Limits::default()).unwrap();
    let section = &sections.objects[0][0];
    let wall = walls::generate_layer_walls(section, &features, &wall_policy(), &mut b).unwrap();
    let input = fill::LayerInput {
        section,
        walls: &wall,
    };
    let target = &wall.residual_interior;
    let kind = fill::FillKind::Sparse { fraction: 0.25 };
    let positive = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        input,
        target,
        kind,
        &features,
        &policy,
        &mut b,
    )
    .unwrap();
    let explicit = fill::fill_region(input, target, kind, &features, &policy, &mut b).unwrap();
    assert!(explicit.sparse_lattice.is_none());
    assert_ne!(positive.actual_spacing_mm, explicit.actual_spacing_mm);
    assert_ne!(positive.path_geometry_sha256, explicit.path_geometry_sha256);
    // Explicit process overrides are authoritative reference choices, not
    // silently replaced by the profile default or the previous .42 selection.
    let mut wider = policy.clone();
    wider.width_mm = 0.45;
    let wide = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        input,
        target,
        kind,
        &features,
        &wider,
        &mut b,
    )
    .unwrap();
    assert_eq!(
        wide.sparse_lattice.as_ref().unwrap().reference_width_mm,
        0.45
    );
    assert_ne!(wide.actual_spacing_mm, positive.actual_spacing_mm);
    assert_ne!(wide.path_geometry_sha256, positive.path_geometry_sha256);
    assert!(wide.paths.iter().all(|p| p.bead.width_mm == 0.45));
    let profile_path = temp.0.join("changed-process.json");
    let mut value: serde_json::Value = serde_json::from_slice(
        &fs::read(&frozen.request().declaration().process.profile.path).unwrap(),
    )
    .unwrap();
    value["layer_height"] = serde_json::json!("0.18");
    fs::write(&profile_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    let mut request = frozen.request().declaration().clone();
    request.process.profile = evidence::artifact(&profile_path).unwrap();
    let changed = m::freeze(&temp.0, request).unwrap();
    let changed_sections =
        p::section_plan(&changed, &policy.accuracy, &mut budget(&changed)).unwrap();
    let changed_section = &changed_sections.objects[0][0];
    let (_, changed_features) = d::manufacturing_bindings(&changed, &d::Limits::default()).unwrap();
    let changed_wall = walls::generate_layer_walls(
        changed_section,
        &changed_features,
        &wall_policy(),
        &mut budget(&changed),
    )
    .unwrap();
    let changed_fill = fill::fill_region_profiled(
        &changed,
        p::SectionPolicy::Profile,
        fill::LayerInput {
            section: changed_section,
            walls: &changed_wall,
        },
        &changed_wall.residual_interior,
        kind,
        &changed_features,
        &policy,
        &mut budget(&changed),
    )
    .unwrap();
    let reference = changed_fill.sparse_lattice.as_ref().unwrap();
    assert_eq!(reference.reference_height_mm, 0.18);
    assert_eq!(reference.reference_width_mm, 0.42);
    // First slab/bead still .20; only the verified REGULAR reference changed.
    assert_eq!(reference.actual_bead_height_mm, 0.2);
    assert_ne!(changed_fill.actual_spacing_mm, positive.actual_spacing_mm);
    assert_ne!(
        changed_fill.path_geometry_sha256,
        positive.path_geometry_sha256
    );
    let expected =
        ((0.42 - 0.18 * (1. - std::f64::consts::PI / 4.)) / 0.25 / policy.accuracy.quantum_mm)
            .floor() as i64;
    assert_eq!(reference.pitch_ticks, Some(expected));
    changed.verify().unwrap();
    let zero = fill::fill_region_profiled(
        &frozen,
        p::SectionPolicy::Profile,
        input,
        target,
        fill::FillKind::Sparse { fraction: 0. },
        &features,
        &policy,
        &mut b,
    )
    .unwrap();
    assert!(zero.paths.is_empty());
    assert_eq!(zero.volumes.desired_mm3, Some(0.));
    let reference = zero.sparse_lattice.as_ref().unwrap();
    assert!(reference.pitch_ticks.is_none());
    assert_eq!(reference.reference_nominal_strip_density, 0.);
    assert_eq!(reference.actual_nominal_strip_density, 0.);
    let mut altered = section.clone();
    altered.slab.section += 1;
    let mut altered_wall = wall.clone();
    altered_wall.slab = altered.slab.clone();
    altered_wall.section_sha256 = m::canonical_hash(&altered).unwrap();
    assert_eq!(
        fill::fill_region_profiled(
            &frozen,
            p::SectionPolicy::Profile,
            fill::LayerInput {
                section: &altered,
                walls: &altered_wall
            },
            target,
            kind,
            &features,
            &policy,
            &mut budget(&frozen)
        )
        .unwrap_err()
        .code,
        "sparse_reference"
    );
    let mut cancelled = budget(&frozen);
    cancelled.cancel();
    assert_eq!(
        fill::fill_region_profiled(
            &frozen,
            p::SectionPolicy::Profile,
            input,
            target,
            kind,
            &features,
            &policy,
            &mut cancelled
        )
        .unwrap_err()
        .code,
        "cancelled"
    );
}
