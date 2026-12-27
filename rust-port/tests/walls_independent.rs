//! Independent FS05 checks of nominal bead geometry, not measured plastic.
//! Analytic STL fixtures are generated here. Captured development inputs are
//! kept in private regression tests; no donor attribution is used as source proof.
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use threedp_rs::deposition::{self, CrossSection, Limits, NativePath};
use threedp_rs::manufacturing::*;
use threedp_rs::planar::{self, AccuracyPolicy, SectionedPlan, WorkBudget};
use threedp_rs::walls::{self, LayerWalls, WallOrder, WallPolicy};
use threedp_rs::{docs_input, evidence};

type Triangle = [[f64; 3]; 3];

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("fs05-independent-{}", uuid::Uuid::new_v4()));
        copy_tree(&crate_root().join("src/manufacturing/example"), &root);
        Self(root)
    }

    fn mesh(&self, triangles: &[Triangle]) -> PathBuf {
        let path = self.0.join("cad/test.stl");
        let mut stl = String::from("solid independent\n");
        for face in triangles {
            stl.push_str("facet normal 0 0 0\nouter loop\n");
            for [x, y, z] in face {
                stl.push_str(&format!("vertex {x} {y} {z}\n"));
            }
            stl.push_str("endloop\nendfacet\n");
        }
        stl.push_str("endsolid independent\n");
        fs::write(&path, stl).unwrap();
        path
    }

    fn freeze(&self, mesh: &Path, features: &[Protected], extent: [f64; 3]) -> FrozenPlan {
        self.freeze_with_width(mesh, features, extent, 0.4)
    }

    fn freeze_with_width(
        &self,
        mesh: &Path,
        features: &[Protected],
        extent: [f64; 3],
        width: f64,
    ) -> FrozenPlan {
        let mut request: PlanRequest =
            serde_json::from_slice(&fs::read(self.0.join("request.json")).unwrap()).unwrap();
        let (_, mut brief) = docs_input::read_one(&self.0.join("brief/brief.md")).unwrap();
        let template = brief["interfaces"][0].clone();
        brief["name"] = json!("independent-wall-intent");
        brief["intent"] =
            json!("Explicit software geometry expectations; no physical qualification.");
        brief["interfaces"] = json!(features.iter().map(|f| {
            let mut interface = template.clone();
            interface["id"] = json!(f.id);
            interface["contact"] = json!(if f.empty { "passes-through" } else { "supports" });
            interface["mates_with"] = json!("independently specified software geometry");
            interface["dims"] = json!({"extent": {
                "value": f.nominal, "unit": "mm", "confidence": "assumed",
                "derivation": "Analytic fixture or retained source dimension; not a physical measurement.",
                "tolerance_mm": 0.0
            }});
            interface
        }).collect::<Vec<_>>());
        brief["requirements"] = json!([]);
        brief["acceptance"] = json!(features.iter().map(|f| json!({
            "id": format!("accept-{}", f.id), "interface": f.id,
            "check": "Independent nominal geometry check", "instrument": "source dimensions and path geometry",
            "pass": "Declared boundary and opening remain within the test's explicit geometric bound"
        })).collect::<Vec<_>>());
        brief["tolerances"]["per_interface"] = json!({});
        for (axis, value) in ["x_mm", "y_mm", "z_mm"].into_iter().zip(extent) {
            brief["envelope"][axis]["value"] = json!(value);
            brief["envelope"][axis]["derivation"] =
                json!("Declared dimensions of this exact test input.");
        }
        let brief_path = self.0.join("brief/brief.md");
        fs::write(
            &brief_path,
            format!(
                "# Independent wall intent\n\n```json\n{}\n```\n",
                serde_json::to_string_pretty(&brief).unwrap()
            ),
        )
        .unwrap();
        let brief_artifact = evidence::artifact(&brief_path).unwrap();

        // Bind the actual test authoring source, rather than claiming execution
        // by build123d. Retained inputs preserve their own pinned byte identity.
        let source = self.0.join("cad/walls_independent.rs");
        fs::write(&source, include_str!("walls_independent.rs")).unwrap();
        let mesh_artifact = evidence::artifact(mesh).unwrap();
        let cad_path = self.0.join("cad/opening.cad-part.json");
        let mut cad: Value = serde_json::from_slice(&fs::read(&cad_path).unwrap()).unwrap();
        cad["brief"] = json!(brief_artifact);
        cad["source"] = json!(evidence::artifact(&source).unwrap());
        cad["exports"] =
            json!([{"format": "stl", "object_name": "independent-solid", "file": mesh_artifact}]);
        cad["notes"] = json!(
            "Software test binding of a constructed mesh or retained development STL. CAD generation, physical measurements and qualification are not claimed."
        );
        // This is a private test workspace copied from the example. Replace its
        // template record before freezing; production publication stays exclusive.
        fs::write(&cad_path, serde_json::to_vec_pretty(&cad).unwrap()).unwrap();
        request.source = WorkspaceSource::Engineered {
            brief: brief_artifact.clone(),
            cad: evidence::artifact(&cad_path).unwrap(),
            export_index: 0,
        };
        let geometry = Geometry {
            artifact: mesh_artifact,
            units: "mm".into(),
            source_to_part: IDENTITY,
            part_to_plate: IDENTITY,
        };
        request.finished_target.geometry = geometry.clone();
        request.objects[0].geometry = geometry.clone();
        request.features = features
            .iter()
            .map(|f| Feature {
                id: f.id.into(),
                object_id: "model".into(),
                description: "Independent explicit protected region".into(),
                lineage: vec!["independent-source-intent".into()],
                mapping: FeatureMapping::Direct {
                    geometry: geometry.clone(),
                    selector: Selector::Bounds {
                        min_mm: f.lo,
                        max_mm: f.hi,
                    },
                },
            })
            .collect();
        request.requirements.clear();
        for (i, f) in features.iter().enumerate() {
            let origin = RequirementOrigin {
                document: brief_artifact.clone(),
                pointer: format!("/interfaces/{i}/dims/extent"),
                conversation: "software-independent-fs05".into(),
            };
            let dimension = Requirement {
                id: format!("dimension-{}", f.id),
                purpose: "Retain explicit source geometry".into(),
                class: RequirementClass::HardGeometry,
                feature_ids: vec![f.id.into()],
                stage: AcceptanceStage::DepositedPath,
                criterion: Criterion::Dimension {
                    nominal_mm: f.nominal,
                    minimum_mm: f.nominal,
                    maximum_mm: f.nominal,
                },
                evidence_method: "Analytic nominal geometry; physical behavior remains unmeasured"
                    .into(),
                origin,
                qualification: None,
            };
            request.requirements.push(dimension.clone());
            if f.empty {
                let mut opening = dimension;
                opening.id = format!("opening-{}", f.id);
                opening.criterion = Criterion::PreserveOpening {
                    minimum_clearance_mm: f.nominal,
                };
                request.requirements.push(opening);
            }
        }
        request.design_freedom.clear();
        let profiles = crate_root().parent().unwrap().join("profiles/qidi-q2");
        request.machine = ProfileIdentity {
            id: "qidi-q2-0.4".into(),
            profile: evidence::artifact(&profiles.join("machine-q2-0.4.json")).unwrap(),
        };
        // Width alternatives are separate bound process candidates. Preserve the
        // captured layer settings, without calling a changed width calibrated.
        let mut process: Value =
            serde_json::from_slice(&fs::read(profiles.join("process-0.16-optimal.json")).unwrap())
                .unwrap();
        process["line_width"] = json!(width.to_string());
        let process_path = self.0.join("wall-process.json");
        fs::write(&process_path, serde_json::to_vec_pretty(&process).unwrap()).unwrap();
        request.process = ProfileIdentity {
            id: format!("software-wall-width-{width}"),
            profile: evidence::artifact(&process_path).unwrap(),
        };
        request.layer_policy = Some(ProfileLayerPolicy {
            first_height: LayerValueRef {
                profile: LayerProfile::Process,
                pointer: "/initial_layer_print_height".into(),
            },
            regular_height: LayerValueRef {
                profile: LayerProfile::Process,
                pointer: "/layer_height".into(),
            },
            minimum_height: LayerValueRef {
                profile: LayerProfile::Machine,
                pointer: "/min_layer_height/0".into(),
            },
            maximum_height: LayerValueRef {
                profile: LayerProfile::Machine,
                pointer: "/max_layer_height/0".into(),
            },
            snap_within_accuracy: true,
            thin_final_layer: ThinFinalLayer::MergePrevious,
        });
        request.slabs = FixedSlabs {
            origin_z_mm: 0.,
            height_mm: 0.16,
            count: (extent[2] / 0.16).ceil() as u32 + 2,
        };
        request.resources = resources();
        let frozen = threedp_rs::manufacturing::freeze(&self.0, request).unwrap();
        let published = self.0.join("frozen-plan.json");
        frozen.publish(&published).unwrap();
        let reopened = FrozenPlan::read(&published).unwrap();
        assert_eq!(frozen, reopened);
        reopened
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Protected {
    id: &'static str,
    lo: [f64; 3],
    hi: [f64; 3],
    nominal: f64,
    empty: bool,
}

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
}
fn resources() -> ResourceBudget {
    ResourceBudget {
        memory_bytes: 512 * 1024 * 1024,
        wall_time_seconds: 60,
        max_candidates: 1,
        max_input_bytes: 4 * 1024 * 1024,
    }
}
fn budget() -> WorkBudget {
    WorkBudget::new(&resources()).unwrap()
}
fn sections(plan: &FrozenPlan) -> SectionedPlan {
    let result = planar::section_plan(plan, &AccuracyPolicy::default(), &mut budget()).unwrap();
    assert!(
        result.layer_policy.is_some(),
        "wall plans must bind actual profile layer policy"
    );
    assert_eq!(result.request_sha256, plan.request_sha256());
    assert_eq!(result.slabs[0].top - result.slabs[0].bottom, 20_000);
    result
}

