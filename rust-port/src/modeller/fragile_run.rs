//! `model fragile`: dense thickness map, fragile-feature candidates, and publication of each
//! returned candidate as an ordinary revision-bound FM02 selection (with a highlighted bound
//! close-up when the renderer is available), ready for `model feature`.
use super::measure::fragile::{self, Candidate, FragileProfile};
use super::measure::wallmap::{self, FaceStatus, MeshGraph, WallMap};
use super::mesh::{ImportLimits, ModelError, ModelResult};
use super::observation::{self, HighlightLimits, ModelBinding, ObservationLimits, PresentedImage};
use super::requests::{self, CameraRequest, ObserveRequest, ViewRequest};
use super::select::{self, FaceSet, SelectOptions};
use super::select_store::{self, PendingHighlight, QueryProvenance, SelectionStoreLimits};
use super::spatial::{SpatialIndex, SpatialLimits};
use super::store;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const REPORT_SCHEMA: &str = "3dp/model-fragile-report/1";
pub const MAX_PAGE: usize = 32;
const THIN_REGIONS_LISTED: usize = 16;

pub struct FragileArgs {
    pub document: PathBuf,
    pub revision: String,
    pub min_wall_mm: Option<f64>,
    pub output: Option<PathBuf>,
    pub profile: Option<PathBuf>,
    pub offset: usize,
    pub limit: usize,
    pub images: bool,
}

fn failure(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "Correct the located argument; nothing was published.".into();
    e
}

fn io_error(path: &Path, e: std::io::Error) -> ModelError {
    ModelError::new("fragile_output_io", format!("{}: {e}", path.display()), 4)
}

pub fn contract() -> Value {
    json!({"command":"model fragile --document DOC --revision rNNNN [--min-wall-mm X] [--output NEW_DIR] [--profile FILE] [--offset N] [--limit N] [--no-images]",
        "report_schema":REPORT_SCHEMA,"profile_schema":fragile::PROFILE_SCHEMA,
        "revision":"Must be the accepted head; an older or unknown revision is refused with exit 5 (candidates must be nameable on the current head).",
        "method":{"thickness_map":wallmap::METHOD,
            "regions":"Faces thinner than each ladder level form edge-connected regions; smaller thicker patches bordered by one region are its caps; other bordering patches are its roots.",
            "risk":"slenderness (graph length from the widest root / equivalent diameter of a stadium root section) x min(min_wall / p10 thickness, cap) x min(1, length / (k x min_wall))^e; emitted when risk >= min_risk or p10 < min_wall. No size filter."},
        "publication":"Each candidate on the returned page becomes a stored selection sNNNN on the bound revision with its metrics in the selection provenance; with the renderer and --output, a highlighted close-up bound to a saved observation.",
        "paging":"Deterministic rank order; --offset/--limit (1..=32) pages; next_offset is null on the last page. Each call republishes its page as new selections.",
        "output":"Optional NEW directory (refused with exit 5 if it exists): report.json (all candidates and thin regions), thickness-map.f32le, thickness-confidence.f32le, thickness-status.u8 in FaceRef order, observations/cNNN/ with one bound close-up observation per published candidate.",
        "defaults":FragileProfile::default_profile(),
        "not_claimed":"Geometric fragility is not physical strength; candidates are proposals for the agent and user, not decisions."})
}

fn load_profile(path: Option<&Path>) -> ModelResult<(FragileProfile, Value)> {
    match path {
        None => Ok((
            FragileProfile::default_profile(),
            json!({"source":"embedded","sha256":crate::evidence::digest_bytes(fragile::DEFAULT_PROFILE.as_bytes())}),
        )),
        Some(p) => {
            let meta = fs::metadata(p).map_err(|e| {
                failure("fragile_profile_missing", "profile", format!("{}: {e}", p.display()), 2)
            })?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > 256 * 1024 {
                return Err(failure(
                    "fragile_invalid_profile",
                    "profile",
                    "Profile must be a nonempty regular file of at most 256 KiB.",
                    2,
                ));
            }
            let bytes = fs::read(p).map_err(|e| io_error(p, e))?;
            let text = String::from_utf8(bytes.clone()).map_err(|_| {
                failure("fragile_invalid_profile", "profile", "Profile is not UTF-8.", 2)
            })?;
            Ok((
                FragileProfile::parse(&text)?,
                json!({"source":p,"sha256":crate::evidence::digest_bytes(&bytes)}),
            ))
        }
    }
}

