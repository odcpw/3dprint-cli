//! Incremental, portable project comparison page: references, design and physical simulation.

use crate::evidence::{Artifact, artifact};
use crate::repository;
use crate::viewer;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug)]
pub struct ProjectViewFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> ProjectViewFailure {
    ProjectViewFailure {
        code,
        message: message.into(),
        exit_code,
    }
}

#[derive(Default)]
pub struct Options {
    pub project: PathBuf,
    pub concepts: Vec<PathBuf>,
    pub design: Option<PathBuf>,
    pub simulation: Option<PathBuf>,
    pub renders: Vec<PathBuf>,
    pub force: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Sources {
    schema: String,
    concepts: Vec<PathBuf>,
    design: PathBuf,
    simulation: Option<PathBuf>,
    renders: Vec<PathBuf>,
    #[serde(default)]
    design_sha256: Option<String>,
    #[serde(default)]
    simulation_sha256: Option<String>,
    #[serde(default)]
    simulation_design_sha256: Option<String>,
}

fn read_sources(path: &Path) -> Result<Sources, ProjectViewFailure> {
    let raw = fs::read(path)
        .map_err(|error| fail("missing_input", format!("{}: {error}", path.display()), 2))?;
    let value: Sources = serde_json::from_slice(&raw)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    if value.schema != "3dp/project-view-sources/1" {
        return Err(fail(
            "invalid_input",
            "Unrecognized project-view sources file.",
            2,
        ));
    }
    Ok(value)
}

fn references(project: &Path) -> Vec<PathBuf> {
    for directory in [project.join("inputs"), project.join("refs")] {
        if let Ok(entries) = fs::read_dir(directory) {
            let mut found = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| image_extension(path).is_some())
                .collect::<Vec<_>>();
            found.sort();
            if !found.is_empty() {
                return found.into_iter().take(8).collect();
            }
        }
    }
    Vec::new()
}

fn image_extension(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpg"),
        "webp" => Some("webp"),
        _ => None,
    }
}

fn check_print_mesh(path: &Path) -> Result<(), ProjectViewFailure> {
    let mut file = File::open(path).map_err(|error| fail("missing_input", error.to_string(), 2))?;
    let mut prefix = [0_u8; 12];
    file.read_exact(&mut prefix)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    let size = u32::from_le_bytes(prefix[8..12].try_into().unwrap()) as usize;
    if &prefix[..8] != b"3DPMESH1" || size > 1024 * 1024 {
        return Err(fail(
            "invalid_input",
            format!("Invalid print mesh: {}", path.display()),
            2,
        ));
    }
    let mut body = vec![0_u8; size];
    file.read_exact(&mut body)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    let header: Value = serde_json::from_slice(&body)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    let vertices = header["vertices"].as_u64().unwrap_or(0);
    let triangles = header["triangles"].as_u64().unwrap_or(0);
    if header["schema"] != "3dp/print-mesh/1"
        || !(1..=12_000_000).contains(&vertices)
        || !(1..=24_000_000).contains(&triangles)
    {
        return Err(fail(
            "viewer_budget",
            "Print mesh exceeds the browser geometry budget or has an invalid header.",
            2,
        ));
    }
    let attributes = header["attributes"]
        .as_array()
        .ok_or_else(|| fail("invalid_input", "Print mesh is missing its attributes.", 2))?;
    let fields = attributes
        .iter()
        .map(|field| field["size"].as_u64().unwrap_or(0))
        .sum::<u64>();
    if fields == 0 || fields > 64 {
        return Err(fail(
            "invalid_input",
            "Print mesh has an invalid attribute layout.",
            2,
        ));
    }
    let expected = 12 + size as u64 + vertices * (12 + fields * 4) + triangles * 12;
    if path
        .metadata()
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?
        .len()
        != expected
    {
        return Err(fail(
            "invalid_input",
            "Print mesh length differs from its header.",
            2,
        ));
    }
    Ok(())
}