fn quad(out: &mut Vec<Triangle>, [a, b, c, d]: [[f64; 3]; 4]) {
    out.extend([[a, b, c], [a, c, d]]);
}
fn ring_mesh(outer_half: f64, inner_half: f64) -> Vec<Triangle> {
    let circle = |r: f64| [[-r, -r], [r, -r], [r, r], [-r, r]];
    let outside = circle(outer_half);
    let inside = circle(inner_half);
    let p = |xy: [f64; 2], z| [xy[0], xy[1], z];
    let mut triangles = vec![];
    for i in 0..4 {
        let j = (i + 1) % 4;
        let [a, b, c, d] = [outside[i], outside[j], inside[j], inside[i]];
        quad(
            &mut triangles,
            [p(a, 0.84), p(b, 0.84), p(c, 0.84), p(d, 0.84)],
        );
        quad(&mut triangles, [p(d, 0.), p(c, 0.), p(b, 0.), p(a, 0.)]);
        quad(&mut triangles, [p(a, 0.), p(b, 0.), p(b, 0.84), p(a, 0.84)]);
        quad(&mut triangles, [p(c, 0.), p(d, 0.), p(d, 0.84), p(c, 0.84)]);
    }
    triangles
}
fn concave_mesh() -> Vec<Triangle> {
    let polygon = [[0., 0.], [8., 0.], [8., 4.], [4., 4.], [4., 8.], [0., 8.]];
    let p = |i: usize, z| [polygon[i][0], polygon[i][1], z];
    let mut triangles = vec![];
    for i in 0..6 {
        let j = (i + 1) % 6;
        quad(&mut triangles, [p(i, 0.), p(j, 0.), p(j, 0.84), p(i, 0.84)]);
    }
    for [a, b, c] in [[0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 5]] {
        triangles.push([p(a, 0.84), p(b, 0.84), p(c, 0.84)]);
        triangles.push([p(c, 0.), p(b, 0.), p(a, 0.)]);
    }
    triangles
}

