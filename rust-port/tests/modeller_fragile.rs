//! FR: dense wall-thickness map and fragile-feature candidates.
//!
//! Analytic fixtures are built with the manifold kernel (a crate dependency already used by
//! construct) or written here directly; every expectation (pin 0.8 mm x 8 mm, fin 1.5 mm,
//! ornament bounds) is stated from the construction, not read back from the implementation.
use manifold_rust::linalg::Vec3;
use manifold_rust::manifold::Manifold;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use threedp_rs::modeller::measure::fragile::{self, FragileProfile, RegionKind};
use threedp_rs::modeller::measure::wallmap::{self, MeshGraph};
use threedp_rs::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
use threedp_rs::modeller::spatial::{FirstHit, RayQueryStats, SpatialIndex, SpatialLimits};

fn asset_from(meshes: Vec<(Vec<[f64; 3]>, Vec<[u32; 3]>)>) -> ModelAsset {
    let mut out = ModelAsset {
        meshes: vec![],
        objects: vec![],
        materials: vec![],
        textures: vec![],
        source_to_mm_z_up: IDENTITY,
        normalization: IDENTITY,
        diagnostics: vec![],
    };
    for (i, (positions, triangles)) in meshes.into_iter().enumerate() {
        let faces = triangles.len();
        out.meshes.push(Mesh {
            id: format!("m{i}"),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; faces],
        });
        out.objects.push(ModelObject {
            id: format!("o{i}"),
            name: format!("o{i}"),
            mesh: i,
            transform: IDENTITY,
        });
    }
    out
}

fn mesh_of(m: &Manifold) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let gl = m.get_mesh_gl64(0);
    let np = gl.num_prop as usize;
    assert!(np >= 3);
    let positions = gl
        .vert_properties
        .chunks(np)
        .map(|v| [v[0], v[1], v[2]])
        .collect();
    let triangles = gl
        .tri_verts
        .chunks(3)
        .map(|t| [t[0] as u32, t[1] as u32, t[2] as u32])
        .collect();
    (positions, triangles)
}

/// Block [0,20]x[0,20]x[0,10]; pin d=0.8 h=8 at (5,5); fin 1.5 (x) x 10 (y) x 6 (z) at x 13.25..14.75.
fn block_pin_fin() -> Manifold {
    let block = Manifold::cube(Vec3::new(20., 20., 10.), false);
    let pin = Manifold::cylinder(8.5, 0.4, 0.4, 32).translate(Vec3::new(5., 5., 9.5));
    let fin = Manifold::cube(Vec3::new(1.5, 10., 6.5), false).translate(Vec3::new(13.25, 5., 9.5));
    block.union(&pin).union(&fin)
}

/// Finely tessellated closed box (n x n quads per side), outward winding.
fn grid_box(size: f64, n: usize) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    let step = size / n as f64;
    // (normal axis, sign)
    for (axis, sign) in [(0, 1.), (0, -1.), (1, 1.), (1, -1.), (2, 1.), (2, -1.)] {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        let base = positions.len() as u32;
        for i in 0..=n {
            for j in 0..=n {
                let mut p = [0.; 3];
                p[axis] = if sign > 0. { size } else { 0. };
                p[u] = i as f64 * step;
                p[v] = j as f64 * step;
                positions.push(p);
            }
        }
        let id = |i: usize, j: usize| base + (i * (n + 1) + j) as u32;
        for i in 0..n {
            for j in 0..n {
                let (a, b, c, d) = (id(i, j), id(i + 1, j), id(i + 1, j + 1), id(i, j + 1));
                // u x v = +axis for the (u,v) cyclic order; flip for the negative side.
                if sign > 0. {
                    triangles.push([a, b, c]);
                    triangles.push([a, c, d]);
                } else {
                    triangles.push([a, c, b]);
                    triangles.push([a, d, c]);
                }
            }
        }
    }
    (positions, triangles)
}

fn analyse(asset: &ModelAsset) -> (MeshGraph, fragile::Analysis) {
    let profile = FragileProfile::default_profile();
    let index = SpatialIndex::build(asset, &SpatialLimits::default()).unwrap();
    let graph = MeshGraph::build(asset, 1_000_000).unwrap();
    let map = wallmap::compute(&graph, &index, &profile.wall, None).unwrap();
    assert!(map.coverage.complete);
    let analysis = fragile::analyse(&graph, &map, &profile, profile.min_wall_mm);
    (graph, analysis)
}