fn unit(v: [f64; 3]) -> Option<[f64; 3]> {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (l > 1e-12 && l.is_finite()).then(|| [v[0] / l, v[1] / l, v[2] / l])
}

/// A close-up camera perpendicular to the candidate's root-to-tip axis, on the side facing
/// away from the model centre, fitted to the candidate bounds plus context.
/// Up to 64 evenly spread candidate faces vote for each view side: a vote counts when the face
/// faces that side and a ray from it toward the eye meets nothing (CPU BVH). The best-voted side
/// wins; ties keep the preferred side (perpendicular to the protrusion, away from the centre).
fn best_side(
    candidate: &Candidate,
    preferred: [f64; 3],
    graph: &MeshGraph,
    index: &SpatialIndex,
    diag: f64,
) -> ([f64; 3], u64, u64) {
    let mut sides = vec![preferred];
    for a in [-1., 0., 1.] {
        for b in [-1., 0., 1.] {
            for c in [-1., 0., 1.] {
                if let Some(v) = unit([a, b, c]) {
                    sides.push(v);
                }
            }
        }
    }
    let step = (candidate.faces.len() / 64).max(1);
    let samples: Vec<u32> = candidate.faces.iter().step_by(step).take(64).copied().collect();
    let mut stack = Vec::new();
    let mut stats = super::spatial::RayQueryStats::default();
    let mut best = (preferred, 0u64);
    for side in sides {
        let mut votes = 0u64;
        for &f in &samples {
            let n = graph.normals[f as usize];
            if n[0] * side[0] + n[1] * side[1] + n[2] * side[2] <= 0.05 {
                continue;
            }
            let c = graph.centroids[f as usize];
            let hit = index.first_hit(c, side, diag * 1e-6, diag * 2., 200_000, &mut stack, &mut stats);
            if hit == super::spatial::FirstHit::Miss {
                votes += 1;
            }
        }
        if votes > best.1 {
            best = (side, votes);
        }
    }
    (best.0, best.1, samples.len() as u64)
}

fn closeup(
    candidate: &Candidate,
    model_bounds: [[f64; 3]; 2],
    profile: &FragileProfile,
    graph: &MeshGraph,
    index: &SpatialIndex,
) -> (CameraRequest, Value) {
    let m = &candidate.metrics;
    let centre: [f64; 3] = std::array::from_fn(|k| 0.5 * (m.bounds_mm[0][k] + m.bounds_mm[1][k]));
    let model_centre: [f64; 3] =
        std::array::from_fn(|k| 0.5 * (model_bounds[0][k] + model_bounds[1][k]));
    let out = [
        centre[0] - model_centre[0],
        centre[1] - model_centre[1],
        centre[2] - model_centre[2],
    ];
    let axis = m
        .root_centroid_mm
        .and_then(|r| unit([m.tip_mm[0] - r[0], m.tip_mm[1] - r[1], m.tip_mm[2] - r[2]]));
    let mut side = unit(out).unwrap_or([0., -1., 0.]);
    if let Some(a) = axis {
        let d = side[0] * a[0] + side[1] * a[1] + side[2] * a[2];
        let perp = [side[0] - d * a[0], side[1] - d * a[1], side[2] - d * a[2]];
        side = unit(perp)
            .or_else(|| unit([-a[1], a[0], 0.]))
            .or_else(|| unit([0., -a[2], a[1]]))
            .unwrap_or([0., -1., 0.]);
    }
    let diag = (0..3)
        .map(|k| (model_bounds[1][k] - model_bounds[0][k]).powi(2))
        .sum::<f64>()
        .sqrt()
        .max(1.);
    let (side, votes, sampled) = best_side(candidate, side, graph, index, diag);
    let direction = [-side[0], -side[1], -side[2]];
    let up = if direction[2].abs() > 0.95 {
        [0., 1., 0.]
    } else {
        [0., 0., 1.]
    };
    let extent = (0..3)
        .map(|k| m.bounds_mm[1][k] - m.bounds_mm[0][k])
        .fold(0., f64::max);
    let margin = (profile.output.context_fraction * extent).max(profile.output.context_min_mm);
    let camera = CameraRequest::Fit {
        direction,
        up,
        width: profile.output.image_px,
        height: profile.output.image_px,
        padding_mm: 0.,
        bounds_mm: Some([
            std::array::from_fn(|k| m.bounds_mm[0][k] - margin),
            std::array::from_fn(|k| m.bounds_mm[1][k] + margin),
        ]),
        clip_planes: Vec::new(),
    };
    (
        camera,
        json!({"direction":direction,"unoccluded_samples":votes,"samples":sampled,
            "method":"CPU BVH visibility vote over up to 64 candidate faces across 27 sides"}),
    )
}