fn distance_to_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let dd = d[0] * d[0] + d[1] * d[1];
    let t = if dd == 0. {
        0.
    } else {
        (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / dd).clamp(0., 1.)
    };
    (p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1])
}
fn nominal_signed_distance(point: [f64; 2], paths: &[NativePath]) -> f64 {
    paths
        .iter()
        .flat_map(|path| {
            path.points.windows(2).map(move |pair| {
                distance_to_segment(
                    point,
                    [pair[0].0[0], pair[0].0[1]],
                    [pair[1].0[0], pair[1].0[1]],
                ) - path.bead.width_mm / 2.
            })
        })
        .fold(f64::INFINITY, f64::min)
}
fn polygon_area(polygons: &planar::PolygonSet) -> f64 {
    // Measure returned integer polygons ourselves; their own area report is
    // not the expected result. Fixture magnitudes are safely within i128.
    let mut twice_area = 0_i128;
    for ring in polygons.rings() {
        for i in 0..ring.points.len() {
            let a = ring.points[i];
            let b = ring.points[(i + 1) % ring.points.len()];
            twice_area += i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x);
        }
    }
    twice_area as f64 * polygons.quantum_mm.powi(2) / 2.
}
fn independently_check_volumes(paths: &[NativePath]) -> f64 {
    assert!(!paths.is_empty());
    paths
        .iter()
        .map(|path| {
            assert!(matches!(
                path.bead.cross_section,
                CrossSection::RoundedRectangle
            ));
            let h = path.bead.height_mm;
            let w = path.bead.width_mm;
            assert!(w >= h && h > 0.);
            let length: f64 = path
                .points
                .windows(2)
                .map(|p| (p[1].0[0] - p[0].0[0]).hypot(p[1].0[1] - p[0].0[1]))
                .sum();
            let expected = length * (h * (w - h) + PI * h * h / 4.);
            assert!(
                (path.desired_volume_mm3 - expected).abs() <= 1e-10 * expected.max(1.),
                "{} volume {}, independent integral {}",
                path.id,
                path.desired_volume_mm3,
                expected
            );
            assert_eq!(
                path.points.first(),
                path.points.last(),
                "wall loop must be explicit and closed"
            );
            assert!(
                path.points
                    .iter()
                    .all(|p| (p.0[2] - path.stratum.top_z_mm).abs() < 1e-10)
            );
            expected
        })
        .sum()
}