fn inside(bounds: [[f64; 3]; 2], lo: [f64; 3], hi: [f64; 3]) -> bool {
    (0..3).all(|k| bounds[0][k] >= lo[k] - 1e-6 && bounds[1][k] <= hi[k] + 1e-6)
}

#[test]
fn first_hit_agrees_with_the_full_hit_list() {
    let asset = asset_from(vec![mesh_of(&block_pin_fin())]);
    let index = SpatialIndex::build(&asset, &SpatialLimits::default()).unwrap();
    let limits = SpatialLimits::default();
    let mut stack = Vec::new();
    let mut stats = RayQueryStats::default();
    let mut compared = 0;
    // Deterministic lattice of rays through the scene from outside and inside.
    for i in 0..12 {
        for j in 0..12 {
            let origin = [-3. + 26. * i as f64 / 11., -3. + 26. * j as f64 / 11., 25.];
            let d = [0.1 * (i as f64 - 6.) / 6., 0.07 * (j as f64 - 6.) / 6., -1.];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            let d = [d[0] / l, d[1] / l, d[2] / l];
            let all = index.ray_hits(origin, d, 0., 60., 64, &limits);
            let first = index.first_hit(origin, d, 0., 60., 100_000, &mut stack, &mut stats);
            match (all, first) {
                (Ok(hits), FirstHit::Hit(h)) => {
                    assert!(!hits.is_empty());
                    assert!((hits[0].distance_mm - h.distance_mm).abs() < 1e-12, "{:?} {:?}", hits[0], h);
                    compared += 1;
                }
                (Ok(hits), FirstHit::Miss) => assert!(hits.is_empty()),
                (Err(_), FirstHit::Unresolved) | (Err(_), _) | (Ok(_), FirstHit::Unresolved) => {}
            }
        }
    }
    assert!(compared > 60, "only {compared} rays compared");
    // Planted negative: a ray shorter than the distance to the block must miss.
    let miss = index.first_hit([10., 10., 25.], [0., 0., -1.], 0., 5., 1000, &mut stack, &mut stats);
    assert_eq!(miss, FirstHit::Miss);
}

#[test]
fn pin_ranks_first_and_fin_second_on_the_analytic_block() {
    let asset = asset_from(vec![mesh_of(&block_pin_fin())]);
    let (_, analysis) = analyse(&asset);
    let c = &analysis.candidates;
    assert!(
        c.len() >= 2,
        "{:?}",
        analysis.levels.iter().map(|l| (l.threshold_mm, l.regions.iter().map(|r| (r.kind.clone(), r.metrics.bounds_mm, r.metrics.p10_thickness_mm, r.metrics.slenderness, r.metrics.length_mm)).collect::<Vec<_>>())).collect::<Vec<_>>()
    );
    let pin = &c[0].metrics;
    assert!(
        inside(pin.bounds_mm, [4.5, 4.5, 9.9], [5.5, 5.5, 18.1]),
        "rank 1 is not the pin: {:?} {:?}",
        c[0].key,
        pin.bounds_mm
    );
    assert!((pin.median_thickness_mm - 0.8).abs() < 0.12, "pin median {}", pin.median_thickness_mm);
    assert!((pin.length_mm - 8.0).abs() < 0.8, "pin length {}", pin.length_mm);
    assert_eq!(c[0].kind, RegionKind::Protrusion);
    assert!(c[0].reasons.contains(&"below_min_wall"));
    // Both sides of a protrusion are present: its mean normal nearly cancels.
    assert!(pin.normal_balance < 0.2 && c[1].metrics.normal_balance < 0.2);
    let fin = &c[1].metrics;
    assert!(
        inside(fin.bounds_mm, [13.2, 4.9, 9.9], [14.8, 15.1, 16.1]),
        "rank 2 is not the fin: {:?} {:?}",
        c[1].key,
        fin.bounds_mm
    );
    assert!((fin.median_thickness_mm - 1.5).abs() < 0.2, "fin median {}", fin.median_thickness_mm);
    assert!(c[0].risk > c[1].risk);
    // No other candidate reaches into the block body.
    for other in c {
        assert!(other.metrics.bounds_mm[1][2] > 9.9, "candidate below the block top: {:?}", other.metrics.bounds_mm);
    }
}