fn candidate_json(c: &Candidate, rank: usize) -> Value {
    json!({"rank":rank,"key":c.key,"kind":c.kind,"risk":c.risk,"risk_terms":c.risk_terms,"reasons":c.reasons,"nested_thin_areas":c.nested_thin_areas,
        "confidence":c.confidence,"level_mm":c.level_mm,"metrics":c.metrics})
}

fn write_file(path: &Path, bytes: &[u8]) -> ModelResult<()> {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(path, e))
}

fn write_map(output: &Path, map: &WallMap) -> ModelResult<Value> {
    let mut t = Vec::with_capacity(map.thickness.len() * 4);
    let mut c = Vec::with_capacity(map.thickness.len() * 4);
    let mut s = Vec::with_capacity(map.thickness.len());
    for i in 0..map.thickness.len() {
        t.extend_from_slice(&map.thickness[i].to_le_bytes());
        c.extend_from_slice(&map.confidence[i].to_le_bytes());
        s.push(map.status[i] as u8 | if map.interpolated[i] { 0x80 } else { 0 });
    }
    let mut out = serde_json::Map::new();
    for (name, bytes) in [
        ("thickness-map.f32le", &t),
        ("thickness-confidence.f32le", &c),
        ("thickness-status.u8", &s),
    ] {
        let path = output.join(name);
        write_file(&path, bytes)?;
        out.insert(
            name.into(),
            json!({"path":path,"sha256":crate::evidence::digest_bytes(bytes),"byte_length":bytes.len()}),
        );
    }
    out.insert("layout".into(), json!("One little-endian value per face in FaceRef order (object, then face ascending). Thickness: mm, +inf = at least wall.max_probe_mm, NaN = no value. Status low 7 bits: 0 measured, 1 at_least_probe, 2 unresolved, 3 degenerate, 4 not_sampled, 5 timed_out; bit 7 set = value interpolated from the nearest measured face."));
    Ok(Value::Object(out))
}

#[cfg(feature = "model-render")]
const RENDERER_BUILT: bool = true;
#[cfg(not(feature = "model-render"))]
const RENDERER_BUILT: bool = false;