fn policy(width: f64) -> WallPolicy {
    WallPolicy {
        width_mm: width,
        nozzle_diameter_mm: 0.4,
        count: 1,
        spacing_mm: width,
        order: WallOrder::OuterFirst,
        join: planar::OffsetJoin::Miter { limit: 2. },
        arc_tolerance_mm: 0.001,
        // Round bead envelopes cannot fill the exact square's sharp corners.
        // The FS00 initial native limit is 0.10 mm. A 0.5-mm bead's
        // sharp-corner deficit exceeds it and must remain explicitly unresolved.
        max_boundary_deviation_mm: 0.10,
        boundary_sample_step_mm: 0.01,
        tool: 0,
        accuracy: AccuracyPolicy::default(),
    }
}
fn path_values(layer: &LayerWalls) -> Vec<NativePath> {
    layer.paths.values().cloned().collect()
}

fn assert_layer_accounting(layer: &LayerWalls) {
    let measured = independently_check_volumes(&path_values(layer));
    assert!((layer.desired_volume_mm3 - measured).abs() < 1e-9 * measured.max(1.));
    assert!(layer.numerical_error_bound_mm.is_finite() && layer.numerical_error_bound_mm >= 0.);
    assert!(layer.numerical_error_bound_mm <= AccuracyPolicy::default().max_boundary_error_mm);
    let mut order = layer.path_order.clone();
    order.sort();
    assert_eq!(order, layer.paths.keys().cloned().collect::<Vec<_>>());
    for dependency in &layer.dependencies {
        let a = layer
            .path_order
            .iter()
            .position(|id| id == &dependency.before)
            .unwrap();
        let b = layer
            .path_order
            .iter()
            .position(|id| id == &dependency.after)
            .unwrap();
        assert!(a < b, "local order must respect {dependency:?}");
    }
}

