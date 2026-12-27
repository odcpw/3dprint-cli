//! Producer-declared path purpose (I4a): the wall and fill producers declare
//! each generated path's role; the intent checks the declarations structurally
//! and never regenerates walls or fills to prove them. Software evidence only.
use threedp_rs::{deposition as d, manufacturing as m, native_slice as n, planar as p};

#[path = "fixtures/analytical_spacer.rs"]
mod spacer;

fn compose() -> (spacer::Temp, m::FrozenPlan, n::PreparedNative) {
    let (temp, frozen) = spacer::spacer();
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let prepared = n::compose(
        &frozen,
        &spacer::policy(),
        &spacer::machine(),
        &mut budget,
        |_, _| Ok(()),
    )
    .unwrap();
    (temp, frozen, prepared)
}

/// Rebuild the producers' declarations from a composed intent: each
/// attributed path (as the intent carries it), its recipe index and purpose.
fn declarations(
    intent: &d::DepositionPlan,
) -> (Vec<d::NativeGenerationRecipe>, Vec<d::DeclaredPurpose<'_>>) {
    let binding = intent.purposes.as_ref().unwrap();
    let hashes = binding
        .recipes
        .iter()
        .map(|recipe| m::canonical_hash(recipe).unwrap())
        .collect::<Vec<_>>();
    let declared = binding
        .paths
        .iter()
        .map(|(id, attribution)| d::DeclaredPurpose {
            recipe: hashes
                .iter()
                .position(|hash| *hash == attribution.generation_sha256)
                .unwrap(),
            path: &intent.paths[id],
            purpose: attribution.purpose.clone(),
            result_sha256: attribution.result_sha256.clone(),
        })
        .collect();
    (binding.recipes.clone(), declared)
}

fn rehash(plan: &mut d::DepositionPlan) {
    plan.sha256.clear();
    plan.sha256 = plan.content_hash().unwrap();
}