pub fn run(args: FragileArgs) -> ModelResult<Value> {
    let start = Instant::now();
    if args.limit == 0 || args.limit > MAX_PAGE {
        return Err(failure(
            "fragile_invalid_argument",
            "limit",
            format!("--limit must lie in 1..={MAX_PAGE}"),
            2,
        ));
    }
    if let Some(v) = args.min_wall_mm {
        if !(v.is_finite() && v > 0.) {
            return Err(failure(
                "fragile_invalid_argument",
                "min_wall_mm",
                "--min-wall-mm must be finite and positive",
                2,
            ));
        }
    }
    let (profile, profile_source) = load_profile(args.profile.as_deref())?;
    let (min_wall_mm, min_wall_origin) = match args.min_wall_mm {
        Some(v) => (v, "cli --min-wall-mm (declared design assumption)"),
        None => (profile.min_wall_mm, "profile min_wall_mm (declared design assumption)"),
    };
    if min_wall_mm > profile.wall.max_probe_mm {
        return Err(failure(
            "fragile_invalid_argument",
            "min_wall_mm",
            "--min-wall-mm cannot exceed the profile's wall.max_probe_mm",
            2,
        ));
    }
    if let Some(output) = &args.output {
        match fs::symlink_metadata(output) {
            Ok(_) => {
                let mut e = failure(
                    "fragile_output_exists",
                    "output",
                    format!("{} already exists; nothing is overwritten.", output.display()),
                    5,
                );
                e.hint = "Choose a new --output directory.".into();
                return Err(e);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(output, e)),
        }
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return Err(failure(
                "fragile_output_parent_missing",
                "output",
                format!("Parent directory {} does not exist.", parent.display()),
                2,
            ));
        }
    }
    // Bind to the accepted head; a stale or unknown revision is a conflict.
    let (asset, status) = store::load_document_with_status(&args.document, None, &ImportLimits::default())?;
    let model = ModelBinding::from_status(&status)?;
    if model.revision != args.revision {
        let mut e = failure(
            "model_revision_stale",
            "revision",
            format!(
                "Requested revision {} is not the accepted head {}; candidates must be nameable on the current head.",
                args.revision, model.revision
            ),
            5,
        );
        e.hint = format!(
            "Run model status and repeat with --revision {} after reviewing the newer revision.",
            model.revision
        );
        return Err(e);
    }
    let load_ms = start.elapsed().as_secs_f64() * 1000.;
    let faces: usize = asset
        .objects
        .iter()
        .map(|o| asset.meshes.get(o.mesh).map_or(0, |m| m.triangles.len()))
        .sum();
    let levels = profile.levels(min_wall_mm).len() as u64;
    let admitted = (faces as u64).saturating_mul(MeshGraph::BYTES_PER_FACE + 64 + 12 * levels);
    if admitted > profile.limits.max_graph_bytes {
        return Err(failure(
            "fragile_budget_exceeded",
            "limits.max_graph_bytes",
            format!("Estimated working bytes {admitted} exceed the profile limit {}.", profile.limits.max_graph_bytes),
            2,
        ));
    }
    let phase = Instant::now();
    let index = SpatialIndex::build(
        &asset,
        &SpatialLimits {
            max_elapsed_ms: 120_000,
            ..SpatialLimits::default()
        },
    )?;
    let index_ms = phase.elapsed().as_secs_f64() * 1000.;
    let phase = Instant::now();
    let graph = MeshGraph::build(&asset, profile.limits.max_faces)?;
    let graph_ms = phase.elapsed().as_secs_f64() * 1000.;
    let phase = Instant::now();
    let map = wallmap::compute(&graph, &index, &profile.wall, None)?;
    let map_ms = phase.elapsed().as_secs_f64() * 1000.;
    let phase = Instant::now();
    let analysis = fragile::analyse(&graph, &map, &profile, min_wall_mm);
    let analysis_ms = phase.elapsed().as_secs_f64() * 1000.;
    let model_bounds = index.bounds().unwrap_or([[0.; 3]; 2]);
    let index_bytes = index.allocated_bytes();

    let total = analysis.candidates.len();
    let page_end = total.min(args.offset.saturating_add(args.limit));
    let page: Vec<(usize, &Candidate)> = analysis
        .candidates
        .iter()
        .enumerate()
        .skip(args.offset)
        .take(page_end.saturating_sub(args.offset))
        .map(|(i, c)| (i + 1, c))
        .collect();
    let next_offset = (page_end < total).then_some(page_end);

    let implementation_sha256 = requests::implementation_sha256()?;
    let profile_sha = profile_source["sha256"].clone();
    // Optional output directory and highlighted close-ups for the page.
    let mut output_record = Value::Null;
    let mut observations: std::collections::BTreeMap<usize, ModelResult<Value>> = Default::default();
    let mut cameras: std::collections::BTreeMap<usize, Value> = Default::default();
    let mut highlight_status = json!({"status":"skipped","reason":"no --output directory"});
    if let Some(output) = &args.output {
        fs::create_dir(output).map_err(|e| io_error(output, e))?;
        output_record = json!({"directory":output,"map":write_map(output, &map)?});
        if !args.images {
            highlight_status = json!({"status":"skipped","reason":"--no-images"});
        } else if page.is_empty() {
            highlight_status = json!({"status":"skipped","reason":"no candidates on this page"});
        } else if !RENDERER_BUILT {
            highlight_status = json!({"status":"unavailable","reason":"binary built without model-render"});
        } else {
            // One observation per candidate: a failed close-up loses only its own highlight.
            let dir = output.join("observations");
            fs::create_dir(&dir).map_err(|e| io_error(&dir, e))?;
            let (mut rendered, mut failed) = (0u64, 0u64);
            for (rank, c) in &page {
                let id = format!("c{rank:03}");
                let (camera, choice) = closeup(c, model_bounds, &profile, &graph, &index);
                cameras.insert(*rank, choice);
                let request = ObserveRequest {
                    schema: "3dp/model-observe-request/1".into(),
                    views: vec![ViewRequest {
                        id: id.clone(),
                        camera,
                        mode: Default::default(),
                    }],
                    sections: Vec::new(),
                    comparisons: Vec::new(),
                    render_limits: json!({}),
                    observation_limits: ObservationLimits::default(),
                    spatial_limits: SpatialLimits::default(),
                    max_transformed_elements: super::observe::DEFAULT_MAX_TRANSFORMED_ELEMENTS,
                };
                let request_path = dir.join(format!("{id}-request.json"));
                write_file(
                    &request_path,
                    &serde_json::to_vec_pretty(&request).map_err(|e| {
                        failure("fragile_output_io", "output", e.to_string(), 4)
                    })?,
                )?;
                let result =
                    requests::observe_typed_request(&asset, &model, request, &request_path, &dir.join(&id));
                if result.is_ok() {
                    rendered += 1;
                } else {
                    failed += 1;
                }
                observations.insert(*rank, result);
            }
            highlight_status = json!({"status":if rendered > 0 {"rendered"} else {"unavailable"},
                "observations":dir,"views_rendered":rendered,"views_failed":failed,
                "first_error":observations.values().find_map(|r| r.as_ref().err().cloned())});
        }
    }
    let phase = Instant::now();
    let mut items = Vec::with_capacity(page.len());
    for (rank, c) in &page {
        let refs: Vec<_> = c.faces.iter().map(|&g| graph.faces[g as usize]).collect();
        let set = FaceSet::from_sorted_unique(&asset, refs)?;
        let provenance = json!({"kind":"fragile_candidate","report_schema":REPORT_SCHEMA,
            "model":model,"rank":rank,"key":c.key,"level_mm":c.level_mm,"min_wall_mm":min_wall_mm,
            "min_wall_origin":min_wall_origin,"profile_sha256":profile_sha,
            "implementation_sha256":implementation_sha256,"candidate":candidate_json(c, *rank)});
        let report = select::report(&asset, &set, &provenance, &SelectOptions::default())?;
        let mut highlight = None;
        let mut picture = Value::Null;
        if let Some(Err(e)) = observations.get(rank) {
            picture = json!({"error":e});
        }
        if let Some(Ok(result)) = observations.get(rank) {
            let id = format!("c{rank:03}");
            let view_info = result["views"]
                .as_array()
                .and_then(|v| v.iter().find(|x| x["id"] == id.as_str()))
                .cloned()
                .unwrap_or(Value::Null);
            let produced = (|| -> ModelResult<PendingHighlight> {
                let presented = PresentedImage {
                    path: PathBuf::from(view_info["image"].as_str().unwrap_or_default()),
                    width: profile.output.image_px,
                    height: profile.output.image_px,
                    pixel_origin: "top_left".into(),
                    image_to_render: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                };
                let limits = HighlightLimits::default();
                let view = observation::read_bound_view(
                    Path::new(result["observation"].as_str().unwrap_or_default()),
                    result["manifest_sha256"].as_str().unwrap_or_default(),
                    &model,
                    &id,
                    &presented,
                    &ObservationLimits::default(),
                    256 * 1024 * 1024,
                    &mut |_| Ok(()),
                )?;
                let png = observation::read_original_png(&view, &presented, limits.max_png_bytes, &mut |_| Ok(()))?;
                let mut encoded =
                    observation::render_selection_highlight(&view, &set, &model, &png, &limits)?;
                encoded.metadata["observation_manifest_sha256"] = result["manifest_sha256"].clone();
                encoded.metadata["source_view"] = json!(id);
                encoded.metadata["source_observation"] = result["observation"].clone();
                Ok(PendingHighlight {
                    png: encoded.png,
                    metadata: encoded.metadata,
                })
            })();
            match produced {
                Ok(h) => {
                    let sha = crate::evidence::digest_bytes(&h.png);
                    picture = json!({"path":args.document.join("blobs").join(&sha),"sha256":sha,
                        "source_view":id,"pixels":h.metadata["pixels"],"camera_choice":cameras.get(rank)});
                    highlight = Some(h);
                }
                Err(e) => picture = json!({"error":e}),
            }
        }
        let query = QueryProvenance {
            request: provenance,
            query_sha256: report.query_sha256.clone(),
            bound_selections: Vec::new(),
        };
        let reference = select_store::save_selection(
            &args.document,
            &model,
            &set,
            query,
            &report,
            highlight,
            &SelectionStoreLimits::default(),
        )?;
        let mut item = candidate_json(c, *rank);
        item["selection"] = json!(reference);
        item["record_path"] = json!(args.document.join(format!("selections/{}.json", reference.id)));
        item["highlight"] = picture;
        items.push(item);
    }
    let publish_ms = phase.elapsed().as_secs_f64() * 1000.;

    let min_level = analysis
        .levels
        .iter()
        .find(|l| (l.threshold_mm - min_wall_mm).abs() <= 1e-9)
        .expect("min wall level is always analysed");
    let thin_all = fragile::thin_region_summaries(min_level);
    let thin_area: f64 = min_level.regions.iter().map(|r| r.metrics.thin_area_mm2).sum();
    let level_summary: Vec<Value> = analysis
        .levels
        .iter()
        .map(|l| {
            let count = |k: fragile::RegionKind| l.regions.iter().filter(|r| r.kind == k).count();
            json!({"threshold_mm":l.threshold_mm,"regions":l.regions.len(),
                "protrusions":count(fragile::RegionKind::Protrusion),"necks":count(fragile::RegionKind::Neck),
                "detached_parts":count(fragile::RegionKind::DetachedPart),"body":count(fragile::RegionKind::Body)})
        })
        .collect();
    let histogram: Vec<Value> = {
        let levels = profile.levels(min_wall_mm);
        let mut bins = vec![0f64; levels.len() + 1];
        let mut unmeasured = 0f64;
        for f in 0..graph.face_count() {
            let t = map.thickness[f];
            if t.is_nan() {
                unmeasured += graph.areas[f];
                continue;
            }
            let i = levels.iter().position(|l| f64::from(t) < *l).unwrap_or(levels.len());
            bins[i] += graph.areas[f];
        }
        let mut v: Vec<Value> = bins
            .iter()
            .enumerate()
            .map(|(i, a)| {
                json!({"below_mm":levels.get(i),"at_least_mm":if i==0 {None} else {levels.get(i-1)},"area_mm2":a})
            })
            .collect();
        v.push(json!({"no_value_area_mm2":unmeasured}));
        v
    };
    let coverage = json!({"wall":map.coverage,
        "levels":level_summary,
        "regions":{"emitted_before_dedup":analysis.emitted_before_dedup,"duplicates_merged":analysis.duplicates_merged,"thin_areas_folded":analysis.thin_areas_folded,
            "body_scale_regions_excluded":analysis.body_regions,"below_emission_regions":analysis.below_emission_regions,
            "candidates":total,"candidates_truncated":analysis.truncated},
        "not_sampled_scope":"Faces outside the ray budget or elapsed limit carry interpolated values (flagged); candidates built mostly from interpolated faces say confidence interpolated_only. Global intersections are not checked here; overlapping shells show as entered rays.",
        "graph":{"faces":graph.face_count(),"vertices":graph.vertices.len(),"edges":graph.edges.len(),
            "components":graph.component_areas.len(),"index_bytes":index_bytes,"admitted_working_bytes":admitted}});
    let first_selection = items.first().and_then(|i| i["selection"]["id"].as_str().map(str::to_owned));
    let next = match &first_selection {
        Some(id) => json!([{"argv":["3dp","model","feature","--document",args.document,"--request","feature.json"],
            "effect":"Name and protect a reviewed candidate; feature.json below uses the current head as expected_parent.",
            "feature_request":{"schema":"3dp/model-feature-request/1","expected_parent":model,
                "declaration":{"name":"AGENT_CHOSEN_NAME","selections":[id],"protect":true,"kind":"fragile"}}}]),
        None => json!([]),
    };
    let full_report = json!({"schema":REPORT_SCHEMA,"model":model,"min_wall_mm":min_wall_mm,"min_wall_origin":min_wall_origin,
        "profile":profile,"profile_source":profile_source,"implementation_sha256":implementation_sha256,
        "coverage":coverage,"thickness_histogram":histogram,
        "thin_regions":thin_all,
        "candidates":analysis.candidates.iter().enumerate().map(|(i,c)| candidate_json(c, i + 1)).collect::<Vec<_>>()});
    if let Some(output) = &args.output {
        let path = output.join("report.json");
        let bytes = serde_json::to_vec_pretty(&full_report)
            .map_err(|e| failure("fragile_output_io", "output", e.to_string(), 4))?;
        write_file(&path, &bytes)?;
        output_record["report"] = json!({"path":path,"sha256":crate::evidence::digest_bytes(&bytes)});
    }
    let listed: Vec<Value> = thin_all.iter().take(THIN_REGIONS_LISTED).cloned().collect();
    Ok(json!({"model":model,"document_path":args.document,
        "profile":{"source":profile_source,"min_wall_mm":min_wall_mm,"min_wall_origin":min_wall_origin,
            "ladder_mm":profile.levels(min_wall_mm)},
        "coverage":coverage,"thickness_histogram":histogram,
        "thin_regions":{"threshold_mm":min_wall_mm,"count":thin_all.len(),"total_area_mm2":thin_area,
            "listed":listed,"truncated":thin_all.len() > THIN_REGIONS_LISTED},
        "candidates":{"total":total,"offset":args.offset,"limit":args.limit,"next_offset":next_offset,"items":items},
        "highlights":highlight_status,"output":output_record,"next":next,
        "timings_ms":{"load":load_ms,"index":index_ms,"graph":graph_ms,"thickness_map":map_ms,"analysis":analysis_ms,
            "publish":publish_ms,"total":start.elapsed().as_secs_f64()*1000.},
        "implementation_sha256":implementation_sha256,
        "qualification":{"geometry":"unchecked","manufacturing":"unchecked"},
        "not_claimed":"Geometric fragility is not physical strength. Candidates are proposals for the agent and user to review and name, not decisions."}))
}

/// Faces with a direct measurement, for callers reusing the map.
pub fn measured(map: &WallMap, face: usize) -> bool {
    matches!(map.status[face], FaceStatus::Measured | FaceStatus::AtLeastProbe) && !map.interpolated[face]
}