#[test]
fn thick_cube_and_sphere_yield_no_candidates() {
    for (name, mesh) in [
        ("coarse cube", mesh_of(&Manifold::cube(Vec3::new(20., 20., 20.), false))),
        ("fine cube", grid_box(20., 24)),
        ("sphere", mesh_of(&Manifold::sphere(10., 96))),
    ] {
        let asset = asset_from(vec![mesh]);
        let (_, analysis) = analyse(&asset);
        assert!(
            analysis.candidates.is_empty(),
            "{name}: {:?}",
            analysis.candidates.iter().map(|c| (&c.key, c.risk, c.metrics.bounds_mm)).collect::<Vec<_>>()
        );
    }
}

#[test]
fn thin_sheet_is_a_candidate_but_thick_slab_is_not() {
    // Planted pair: the same 12 x 12 footprint at 0.9 mm and at 12 mm thickness on a base.
    let base = Manifold::cube(Vec3::new(30., 30., 8.), false);
    let sheet = Manifold::cube(Vec3::new(0.9, 12., 12.5), false).translate(Vec3::new(5., 9., 7.5));
    let slab = Manifold::cube(Vec3::new(12., 12., 12.5), false).translate(Vec3::new(15., 9., 7.5));
    let asset = asset_from(vec![mesh_of(&base.union(&sheet).union(&slab))]);
    let (_, analysis) = analyse(&asset);
    assert!(analysis.candidates.iter().any(|c| inside(c.metrics.bounds_mm, [4.9, 8.9, 7.9], [6.0, 21.1, 20.1])));
    assert!(
        !analysis
            .candidates
            .iter()
            .any(|c| c.metrics.bounds_mm[0][0] > 14.9 && c.metrics.faces > 20),
        "the thick slab produced a candidate"
    );
}

#[test]
fn one_sided_thin_roof_is_a_thin_wall_area_not_a_protrusion() {
    // A 30 x 30 x 10 block hollowed from below leaves a 1.0 mm roof over 20 x 20 mm: each side
    // of the roof is one-sided (its opposite side is a separate region), so it is reported as a
    // thin wall area below min wall, never as a slender protrusion.
    let block = Manifold::cube(Vec3::new(30., 30., 10.), false);
    let pocket = Manifold::cube(Vec3::new(20., 20., 10.), false).translate(Vec3::new(5., 5., -1.));
    let asset = asset_from(vec![mesh_of(&block.difference(&pocket))]);
    let (_, analysis) = analyse(&asset);
    let roof: Vec<_> = analysis
        .candidates
        .iter()
        .filter(|c| c.metrics.p10_thickness_mm < 1.2)
        .collect();
    assert!(!roof.is_empty(), "the 1 mm roof was not reported");
    for c in &roof {
        assert_eq!(c.kind, RegionKind::ThinArea, "{} {:?}", c.key, c.metrics.bounds_mm);
        assert!(c.reasons.contains(&"thin_wall_area") && c.reasons.contains(&"below_min_wall"));
        assert!(c.metrics.normal_balance > 0.9, "{}", c.metrics.normal_balance);
        assert!((c.metrics.median_thickness_mm - 1.0).abs() < 0.1);
    }
    assert!(!analysis.candidates.iter().any(|c| c.kind == RegionKind::Protrusion));
}

#[test]
fn tiny_ornament_is_reported_not_dropped() {
    // A 0.5 x 0.5 x 1.5 mm spike on a 20 x 20 x 10 block: a handful of faces.
    let block = Manifold::cube(Vec3::new(20., 20., 10.), false);
    let spike = Manifold::cube(Vec3::new(0.5, 0.5, 2.0), false).translate(Vec3::new(9.75, 9.75, 9.5));
    let asset = asset_from(vec![mesh_of(&block.union(&spike))]);
    let (_, analysis) = analyse(&asset);
    let found = analysis
        .candidates
        .iter()
        .find(|c| inside(c.metrics.bounds_mm, [9.7, 9.7, 9.9], [10.3, 10.3, 11.6]))
        .unwrap_or_else(|| panic!("ornament missing: {:?}", analysis.candidates.iter().map(|c| c.metrics.bounds_mm).collect::<Vec<_>>()));
    assert!(found.metrics.faces < 40, "ornament faces {}", found.metrics.faces);
    assert!(found.metrics.area_mm2 < 5.);
    assert!(found.reasons.contains(&"below_min_wall"));
}