#[test]
fn producers_declare_every_wall_and_fill_purpose_from_their_own_output() {
    let (_temp, _frozen, prepared) = compose();
    let purposes = prepared.intent.purposes.as_ref().unwrap();
    let limits = d::Limits::default();
    let mut walls = 0;
    for wall in &prepared.walls.layers {
        let expected_result = m::canonical_hash(wall).unwrap();
        for (id, path) in &wall.paths {
            let proof = &purposes.paths[id];
            assert_eq!(
                proof.purpose,
                d::NativePathPurpose::Wall {
                    offset_index: wall.wall_levels[id]
                }
            );
            assert_eq!(proof.path_sha256, m::canonical_hash(path).unwrap());
            assert_eq!(proof.result_sha256, expected_result);
            walls += 1;
        }
    }
    let mut fills = 0;
    for product in &prepared.fills {
        let expected_result = m::canonical_hash(product).unwrap();
        for path in &product.paths {
            let proof = &purposes.paths[&path.id];
            assert_eq!(
                proof.purpose,
                d::NativePathPurpose::Fill { kind: product.kind }
            );
            assert_eq!(proof.path_sha256, m::canonical_hash(path).unwrap());
            assert_eq!(proof.result_sha256, expected_result);
            fills += 1;
        }
    }
    assert!(walls > 0 && fills > 0);
    assert_eq!(purposes.paths.len(), walls + fills);
    assert_eq!(purposes.paths.len(), prepared.intent.paths.len());
    // Every recipe hash is claimed by at least one path.
    let claimed = purposes
        .paths
        .values()
        .map(|a| a.generation_sha256.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for recipe in &purposes.recipes {
        assert!(claimed.contains(m::canonical_hash(recipe).unwrap().as_str()));
    }
    prepared.intent.validate(&limits).unwrap();
    // The identity is the crate version, never the compiled source text.
    assert_eq!(
        purposes.implementation_sha256,
        threedp_rs::evidence::implementation_identity("deposition")
    );
}

#[test]
fn forged_geometry_missing_paths_and_unclaimed_recipes_are_structural_refusals() {
    let (_temp, frozen, prepared) = compose();
    let limits = d::Limits::default();
    let intent = &prepared.intent;
    let (recipes, declared) = declarations(intent);
    let attributed = declared[0].path.id.clone();

    // A path whose geometry changed after its producer declared it (a rigid
    // one-tick translation keeps its length and funded volume consistent).
    let mut forged = intent.clone();
    for point in &mut forged.paths.get_mut(&attributed).unwrap().points {
        point.0[0] += 1e-5;
    }
    rehash(&mut forged);
    assert_eq!(
        forged.validate(&limits).unwrap_err().code,
        "purpose_path_mismatch"
    );

    // An attribution for a path the intent no longer carries.
    let mut missing = intent.clone();
    missing.paths.remove(&attributed);
    missing
        .dependencies
        .retain(|edge| edge.before != attributed && edge.after != attributed);
    rehash(&mut missing);
    assert_eq!(
        missing.validate(&limits).unwrap_err().code,
        "purpose_path_missing"
    );

    // A recipe nobody declared a path for.
    let mut orphan = intent.clone();
    let mut extra = orphan.purposes.as_ref().unwrap().recipes[0].clone();
    extra.layer_index += 1000;
    orphan.purposes.as_mut().unwrap().recipes.push(extra);
    rehash(&mut orphan);
    assert_eq!(orphan.validate(&limits).unwrap_err().code, "purpose_empty");

    // A binding that names a different frozen source.
    let mut foreign = intent.clone();
    foreign.purposes.as_mut().unwrap().frozen_plan_sha256 = "0".repeat(64);
    rehash(&mut foreign);
    assert_eq!(
        foreign.validate(&limits).unwrap_err().code,
        "purpose_mismatch"
    );

    // The same refusals at declaration time, through with_purposes.
    let fresh = || {
        d::DepositionPlan::new(
            &frozen,
            intent.paths.clone(),
            intent.dependencies.clone(),
            &limits,
        )
        .unwrap()
    };
    let budget = || p::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
    let bound = fresh()
        .with_purposes(&recipes, &declared, &limits, &mut budget())
        .unwrap();
    assert_eq!(bound.purposes.as_ref().unwrap().paths, intent.purposes.as_ref().unwrap().paths);
    assert_eq!(bound.sha256, intent.sha256);

    // A producer path the intent does not carry.
    let mut renamed = declared[0].path.clone();
    renamed.id = "fill:model:0:top:absent".into();
    let mut absent = declared.clone();
    absent[0].path = &renamed;
    assert_eq!(
        fresh()
            .with_purposes(&recipes, &absent, &limits, &mut budget())
            .unwrap_err()
            .code,
        "purpose_path_missing"
    );
    // A producer path that differs from the one the intent carries under the
    // same id (for example a compose step that shifted or re-funded it).
    let mut shifted = declared[0].path.clone();
    shifted.points[0].0[0] += 1e-5;
    let mut changed = declared.clone();
    changed[0].path = &shifted;
    assert_eq!(
        fresh()
            .with_purposes(&recipes, &changed, &limits, &mut budget())
            .unwrap_err()
            .code,
        "purpose_path_mismatch"
    );
    let mut duplicate = declared.clone();
    duplicate.push(declared[0].clone());
    assert_eq!(
        fresh()
            .with_purposes(&recipes, &duplicate, &limits, &mut budget())
            .unwrap_err()
            .code,
        "purpose_duplicate"
    );
    let mut unclaimed = recipes.clone();
    unclaimed.push(recipes[0].clone());
    assert_eq!(
        fresh()
            .with_purposes(&unclaimed, &declared, &limits, &mut budget())
            .unwrap_err()
            .code,
        "purpose_empty"
    );
    let mut out_of_range = declared.clone();
    out_of_range[0].recipe = recipes.len();
    assert_eq!(
        fresh()
            .with_purposes(&recipes, &out_of_range, &limits, &mut budget())
            .unwrap_err()
            .code,
        "purpose_recipe"
    );
    assert_eq!(
        fresh()
            .with_purposes(&[], &declared, &limits, &mut budget())
            .unwrap_err()
            .code,
        "purpose_recipe"
    );
}

// ---------------------------------------------------------------------------
// Purpose consumers, carried over from the deleted tests/native_purpose.rs.
// These test what the lowering, audit and physics consumers do with a bound
// purpose; they now bind purposes from the producers' declarations instead of
// a regeneration replay. Real generation on the retained FS01 software opening
// example; software capability checks, not measured prints.
// ---------------------------------------------------------------------------
mod consumers {
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    use threedp_rs::{
        deposition as d, evidence, fill, lowering as l, manufacturing as m, planar as p,
        sim_engine::{direct as x, run::SimOptions},
        walls,
    };

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            if !std::thread::panicking() {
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
        let temp = Temp(std::env::temp_dir().join(format!("fs09-declared-{}", uuid::Uuid::new_v4())));
        copy_tree(&root.join("src/manufacturing/example"), &temp.0);
        let mut r: m::PlanRequest =
            serde_json::from_slice(&fs::read(temp.0.join("request.json")).unwrap()).unwrap();
        r.machine.profile =
            evidence::artifact(&root.join("../profiles/qidi-q2/machine-q2-0.4.json")).unwrap();
        r.process.profile =
            evidence::artifact(&root.join("../profiles/qidi-q2/process-0.16-optimal.json"))
                .unwrap();
        r.material.profile =
            evidence::artifact(&root.join("../profiles/qidi-q2/filament-generic-pla.json"))
                .unwrap();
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
            top_thickness_mm: 0.36,
            bottom_thickness_mm: 0.36,
            accuracy: p::AccuracyPolicy::default(),
        }
    }
    fn target(x: f64, b: &mut p::WorkBudget) -> p::PolygonSet {
        let a = p::AccuracyPolicy::default();
        let q = p::Quantizer::new(&a).unwrap();
        p::PolygonSet::from_rings(
            vec![p::Ring {
                points: [[x, 99.], [x + 1., 99.], [x + 1., 101.], [x, 101.]]
                    .map(|v| q.point(v).unwrap())
                    .to_vec(),
            }],
            &a,
            b,
        )
        .unwrap()
    }
    /// One producer declaration, owned: recipe index, the producer's path,
    /// its purpose and the hash of the product it came from.
    struct Owned {
        recipe: usize,
        path: d::NativePath,
        purpose: d::NativePathPurpose,
        result_sha256: String,
    }
    struct Case {
        _temp: Temp,
        intent: d::DepositionPlan,
        recipes: Vec<d::NativeGenerationRecipe>,
        declared: Vec<Owned>,
        order: Vec<String>,
    }
    fn generated() -> Case {
        let (temp, frozen) = source();
        let mut b = budget(&frozen);
        let w = wall_policy();
        let f = fill_policy();
        let sections = p::section_plan(&frozen, &w.accuracy, &mut b).unwrap();
        let (_, features) = d::manufacturing_bindings(&frozen, &d::Limits::default()).unwrap();
        let section = &sections.objects[0][0];
        let wall = walls::generate_layer_walls(section, &features, &w, &mut b).unwrap();
        assert_eq!(wall.wall_levels[&wall.path_order[0]], 1); // actual inner-first generation
        assert!(wall.wall_levels.values().any(|n| *n == 0));
        let mut paths = wall.paths.clone();
        let mut order = wall.path_order.clone();
        let mut recipes = vec![d::NativeGenerationRecipe::walls(
            "model".into(),
            section.slab.index,
            &w,
        )];
        // The wall producer declares every path with its generated offset level.
        let wall_result = m::canonical_hash(&wall).unwrap();
        let mut declared = wall
            .paths
            .iter()
            .map(|(id, path)| Owned {
                recipe: 0,
                path: path.clone(),
                purpose: d::NativePathPurpose::Wall {
                    offset_index: wall.wall_levels[id],
                },
                result_sha256: wall_result.clone(),
            })
            .collect::<Vec<_>>();
        // This source has a real 2 mm whole stack. Fill targets are chosen
        // inside the classified exposure domains of the whole stack.
        let stack = &sections.objects[0];
        let full_walls = stack
            .iter()
            .map(|section| walls::generate_layer_walls(section, &features, &w, &mut b).unwrap())
            .collect::<Vec<_>>();
        let inputs = stack
            .iter()
            .zip(&full_walls)
            .map(|(section, walls)| fill::LayerInput { section, walls })
            .collect::<Vec<_>>();
        let shell = shell_policy();
        let surfaces = fill::classify_surfaces(&inputs, &shell, &mut b).unwrap();
        assert_eq!(surfaces.layers.len(), stack.len());
        assert!(stack.len() > 5);
        for (slot, x, kind) in [
            (0, 96., fill::FillKind::Bottom),
            (1, 96., fill::FillKind::InternalSolid),
            (4, 103., fill::FillKind::Sparse { fraction: 0.25 }),
            (stack.len() - 1, 96., fill::FillKind::Top),
        ] {
            let section = &stack[slot];
            let wall = &full_walls[slot];
            let domain = &surfaces.layers[slot];
            let allowed = match kind {
                fill::FillKind::Bottom => &domain.bottom,
                fill::FillKind::Top => &domain.top,
                fill::FillKind::InternalSolid => &domain.internal_solid,
                fill::FillKind::Sparse { .. } => &domain.sparse,
            };
            let target = target(x, &mut b);
            assert!(
                !allowed.regions.is_empty(),
                "{kind:?} needs a genuine exposure domain"
            );
            assert!(
                target
                    .boolean(allowed, p::BooleanOp::Difference, &w.accuracy, &mut b)
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty()
            );
            let fill = fill::fill_region(
                fill::LayerInput {
                    section,
                    walls: wall,
                },
                &target,
                kind,
                &features,
                &f,
                &mut b,
            )
            .unwrap();
            assert!(!fill.paths.is_empty());
            let result = m::canonical_hash(&fill).unwrap();
            for path in &fill.paths {
                order.push(path.id.clone());
                assert!(paths.insert(path.id.clone(), path.clone()).is_none());
                declared.push(Owned {
                    recipe: recipes.len(),
                    path: path.clone(),
                    purpose: d::NativePathPurpose::Fill { kind: fill.kind },
                    result_sha256: result.clone(),
                });
            }
            recipes.push(d::NativeGenerationRecipe::fill(
                "model".into(),
                section.slab.index,
                &w,
                target,
                kind,
                &f,
                &shell,
                false,
            ));
        }
        let intent = d::DepositionPlan::new(
            &frozen,
            paths,
            wall.dependencies.clone(),
            &d::Limits::default(),
        )
        .unwrap();
        Case {
            _temp: temp,
            intent,
            recipes,
            declared,
            order,
        }
    }
    fn declarations(owned: &[Owned], recipes: usize) -> Vec<d::DeclaredPurpose<'_>> {
        owned
            .iter()
            .filter(|o| o.recipe < recipes)
            .map(|o| d::DeclaredPurpose {
                recipe: o.recipe,
                path: &o.path,
                purpose: o.purpose.clone(),
                result_sha256: o.result_sha256.clone(),
            })
            .collect()
    }
    fn bind_first(c: &Case, recipes: usize) -> d::DepositionPlan {
        c.intent
            .clone()
            .with_purposes(
                &c.recipes[..recipes],
                &declarations(&c.declared, recipes),
                &d::Limits::default(),
                &mut budget(c.intent.manufacturing.single().unwrap()),
            )
            .unwrap()
    }
    fn bind(c: &Case) -> d::DepositionPlan {
        bind_first(c, c.recipes.len())
    }
    fn execution(intent: &d::DepositionPlan, order: &[String]) -> l::ExecutionPlan {
        let limits = d::Limits::default();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let machine = l::MachineProfile::captured_q2(
            &root.join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
            "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
            &limits,
        )
        .unwrap();
        let schedule = d::ScheduledPlan::from_native(intent, order, &limits).unwrap();
        let process = l::ProcessOptions {
            operating_policy: Some(
                l::resolve_operating_policy(
                    intent.manufacturing.single().unwrap(),
                    &machine,
                    &limits,
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        l::prepare(&schedule, &machine, &process, &limits).unwrap()
    }

    #[test]
    fn declared_wall_sparse_and_solid_purposes_flow_through_emission_and_physics() {
        let c = generated();
        let intent = bind(&c);
        let limits = d::Limits::default();
        assert_eq!(intent.paths, c.intent.paths);
        assert_eq!(intent.manufacturing, c.intent.manufacturing);
        let purposes = &intent.purposes.as_ref().unwrap().paths;
        assert_eq!(purposes.len(), intent.paths.len());
        let roles = purposes
            .values()
            .map(|a| a.purpose.engine_role().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            roles,
            std::collections::BTreeSet::from([
                "Outer wall",
                "Inner wall",
                "Sparse infill",
                "Internal solid infill",
                "Top surface",
                "Bottom surface"
            ])
        );
        assert!(purposes.values().any(|a| a.purpose
            == d::NativePathPurpose::Fill {
                kind: fill::FillKind::Sparse { fraction: 0.25 }
            }));
        let reopened: d::DepositionPlan =
            serde_json::from_str(&serde_json::to_string(&intent).unwrap()).unwrap();
        reopened.validate(&limits).unwrap();
        assert_eq!(reopened, intent);
        let plan = execution(&intent, &c.order);
        let output = l::emit(&plan, &limits).unwrap();
        assert!(
            l::audit(&plan, output.gcode.as_bytes(), &output.sidecar, &limits)
                .unwrap()
                .nominal_geometry_verified
        );
        let input = x::DirectOptions::default();
        for prepared in [
            x::prepare_execution(&plan, &input).unwrap(),
            x::prepare_emitted(&plan, &output, &input).unwrap(),
        ] {
            assert!(
                !prepared
                    .issues()
                    .iter()
                    .any(|v| v["code"] == "model_role_defaulted")
            );
            let mut seen = std::collections::BTreeSet::new();
            for row in prepared.moves().iter().filter(|r| {
                r.process.extrusion_mm > 0. && r.origin.object_id.as_deref() == Some("model")
            }) {
                let proof = row.origin.native_purpose.as_ref().unwrap();
                assert_eq!(row.process.role, proof.purpose.engine_role().unwrap());
                assert!(purposes.values().any(|actual| actual == proof));
                seen.insert(row.process.role.clone());
            }
            assert_eq!(seen.len(), 6);
        }
        let opts = SimOptions {
            thermal: "lumped".into(),
            ambient_c: Some(35.),
            element_mm: 0.5,
            raster_mm: 0.1,
            max_elements: 200_000,
            ..Default::default()
        };
        let direct = x::simulate_execution(&plan, &opts, &input).unwrap();
        let emitted = x::simulate_emitted(&plan, &output, &opts, &input).unwrap();
        assert!(!direct.view.is_empty());
        assert_eq!(direct.view.cls, emitted.view.cls);
        assert_eq!(direct.view.outer, emitted.view.outer);
        assert_eq!(direct.view.len(), emitted.view.len());
        for (a, b) in direct.view.area.iter().zip(&emitted.view.area) {
            assert!((a - b).abs() <= 1e-5);
        }
        assert_eq!(direct.report["optimizer_eligibility"]["eligible"], false);
        assert!(direct.report["volume_accounting"]["simulated_delivered_mm3"].is_number());
        for field in ["desired_known_mm3", "commanded_signed_known_mm3"] {
            assert!(
                (direct.report["volume_accounting"][field].as_f64().unwrap()
                    - emitted.report["volume_accounting"][field].as_f64().unwrap())
                .abs()
                    < 1e-6
            );
        }
    }

    #[test]
    fn absent_purpose_stays_unknown_and_binding_obeys_cancellation() {
        let c = generated();
        let plan = execution(&c.intent, &c.order);
        let prepared = x::prepare_execution(&plan, &x::DirectOptions::default()).unwrap();
        assert!(
            prepared
                .issues()
                .iter()
                .any(|v| v["code"] == "model_role_defaulted")
        );
        assert!(
            prepared
                .moves()
                .iter()
                .all(|r| r.origin.native_purpose.is_none())
        );
        let mut cancelled = budget(c.intent.manufacturing.single().unwrap());
        cancelled.cancel();
        assert_eq!(
            c.intent
                .clone()
                .with_purposes(
                    &c.recipes,
                    &declarations(&c.declared, c.recipes.len()),
                    &d::Limits::default(),
                    &mut cancelled
                )
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn audited_sidecar_and_fresh_feature_cannot_swap_or_invent_purpose() {
        let c = generated();
        let intent = bind(&c);
        let plan = execution(&intent, &c.order);
        let l = d::Limits::default();
        let output = l::emit(&plan, &l).unwrap();
        let mut forged = output.clone();
        let purpose = forged
            .sidecar
            .commands
            .iter_mut()
            .find_map(|c| c.native_purpose.as_mut())
            .unwrap();
        purpose.purpose = d::NativePathPurpose::Fill {
            kind: fill::FillKind::Sparse { fraction: 0.731 },
        };
        forged.sidecar.sha256 = forged.sidecar.content_hash().unwrap();
        assert!(x::prepare_emitted(&plan, &forged, &x::DirectOptions::default()).is_err());
        let mut forged = output.clone();
        assert!(forged.gcode.contains("; FEATURE: Outer wall"));
        forged.gcode = forged
            .gcode
            .replacen("; FEATURE: Outer wall", "; FEATURE: Sparse infill", 1);
        forged.sidecar.gcode_sha256 = evidence::digest_bytes(forged.gcode.as_bytes());
        forged.sidecar.sha256 = forged.sidecar.content_hash().unwrap();
        assert_eq!(
            l::audit(&plan, forged.gcode.as_bytes(), &forged.sidecar, &l)
                .unwrap_err()
                .code,
            "purpose_attribution"
        );
    }

    #[test]
    fn missing_purpose_resets_feature_after_bound_walls() {
        let c = generated();
        // Only the wall producer's declarations are bound.
        let intent = bind_first(&c, 1);
        let plan = execution(&intent, &c.order);
        let limits = d::Limits::default();
        let output = l::emit(&plan, &limits).unwrap();
        l::audit(&plan, output.gcode.as_bytes(), &output.sidecar, &limits).unwrap();
        let lines = output.gcode.lines().collect::<Vec<_>>();
        let mut bound_seen = false;
        let mut unknown_seen = false;
        for span in &output.sidecar.commands {
            if span.origin.phase != l::Phase::Deposition {
                continue;
            }
            // Four fresh comments immediately precede each executable deposition:
            // FEATURE, WIDTH, HEIGHT and LAYER_HEIGHT. No modal role carry-over.
            let feature = lines[span.line - 5];
            if let Some(proof) = &span.native_purpose {
                assert_eq!(
                    feature,
                    format!("; FEATURE: {}", proof.purpose.engine_role().unwrap())
                );
                bound_seen = true;
            } else {
                assert!(bound_seen);
                assert_eq!(feature, "; FEATURE: Unknown");
                unknown_seen = true;
            }
        }
        assert!(bound_seen && unknown_seen);
        let prepared = x::prepare_emitted(&plan, &output, &x::DirectOptions::default()).unwrap();
        assert!(
            prepared
                .issues()
                .iter()
                .any(|v| v["code"] == "model_role_defaulted")
        );
    }

    #[test]
    fn auxiliary_reconstruction_keeps_its_original_consumer_purpose_binding() {
        let c = generated();
        let limits = d::Limits::default();
        let policy = fill::AuxiliaryPolicy {
            kind: fill::AuxiliaryKind::Skirt,
            source_object_ids: vec!["model".into()],
            width_mm: 0.42,
            nozzle_diameter_mm: 0.4,
            separation_mm: 1.,
            loops: 1,
            spacing_mm: 0.42,
            bed_clearance_mm: 1.,
            arc_tolerance_mm: 0.001,
            tool: 0,
            accuracy: p::AccuracyPolicy::default(),
        };
        // Both real construction orders are supported. Auxiliary evidence binds
        // the exact original consumers, not a later merged-plan purpose declaration.
        for bind_consumers_first in [false, true] {
            let consumers = if bind_consumers_first {
                bind(&c)
            } else {
                c.intent.clone()
            };
            let generated = fill::generate_auxiliary(
                consumers.manufacturing.single().unwrap(),
                &consumers,
                &policy,
                &limits,
                &mut budget(consumers.manufacturing.single().unwrap()),
            )
            .unwrap();
            assert!(!generated.paths.is_empty());
            let mut merged = d::DepositionPlan::new_with_auxiliary(
                &consumers,
                &generated,
                &limits,
                &mut budget(consumers.manufacturing.single().unwrap()),
            )
            .unwrap();
            if !bind_consumers_first {
                merged = merged
                    .with_purposes(
                        &c.recipes,
                        &declarations(&c.declared, c.recipes.len()),
                        &limits,
                        &mut budget(consumers.manufacturing.single().unwrap()),
                    )
                    .unwrap();
            }
            merged.validate(&limits).unwrap();
            assert_eq!(
                merged.auxiliary.as_ref().unwrap().consumer_purposes,
                consumers.purposes
            );
            assert_eq!(
                merged.purposes.as_ref().unwrap().paths.len(),
                c.intent.paths.len()
            );
            for auxiliary in &generated.paths {
                assert!(
                    !merged
                        .purposes
                        .as_ref()
                        .unwrap()
                        .paths
                        .contains_key(&auxiliary.id)
                );
            }
            let mut forged = merged.clone();
            forged.auxiliary.as_mut().unwrap().consumer_purposes = if bind_consumers_first {
                None
            } else {
                merged.purposes.clone()
            };
            forged.sha256 = forged.content_hash().unwrap();
            assert_eq!(
                forged.validate(&limits).unwrap_err().code,
                "auxiliary_consumers_changed"
            );
        }
    }
}