#[test]
fn frozen_square_ring_preserves_opening_and_width_changes_recompute_nominal_volume() {
    let protected = [Protected {
        id: "opening",
        lo: [-2., -2., 0.],
        hi: [2., 2., 0.84],
        nominal: 4.,
        empty: true,
    }];
    let mut volumes = vec![];
    for width in [0.4, 0.42, 0.5] {
        let workspace = Workspace::new();
        let mesh = workspace.mesh(&ring_mesh(5., 2.));
        let frozen = workspace.freeze_with_width(&mesh, &protected, [10., 10., 0.84], width);
        let sectioned = sections(&frozen);
        assert_eq!(sectioned.slabs.len(), 5);
        let original_geometry = evidence::digest(&mesh).unwrap();
        let settings = policy(width);
        let walls = walls::generate_walls(
            &frozen,
            &sectioned,
            &settings,
            &Limits::default(),
            &mut budget(),
        )
        .unwrap();
        if width == 0.5 {
            assert!(
                walls.deposition.is_none(),
                "a boundary failure must not yield schedulable intent"
            );
            assert!(
                walls
                    .unresolved
                    .iter()
                    .any(|i| i.code == "boundary_undercoverage"),
                "the 0.10356-mm corner deficit must not be accepted at a 0.10-mm limit"
            );
        } else {
            let deposition = walls.deposition.as_ref().unwrap_or_else(|| {
                panic!(
                    "the protected ring must yield valid deposition intent: {:?}",
                    walls.unresolved
                )
            });
            deposition.validate(&Limits::default()).unwrap();
            assert_eq!(
                deposition.manufacturing_request_sha256,
                frozen.request_sha256()
            );
            let (_, source_features) =
                deposition::manufacturing_bindings(&frozen, &Limits::default()).unwrap();
            assert_eq!(deposition.features, source_features);
            assert!(
                !walls
                    .unresolved
                    .iter()
                    .any(|i| i.code == "boundary_undercoverage"),
                "the 0.4-mm candidate must satisfy the original boundary limit: {:?}",
                walls.unresolved
            );
        }
        assert_eq!(walls.layers.len(), 5);
        let mut actual = 0.;
        for layer in &walls.layers {
            assert_eq!(
                layer.paths.len(),
                2,
                "one outer and one opening loop per layer"
            );
            assert_layer_accounting(layer);
            let paths = path_values(layer);
            // Area of the radius-w/2 tube around a square of perimeter L is
            // L*w + (pi-4)*(w/2)^2. The two disjoint loops have total L=56.
            let expected_sweep = 56. * width + (PI - 4.) * width * width / 2.;
            let epsilon = settings.arc_tolerance_mm + 8. * settings.accuracy.quantum_mm;
            let area_error = (112. + 4. * PI * width) * epsilon + 4. * PI * epsilon * epsilon;
            let covered = polygon_area(&layer.coverage);
            assert!(
                (covered - expected_sweep).abs() <= area_error,
                "nominal sweep area {covered}, analytic {expected_sweep} +/- {area_error}"
            );
            let residual = polygon_area(&layer.residual_interior);
            let excess = polygon_area(&layer.excess);
            assert!(
                (covered + residual - excess - 84.).abs() < 1e-8,
                "source area must reconcile without discarding future fill"
            );
            assert!(
                residual > 0.,
                "FS05 must preserve the unfilled interior for FS06"
            );
            let h = (layer.slab.top - layer.slab.bottom) as f64 * settings.accuracy.quantum_mm;
            let expected = 56. * (h * (width - h) + PI * h * h / 4.);
            assert!(
                (layer.desired_volume_mm3 - expected).abs() < 1e-8,
                "width {width}: expected analytic volume {expected}, got {}",
                layer.desired_volume_mm3
            );
            // Full protected square stays empty, including points arbitrarily
            // close to its edges. A midpoint/centroid-only check would miss fill.
            for i in 0..=40 {
                let t = -2. + 4. * i as f64 / 40.;
                for p in [[-2., t], [2., t], [t, -2.], [t, 2.]] {
                    assert!(
                        nominal_signed_distance(p, &paths) >= -0.00005,
                        "opening invaded at {p:?}"
                    );
                }
            }
            for p in [[-5., -5.], [5., -5.], [5., 5.], [-5., 5.], [0., 5.]] {
                let deficit = nominal_signed_distance(p, &paths).max(0.);
                assert!(
                    deficit <= (2_f64.sqrt() - 1.) * width / 2. + 0.00005,
                    "width {width}, source point {p:?}: nominal deficit {deficit} exceeds analytic corner allowance {}",
                    (2_f64.sqrt() - 1.) * width / 2. + 0.00005
                );
                assert!(
                    deficit
                        <= layer
                            .boundary
                            .as_ref()
                            .unwrap()
                            .maximum_deficit_upper_bound_mm
                            + 1e-9,
                    "reported bound underestimates independently measured boundary deficit"
                );
            }
            for path in &paths {
                for pair in path.points.windows(2) {
                    for p in pair {
                        assert!(
                            p.0[0].abs() + width / 2. <= 5.00005
                                && p.0[1].abs() + width / 2. <= 5.00005,
                            "nominal bead escapes approved exterior"
                        );
                    }
                }
            }
            actual += layer.desired_volume_mm3;
        }
        let expected =
            56. * (width * 0.84 - (1. - PI / 4.) * (0.2_f64.powi(2) + 4. * 0.16_f64.powi(2)));
        assert!((actual - expected).abs() < 1e-8);
        volumes.push(actual);
        assert_eq!(
            evidence::digest(&mesh).unwrap(),
            original_geometry,
            "wall width choices cannot rewrite approved geometry"
        );
        frozen.verify().unwrap();
    }
    assert!((volumes[1] - volumes[0] - 0.9408).abs() < 1e-8);
    assert!((volumes[2] - volumes[0] - 4.704).abs() < 1e-8);
}