#[test]
fn ray_budget_samples_deterministically_and_says_so() {
    let asset = asset_from(vec![grid_box(10., 16)]);
    let mut profile = FragileProfile::default_profile();
    profile.wall.max_rays = 7 * 100;
    let index = SpatialIndex::build(&asset, &SpatialLimits::default()).unwrap();
    let graph = MeshGraph::build(&asset, 1_000_000).unwrap();
    let a = wallmap::compute(&graph, &index, &profile.wall, None).unwrap();
    let b = wallmap::compute(&graph, &index, &profile.wall, None).unwrap();
    assert_eq!(a.coverage.sampled_faces, 100);
    assert!(!a.coverage.complete);
    assert_eq!(a.coverage.not_sampled_faces, graph.face_count() as u64 - 100);
    assert!(a.coverage.interpolated_faces >= a.coverage.not_sampled_faces);
    assert!(a.coverage.rays.cast <= 700);
    let bits = |m: &wallmap::WallMap| m.thickness.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&a), bits(&b));
    // A 10 mm cube measures ~10 mm wherever it was probed, including faces 0.2 mm from its
    // convex edges and corners: exits through a side face are oblique and give no length.
    let mut checked = 0;
    for f in 0..graph.face_count() {
        if a.status[f] == wallmap::FaceStatus::Measured {
            assert!((a.thickness[f] - 10.).abs() < 0.5, "face {f}: {} at {:?}", a.thickness[f], graph.centroids[f]);
            checked += 1;
        }
    }
    assert!(checked >= 40, "{checked}");
    assert_eq!(a.coverage.measured_faces + a.coverage.unresolved_faces + a.coverage.at_least_probe_faces, 100);
}

// ------------------------------------------------------------------ compiled CLI

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fm-fragile-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(fs::canonicalize(&p).unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, v: &Value) -> String {
        fs::write(self.0.join(name), serde_json::to_vec_pretty(v).unwrap()).unwrap();
        self.path(name).to_string_lossy().into_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn run(args: &[&str]) -> (i32, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{e}: stdout={} stderr={stderr}", String::from_utf8_lossy(&out.stdout))
    });
    assert_eq!(body["schema"], "3dp/1", "{body}");
    assert!(body.get("errors").is_none());
    let code = out.status.code().unwrap();
    if code != 0 {
        assert!(body["error"].is_object(), "{body}");
        assert!(body["recovery"].as_array().is_some_and(|r| !r.is_empty()), "{body}");
    }
    (code, body)
}

fn write_stl(path: &Path, positions: &[[f64; 3]], triangles: &[[u32; 3]]) {
    let mut bytes = vec![0u8; 80];
    bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
    for t in triangles {
        bytes.extend_from_slice(&[0u8; 12]);
        for &i in t {
            for k in 0..3 {
                bytes.extend_from_slice(&(positions[i as usize][k] as f32).to_le_bytes());
            }
        }
        bytes.extend_from_slice(&[0u8; 2]);
    }
    fs::write(path, bytes).unwrap();
}

fn binding(status: &Value) -> Value {
    let d = &status["document"];
    json!({"document_id":d["document_id"],"revision":d["revision"],"revision_sha256":d["revision_sha256"]})
}