fn read_simulation(
    directory: &Path,
) -> Result<(Artifact, Value, Vec<PathBuf>), ProjectViewFailure> {
    let report_path = directory.join("simulation.json");
    if report_path
        .metadata()
        .map_err(|error| fail("missing_input", error.to_string(), 2))?
        .len()
        > 16 * 1024 * 1024
    {
        return Err(fail(
            "invalid_input",
            "Simulation report exceeds 16 MiB.",
            2,
        ));
    }
    let report_artifact =
        artifact(&report_path).map_err(|error| fail("missing_input", error.to_string(), 2))?;
    let report: Value = serde_json::from_slice(
        &fs::read(&report_path).map_err(|error| fail("invalid_input", error.to_string(), 2))?,
    )
    .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    if report["schema"] != "3dp/simulation/1" {
        return Err(fail("invalid_input", "Expected 3dp/simulation/1.", 2));
    }
    let mut meshes = Vec::new();
    for (key, name) in [("kept", "print.mesh"), ("removed", "print-removed.mesh")] {
        if !report["meshes"][key].is_null() {
            let path = directory.join(name);
            let found =
                artifact(&path).map_err(|error| fail("missing_input", error.to_string(), 2))?;
            if report["meshes"][key]["sha256"].as_str() != Some(&found.sha256) {
                return Err(fail(
                    "artifact_changed",
                    format!("Simulation mesh changed: {}", path.display()),
                    5,
                ));
            }
            check_print_mesh(&path)?;
            meshes.push(path);
        }
    }
    if meshes
        .first()
        .is_none_or(|path| path.file_name().is_none_or(|name| name != "print.mesh"))
    {
        return Err(fail(
            "missing_input",
            "Simulation has no kept print mesh; rerun without --no-mesh or choose a detail region.",
            2,
        ));
    }
    Ok((report_artifact, report, meshes))
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn publish(path: &Path, bytes: &[u8], force: bool) -> Result<(), ProjectViewFailure> {
    if path.exists() && !force {
        return Err(fail(
            "output_exists",
            format!(
                "{} exists; pass --force to refresh this page.",
                path.display()
            ),
            5,
        ));
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file =
        File::create(&temp).map_err(|error| fail("output_unavailable", error.to_string(), 3))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|error| fail("output_unavailable", error.to_string(), 3))?;
    fs::rename(&temp, path).map_err(|error| fail("output_unavailable", error.to_string(), 3))
}

pub fn build(options: &Options) -> Result<Value, ProjectViewFailure> {
    let start = Instant::now();
    let project = options.project.canonicalize().map_err(|error| {
        fail(
            "missing_input",
            format!("{}: {error}", options.project.display()),
            2,
        )
    })?;
    if !project.is_dir() {
        return Err(fail("invalid_input", "Project must be a directory.", 2));
    }
    let review = project.join("review");
    let page = review.join("index.html");
    if page.exists() && !options.force {
        return Err(fail(
            "output_exists",
            format!("{} exists; pass --force to refresh it.", page.display()),
            5,
        ));
    }
    let sources_path = review.join("sources.json");
    let saved = if sources_path.is_file() {
        Some(read_sources(&sources_path)?)
    } else {
        None
    };
    let concepts = if !options.concepts.is_empty() {
        options.concepts.clone()
    } else if let Some(saved) = &saved {
        saved.concepts.clone()
    } else {
        references(&project)
    };
    let concepts = concepts
        .into_iter()
        .map(|path| {
            path.canonicalize()
                .map_err(|error| fail("missing_input", format!("{}: {error}", path.display()), 2))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let design = options
        .design
        .clone()
        .or_else(|| saved.as_ref().map(|value| value.design.clone()))
        .ok_or_else(|| {
            fail(
                "missing_input",
                "Give --design MODEL.glb|stl once; later builds reuse it.",
                2,
            )
        })?;
    let design = design
        .canonicalize()
        .map_err(|error| fail("missing_input", format!("{}: {error}", design.display()), 2))?;
    let simulation = options
        .simulation
        .clone()
        .or_else(|| saved.as_ref().and_then(|value| value.simulation.clone()))
        .map(|path| {
            path.canonicalize()
                .map_err(|error| fail("missing_input", format!("{}: {error}", path.display()), 2))
        })
        .transpose()?;
    let mut renders = if !options.renders.is_empty() {
        options.renders.clone()
    } else {
        saved
            .as_ref()
            .map_or_else(Vec::new, |value| value.renders.clone())
    };
    if renders.is_empty()
        && let Some(directory) = &simulation
    {
        for state in ["kept", "removed", ""] {
            for name in ["iso-design.png", "iso-printed.png"] {
                let path = directory.join("photo").join(state).join(name);
                if path.is_file() {
                    renders.push(path);
                }
            }
        }
    }
    let renders = renders
        .into_iter()
        .map(|path| {
            path.canonicalize()
                .map_err(|error| fail("missing_input", format!("{}: {error}", path.display()), 2))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if concepts.is_empty() || concepts.len() > 8 || renders.len() > 8 {
        return Err(fail(
            "invalid_input",
            "Provide 1–8 concept images and at most 8 render images.",
            2,
        ));
    }
    if !matches!(
        design
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("glb" | "stl")
    ) {
        return Err(fail("invalid_input", "Design must be GLB or STL.", 2));
    }
    for path in concepts.iter().chain(&renders) {
        if image_extension(path).is_none() {
            return Err(fail(
                "invalid_input",
                format!("Expected PNG, JPEG or WebP: {}", path.display()),
                2,
            ));
        }
    }
    if design
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("glb"))
    {
        viewer::glb_embedded(&design)
            .map_err(|error| fail(error.code, error.message, error.exit_code))?;
    }
    let (simulation_artifact, simulation_report, meshes) = if let Some(path) = &simulation {
        let (source, report, files) = read_simulation(path)?;
        (Some(source), Some(report), files)
    } else {
        (None, None, Vec::new())
    };
    let root =
        repository::root().map_err(|error| fail(error.code, error.message, error.exit_code))?;
    let bundle = root.join("viewer/project-viewer.js");
    if !bundle.is_file() {
        return Err(fail(
            "environment_unavailable",
            "Build viewer/: npm ci && npm run build.",
            3,
        ));
    }
    let mut paths = concepts
        .iter()
        .chain(std::iter::once(&design))
        .chain(meshes.iter())
        .chain(renders.iter())
        .cloned()
        .collect::<Vec<_>>();
    paths.push(bundle.clone());
    let verified = std::thread::scope(|scope| {
        paths
            .iter()
            .map(|path| scope.spawn(move || artifact(path)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut total = 0_u64;
    let mut assets = BTreeMap::new();
    for (path, result) in paths.iter().zip(verified) {
        let record = result.map_err(|error| fail("missing_input", error.to_string(), 2))?;
        total += path
            .metadata()
            .map_err(|error| fail("missing_input", error.to_string(), 2))?
            .len();
        assets.insert(path.clone(), record);
    }
    if total > 600 * 1024 * 1024 {
        return Err(fail(
            "viewer_budget",
            "Inputs exceed 600 MiB; simulate a detail region.",
            2,
        ));
    }
    if !options.force && sources_path.exists() {
        return Err(fail(
            "output_exists",
            "Existing review sources require --force.",
            5,
        ));
    }
    let assets_dir = review.join("assets");
    fs::create_dir_all(&assets_dir)
        .map_err(|error| fail("output_unavailable", error.to_string(), 3))?;
    let mut seen = BTreeSet::new();
    let distinct = assets
        .iter()
        .filter(|(path, record)| {
            if **path == bundle {
                return false;
            }
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("bin")
                .to_ascii_lowercase();
            seen.insert(format!("{}.{}", record.sha256, extension))
        })
        .collect::<Vec<_>>();
    let staged = std::thread::scope(|scope| {
        distinct
            .iter()
            .map(|(source, record)| {
                let source = (*source).clone();
                let record = (*record).clone();
                let destination = assets_dir.join(format!(
                    "{}.{}",
                    record.sha256,
                    source
                        .extension()
                        .and_then(|value| value.to_str())
                        .unwrap_or("bin")
                        .to_ascii_lowercase()
                ));
                scope.spawn(
                    move || -> Result<(PathBuf, String, bool), ProjectViewFailure> {
                        let reused = destination.is_file()
                            && artifact(&destination)
                                .is_ok_and(|existing| existing.sha256 == record.sha256);
                        if destination.exists() && !reused {
                            return Err(fail(
                                "artifact_changed",
                                format!("Cached asset changed: {}", destination.display()),
                                5,
                            ));
                        }
                        if !reused {
                            let temp =
                                destination.with_extension(format!("tmp-{}", std::process::id()));
                            fs::copy(&source, &temp).map_err(|error| {
                                fail("output_unavailable", error.to_string(), 3)
                            })?;
                            let copied = artifact(&temp).map_err(|error| {
                                fail("output_unavailable", error.to_string(), 3)
                            })?;
                            if copied.sha256 != record.sha256 {
                                return Err(fail(
                                    "artifact_changed",
                                    format!("Changed while copying: {}", source.display()),
                                    5,
                                ));
                            }
                            fs::rename(&temp, &destination).map_err(|error| {
                                fail("output_unavailable", error.to_string(), 3)
                            })?;
                        }
                        Ok((
                            source,
                            format!(
                                "assets/{}",
                                destination.file_name().unwrap().to_string_lossy()
                            ),
                            reused,
                        ))
                    },
                )
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut urls = BTreeMap::new();
    let mut reused = 0;
    let mut copied = 0;
    for result in staged {
        let (source, url, was_reused) = result?;
        urls.insert(source, url);
        if was_reused {
            reused += 1;
        } else {
            copied += 1;
        }
    }
    for (path, record) in &assets {
        if *path == bundle {
            continue;
        }
        urls.entry(path.clone()).or_insert_with(|| {
            format!(
                "assets/{}.{}",
                record.sha256,
                path.extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or("bin")
                    .to_ascii_lowercase()
            )
        });
    }
    let previous_pair = saved.as_ref().filter(|previous| {
        simulation_artifact.is_some()
            && previous.simulation_sha256.as_ref()
                == simulation_artifact.as_ref().map(|item| &item.sha256)
    });
    let simulation_design_sha256 = simulation_artifact.as_ref().map(|_| {
        previous_pair
            .and_then(|previous| {
                previous
                    .simulation_design_sha256
                    .as_ref()
                    .or(previous.design_sha256.as_ref())
            })
            .cloned()
            .unwrap_or_else(|| assets[&design].sha256.clone())
    });
    let simulation_stale = simulation_design_sha256
        .as_ref()
        .is_some_and(|sha| sha != &assets[&design].sha256);
    let sliced_model_sha256 = simulation_report
        .as_ref()
        .and_then(|report| report["slice_source"]["model"]["sha256"].as_str());
    let design_source_status = if simulation_report.is_none() {
        "no_simulation"
    } else if sliced_model_sha256 == Some(assets[&design].sha256.as_str()) {
        "exact_source"
    } else if sliced_model_sha256.is_some() {
        "different_asset"
    } else {
        "unverified"
    };
    let ref_items = concepts
        .iter()
        .map(|path| {
            json!({"name":path.file_stem().unwrap_or_default().to_string_lossy(),
        "url":urls[path],"sha256":assets[path].sha256})
        })
        .collect::<Vec<_>>();
    let render_items = renders
        .iter()
        .map(|path| {
            json!({"name":path.file_stem().unwrap_or_default().to_string_lossy(),
        "url":urls[path],"sha256":assets[path].sha256})
        })
        .collect::<Vec<_>>();
    let simulation_data = simulation_report.as_ref().map(|report| {
        json!({
            "kept":urls[&meshes[0]],
            "removed":meshes.get(1).map(|path| &urls[path]),
            "gcode_sha256":report["gcode"]["sha256"],
            "calibrated":report["model"]["calibrated"],
            "model":report["model"]["name"],
            "verdict":report["summary"]["verdict"],
            "support_contacts":report["support_contacts"].as_array().map_or(0, Vec::len),
            "stale_for_design":simulation_stale,
            "design_source_status":design_source_status,
            "sliced_model_sha256":sliced_model_sha256,
            "report_sha256":simulation_artifact.as_ref().map(|item| &item.sha256)
        })
    });
    let data = json!({"schema":"3dp/project-view/1","concepts":ref_items,
        "design":{"url":urls[&design],"format":design.extension().unwrap().to_string_lossy().to_ascii_lowercase(),
            "sha256":assets[&design].sha256},"simulation":simulation_data,"renders":render_items});
    let title = html_escape(
        project
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .as_ref(),
    );
    let mut payload = serde_json::to_string(&data)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    payload = payload.replace('<', "\\u003c");
    let script = fs::read_to_string(&bundle)
        .map_err(|error| fail("environment_unavailable", error.to_string(), 3))?;
    let css = fs::read_to_string(root.join("viewer/project.css"))
        .map_err(|error| fail("environment_unavailable", error.to_string(), 3))?;
    let page_html = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title} · print review</title><link rel=\"icon\" href=\"data:,\"><style>{}</style><header><p class=\"eyebrow\">3dp / project review</p><h1>{title}</h1><p>Concept · design render · simulated print. Drag to orbit, scroll or pinch to zoom. Link cameras when the models match.</p><div class=\"actions\"><label><input id=\"sync\" type=\"checkbox\" checked> Linked cameras</label><button id=\"reset\">Frame both</button><button id=\"details\">Details</button></div></header><main><section class=\"panel concept\"><div class=\"panel-head\"><strong>01 / Concept art</strong><select id=\"concept-select\" aria-label=\"Concept view\"></select></div><div class=\"image-stage\"><img id=\"concept-image\" alt=\"Selected concept art\"></div><p class=\"caption\" id=\"concept-note\"></p></section><section class=\"panel\"><div class=\"panel-head\"><strong>02 / Design render</strong><span>Interactive 3D</span></div><div class=\"stage\"><canvas id=\"design-canvas\" aria-label=\"Rotatable design model\"></canvas></div><p class=\"caption\" id=\"design-note\">Loading design…</p><div id=\"renders\" class=\"render-strip\"></div></section><section class=\"panel\"><div class=\"panel-head\"><strong>03 / Physical simulation</strong><select id=\"support-state\" aria-label=\"Support state\"><option value=\"kept\">With supports</option><option value=\"removed\">After removal</option></select></div><div class=\"stage\"><canvas id=\"simulation-canvas\" aria-label=\"Rotatable simulated print\"></canvas></div><div class=\"sim-actions\"><label><input id=\"show-supports\" type=\"checkbox\" checked> Show supports</label><label><input id=\"risk-colour\" type=\"checkbox\"> Risk colours</label></div><p class=\"caption\" id=\"simulation-note\">Loading simulation…</p></section></main><footer>Physical simulation is a prediction, not a photograph or print acceptance. Inspect support contact and surface finish on the real part.</footer><script id=\"project-data\" type=\"application/json\">{payload}</script><script>{script}</script></html>",
        css
    );
    publish(&page, page_html.as_bytes(), options.force)?;
    let sources = Sources {
        schema: "3dp/project-view-sources/1".to_owned(),
        concepts,
        design_sha256: Some(assets[&design].sha256.clone()),
        simulation_sha256: simulation_artifact.as_ref().map(|item| item.sha256.clone()),
        simulation_design_sha256,
        design,
        simulation,
        renders,
    };
    let saved = serde_json::to_vec_pretty(&sources)
        .map_err(|error| fail("invalid_input", error.to_string(), 2))?;
    publish(&sources_path, &saved, options.force)?;
    Ok(
        json!({"page":artifact(&page).map_err(|error| fail("output_unavailable", error.to_string(), 3))?,
        "sources":artifact(&sources_path).map_err(|error| fail("output_unavailable", error.to_string(), 3))?,
        "assets_copied":copied,"assets_reused":reused,"build_ms":start.elapsed().as_millis(),
        "concepts":data["concepts"].as_array().map_or(0, Vec::len),
        "renders":data["renders"].as_array().map_or(0, Vec::len),
        "simulation":simulation_artifact,
        "simulation_stale_for_design":simulation_stale,
        "design_source_status":design_source_status,
        "scope":"Interactive comparison of saved inputs. Simulation state and calibration are shown; no print acceptance is inferred."}),
    )
}