#[test]
fn concave_notch_stays_empty_and_its_boundary_has_bounded_nominal_deficit() {
    let workspace = Workspace::new();
    let mesh = workspace.mesh(&concave_mesh());
    let protected = [Protected {
        id: "notch",
        lo: [4., 4., 0.],
        hi: [8., 8., 0.84],
        nominal: 4.,
        empty: true,
    }];
    let frozen = workspace.freeze(&mesh, &protected, [8., 8., 0.84]);
    let sectioned = sections(&frozen);
    let output = walls::generate_walls(
        &frozen,
        &sectioned,
        &policy(0.4),
        &Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        output.deposition.is_some(),
        "the concave protected opening must yield valid intent"
    );
    assert_eq!(output.layers.len(), 5);
    for layer in &output.layers {
        assert_layer_accounting(layer);
        let paths = path_values(layer);
        for i in 0..=40 {
            for j in 0..=40 {
                let p = [4. + i as f64 / 10., 4. + j as f64 / 10.];
                assert!(
                    nominal_signed_distance(p, &paths) >= -0.00005,
                    "concave protected void invaded: {p:?}"
                );
            }
        }
        for i in 0..=40 {
            let t = 4. + i as f64 / 10.;
            for p in [[4., t], [t, 4.]] {
                assert!(
                    nominal_signed_distance(p, &paths) <= 0.083,
                    "concave boundary omitted: {p:?}"
                );
            }
        }
        for p in [[2., 0.2], [0.2, 6.], [7.8, 2.], [2., 7.8]] {
            assert!(
                nominal_signed_distance(p, &paths) <= 0.00005,
                "useful wall coverage missing at {p:?}"
            );
        }
    }
}

#[test]
fn impossible_protected_thin_ring_keeps_located_unresolved_geometry() {
    let workspace = Workspace::new();
    let mesh = workspace.mesh(&ring_mesh(2.15, 2.));
    let protected = [
        Protected {
            id: "opening",
            lo: [-2., -2., 0.],
            hi: [2., 2., 0.84],
            nominal: 4.,
            empty: true,
        },
        Protected {
            id: "thin-wall",
            lo: [2., -1., 0.],
            hi: [2.15, 1., 0.84],
            nominal: 0.15,
            empty: false,
        },
    ];
    let frozen = workspace.freeze(&mesh, &protected, [4.3, 4.3, 0.84]);
    let sectioned = sections(&frozen);
    let (_, features) = deposition::manufacturing_bindings(&frozen, &Limits::default()).unwrap();
    let layer = &sectioned.objects[0][0];
    let result =
        walls::generate_layer_walls(layer, &features, &policy(0.4), &mut budget()).unwrap();
    assert!(
        result.paths.is_empty(),
        "a 0.4 mm round bead cannot fit a 0.15 mm ring without thickening it"
    );
    assert_eq!(result.desired_volume_mm3, 0.);
    assert!(
        result
            .unresolved_geometry
            .area_mm2(&AccuracyPolicy::default())
            .unwrap()
            > 0.
    );
    assert!(!result.unresolved.is_empty());
    assert!(
        result
            .unresolved
            .iter()
            .any(|issue| issue.object_id == "model"
                && issue.layer == layer.slab.index
                && issue.feature_ids.iter().any(|id| id == "thin-wall")
                && !issue.message.is_empty()),
        "missing protected material must stay located: {:?}",
        result.unresolved
    );
    // No success path may label this empty path set as coverage of the solid.
    assert!(result.coverage.regions.is_empty());
}

#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/walls_independent-regressions.rs"));