#[test]
fn cli_publishes_nameable_candidates_and_refuses_stale_revisions() {
    let s = Scratch::new();
    let (positions, triangles) = mesh_of(&block_pin_fin());
    write_stl(&s.path("part.stl"), &positions, &triangles);
    let doc = s.path("doc");
    let doc_str = doc.to_string_lossy().into_owned();
    let (code, _) = run(&["model", "import", "--source", s.path("part.stl").to_str().unwrap(), "--stl-unit-mm", "1", "--document", &doc_str]);
    assert_eq!(code, 0);
    let out_dir = s.path("fragile-1");
    let (code, body) = run(&[
        "model", "fragile", "--document", &doc_str, "--revision", "r0001",
        "--output", out_dir.to_str().unwrap(), "--limit", "2",
    ]);
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["command"], "model fragile");
    let items = body["candidates"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["rank"], 1);
    let pin_bounds = &items[0]["metrics"]["bounds_mm"];
    assert!(pin_bounds[0][0].as_f64().unwrap() > 4.5 && pin_bounds[1][0].as_f64().unwrap() < 5.5, "{pin_bounds}");
    let total = body["candidates"]["total"].as_u64().unwrap();
    assert_eq!(body["candidates"]["next_offset"], if total > 2 { json!(2) } else { Value::Null });
    assert!(body["coverage"]["wall"]["complete"].as_bool().unwrap());
    assert!(body["thin_regions"]["count"].as_u64().unwrap() >= 1);
    // Output files exist and the map has one f32 per face.
    let faces = body["coverage"]["graph"]["faces"].as_u64().unwrap();
    assert_eq!(fs::metadata(out_dir.join("thickness-map.f32le")).unwrap().len(), faces * 4);
    let report: Value = serde_json::from_slice(&fs::read(out_dir.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["candidates"].as_array().unwrap().len() as u64, total);
    // The selection is a normal stored selection on r0001: page it.
    let sel = items[0]["selection"].clone();
    let sel_id = sel["id"].as_str().unwrap().to_owned();
    let (code, page) = run(&["model", "select", "--document", &doc_str, "--selection", &sel_id, "--limit", "4"]);
    assert_eq!(code, 0, "{page}");
    assert_eq!(page["page"]["total"], items[0]["metrics"]["faces"]);
    // Highlights: rendered when the renderer works, otherwise explicitly unavailable.
    let hl = &body["highlights"]["status"];
    assert!(hl == "rendered" || hl == "unavailable", "{hl}");
    if hl == "rendered" {
        let p = items[0]["highlight"]["path"].as_str().unwrap();
        assert!(fs::read(p).unwrap().starts_with(b"\x89PNG"));
        assert!(items[0]["highlight"]["pixels"]["selected_visible"].as_u64().unwrap() > 0, "{}", items[0]["highlight"]);
    }
    // Name the pin through the ordinary feature flow.
    let (_, status) = run(&["model", "status", "--document", &doc_str]);
    let feature = s.write("feature.json", &json!({"schema":"3dp/model-feature-request/1",
        "expected_parent":binding(&status),
        "declaration":{"name":"pin","selections":[sel_id],"protect":true,"kind":"fragile"}}));
    let (code, named) = run(&["model", "feature", "--document", &doc_str, "--request", &feature]);
    assert_eq!(code, 0, "{named}");
    let (_, status2) = run(&["model", "status", "--document", &doc_str]);
    assert_eq!(status2["document"]["revision"], "r0002");
    // Planted negative: the old revision is now stale.
    let (code, stale) = run(&["model", "fragile", "--document", &doc_str, "--revision", "r0001", "--no-images"]);
    assert_eq!(code, 5, "{stale}");
    assert_eq!(stale["error"]["code"], "model_revision_stale");
    // Planted negative: an existing output directory is never overwritten.
    let (code, exists) = run(&["model", "fragile", "--document", &doc_str, "--revision", "r0002", "--output", out_dir.to_str().unwrap()]);
    assert_eq!(code, 5, "{exists}");
    assert_eq!(exists["error"]["code"], "fragile_output_exists");
    // Head revision works without output; invalid limit is exit 2.
    let (code, again) = run(&["model", "fragile", "--document", &doc_str, "--revision", "r0002", "--limit", "1"]);
    assert_eq!(code, 0, "{again}");
    assert_eq!(again["candidates"]["items"][0]["key"], items[0]["key"]);
    assert_eq!(again["highlights"]["status"], "skipped");
    let (code, _) = run(&["model", "fragile", "--document", &doc_str, "--revision", "r0002", "--limit", "0"]);
    assert_eq!(code, 2);
}
