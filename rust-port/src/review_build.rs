//! Hash-bound before/after artwork review. Blender renders stay an external engine.

use crate::engine::{require_engine, run_engine};
use crate::evidence::{Artifact, artifact, digest, verify, write_json};
use crate::{comparison, jobs, machine::MachineContext, repository};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const VIEWS: [&str; 5] = ["front", "back", "left", "right", "three_quarter"];
#[derive(Debug)]
pub struct ReviewFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> ReviewFailure {
    ReviewFailure {
        code,
        message: message.into(),
        exit_code,
    }
}
fn io(error: impl std::fmt::Display) -> ReviewFailure {
    fail("os_error", error.to_string(), 2)
}
fn bound(value: &Value) -> Result<PathBuf, ReviewFailure> {
    let item: Artifact = serde_json::from_value(value.clone()).map_err(io)?;
    verify(&item).map_err(|_| {
        fail(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", item.path.display()),
            5,
        )
    })
}
fn item(path: &Path) -> Result<Value, ReviewFailure> {
    serde_json::to_value(artifact(path).map_err(io)?).map_err(io)
}
fn blender(root: &Path, args: Vec<String>) -> Result<Vec<String>, ReviewFailure> {
    let binary = MachineContext::from_process(root)
        .resolve("engines", "blender", None, false)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?
        .ok_or_else(|| fail("environment_unavailable", "Blender is unavailable.", 3))?;
    let mut command = vec![
        binary.display().to_string(),
        "--factory-startup".to_owned(),
        "-b".to_owned(),
        "-t".to_owned(),
        "4".to_owned(),
        "--python-exit-code".to_owned(),
        "1".to_owned(),
        "--python".to_owned(),
        root.join("kernel/blender/render-views.py")
            .display()
            .to_string(),
        "--".to_owned(),
    ];
    command.extend(args);
    Ok(command)
}
fn render(
    root: &Path,
    mesh: &Value,
    directory: &Path,
    name: &str,
    history: &[Value],
    colour: &str,
    cameras: Option<&Value>,
) -> Result<Value, ReviewFailure> {
    let renderer = root.join("kernel/blender/render-views.py");
    let key = json!([
        mesh["sha256"],
        colour,
        digest(&renderer).map_err(io)?,
        768,
        "smooth",
        "studio",
        true,
        "mm",
        cameras.map(|c| c["sha256"].clone()),
        Value::Null
    ]);
    for previous in history.iter().rev() {
        for cached in previous["renders"].as_array().into_iter().flatten() {
            if cached["key"] == key {
                for image in cached["images"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                {
                    bound(image)?;
                }
                bound(&cached["cameras"])?;
                bound(&cached["sidecar"])?;
                return Ok(cached.clone());
            }
        }
    }
    let out = directory.join(name);
    let mut args = vec![
        "--mesh".to_owned(),
        bound(mesh)?.display().to_string(),
        "--out-dir".to_owned(),
        out.display().to_string(),
        "--prefix".to_owned(),
        "view".to_owned(),
        "--views".to_owned(),
        VIEWS.join(","),
        "--size".to_owned(),
        "768".to_owned(),
        "--ortho".to_owned(),
        "--color".to_owned(),
        colour.to_owned(),
        "--surface-normals".to_owned(),
        "smooth".to_owned(),
        "--units".to_owned(),
        "mm".to_owned(),
        "--transparent".to_owned(),
        "--lighting".to_owned(),
        "studio".to_owned(),
    ];
    if let Some(cameras) = cameras {
        args.extend([
            "--cameras-in".to_owned(),
            bound(cameras)?.display().to_string(),
        ]);
    }
    let record = run_engine(
        &blender(root, args)?,
        directory,
        &format!("render-{name}"),
        90,
        3.0,
    )
    .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    require_engine(&record, &[0]).map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let mut images = serde_json::Map::new();
    for view in VIEWS {
        let file = match view {
            "left" => "right",
            "right" => "left",
            other => other,
        };
        images.insert(
            view.to_owned(),
            item(&out.join(format!("view-{file}.png")))?,
        );
    }
    Ok(
        json!({"key":key,"images":images,"sidecar":item(&out.join("view-views.json"))?,"cameras":item(&out.join("view-cameras.json"))?}),
    )
}
fn inputs(
    root: &Path,
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
    before: &Value,
    renders: &[Value],
) -> Result<Value, ReviewFailure> {
    let implementation = [
        "rust-port/src/review_build.rs",
        "rust-port/src/comparison.rs",
        "kernel/blender/render-views.py",
    ]
    .iter()
    .map(|name| item(&root.join(name)))
    .collect::<Result<Vec<_>, _>>()?;
    Ok(
        json!({"candidate_id":candidate["id"],"geometry":candidate["mesh"],"before":before,
       "checks":{"inspection":candidate["inspection"],"export_check":candidate["export_check"],"check_dependencies":candidate["check_dependencies"]},
       "colours":regions.map(|r|r["dependencies"].clone()),"references":spec.get("references").cloned().unwrap_or_else(||json!({})),
       "renders":renders.iter().map(|r|json!({"key":r["key"],"cameras":r["cameras"],"sidecar":r["sidecar"],"images":r["images"]})).collect::<Vec<_>>(),"implementation":implementation}),
    )
}
fn picture(value: &Value) -> Result<String, ReviewFailure> {
    let path = bound(value)?;
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "image/png",
    };
    Ok(format!(
        "data:{mime};base64,{}",
        STANDARD.encode(fs::read(path).map_err(io)?)
    ))
}
fn escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

pub fn build(
    spec: &Value,
    candidate: &Value,
    before: &Value,
    directory: &Path,
    history: &[Value],
    regions: Option<&Value>,
) -> Result<Value, ReviewFailure> {
    let root = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let initial = jobs::bind(&inputs(
        &root,
        spec,
        candidate,
        regions,
        &before["mesh"],
        &[],
    )?)
    .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let earlier = render(
        &root,
        &before["mesh"],
        directory,
        "before",
        history,
        "single",
        None,
    )?;
    let current = render(
        &root,
        &candidate["mesh"],
        directory,
        "current",
        history,
        "single",
        Some(&earlier["cameras"]),
    )?;
    let mut rendered = vec![current.clone(), earlier.clone()];
    let comparison_input = directory.join("comparison-input.json");
    write_json(&comparison_input,&json!({"schema":"3dp/comparison/1","views":VIEWS,"reference":earlier["images"],"candidate":current["images"],"reference_render":earlier["sidecar"],"candidate_render":current["sidecar"]})).map_err(io)?;
    let compare_out = directory.join("comparison");
    let comparison = comparison::report(&comparison_input, &compare_out)
        .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let mut panels = serde_json::Map::new();
    let mut add_panel = |name: &str, images: &Value| -> Result<(), ReviewFailure> {
        let mut result = serde_json::Map::new();
        for (view, image) in images.as_object().into_iter().flat_map(|m| m.iter()) {
            result.insert(view.clone(), json!(picture(image)?));
        }
        panels.insert(name.to_owned(), Value::Object(result));
        Ok(())
    };
    add_panel("Current geometry", &current["images"])?;
    add_panel("Earlier geometry", &earlier["images"])?;
    if spec["references"]
        .as_object()
        .is_some_and(|m| !m.is_empty())
    {
        add_panel("Reference", &spec["references"])?;
    }
    if let Some(regions) = regions {
        let coloured = render(
            &root,
            &regions["glb"],
            directory,
            "colours",
            history,
            "material",
            Some(&earlier["cameras"]),
        )?;
        add_panel("Colour candidate", &coloured["images"])?;
        rendered.push(coloured);
    }
    if !candidate["thin_spots"].is_null() {
        let marked = render(
            &root,
            &candidate["thin_spots"],
            directory,
            "thin-spots",
            history,
            "material",
            Some(&earlier["cameras"]),
        )?;
        add_panel("Thin-spot markers (diagnostic)", &marked["images"])?;
        rendered.push(marked);
    }
    let payload = serde_json::to_string(&panels)
        .map_err(io)?
        .replace('<', "\\u003c");
    let checks = serde_json::to_string_pretty(&candidate["summary"]).map_err(io)?;
    let page = format!(
        r#"<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>3dp model review</title><style>body{{font:16px/1.5 system-ui;max-width:1200px;margin:32px auto;padding:0 20px;background:#f4f1eb;color:#252525}}section{{display:flex;gap:16px}}figure{{margin:0;flex:1}}img{{width:100%}}select{{font:inherit;padding:8px;margin:8px}}pre{{white-space:pre-wrap}} @media(max-width:700px){{section{{display:block}}}}</style>
<h1>Model review</h1><p>Actual saved meshes. References may have different framing. Red spheres locate sampled thin spots; they are separate diagnostic geometry. No automatic likeness verdict.</p>
<p><a href="comparison/review.html">Fixed-camera overlays, differences and measurements</a></p>
<p>Candidate: {} · Comparison: {}</p><label>View <select id="view"></select></label>
<section><figure><select id="left"></select><img id="a"></figure><figure><select id="right"></select><img id="b"></figure></section>
<h2>Geometry checks</h2><pre>{}</pre><script>
const data={}, names=Object.keys(data), views=['front','back','left','right','three_quarter'];
const left=document.getElementById('left'),right=document.getElementById('right'),view=document.getElementById('view');
for(const sel of [left,right])for(const name of names){{const option=document.createElement('option');option.textContent=name;sel.append(option)}}
for(const name of views){{const option=document.createElement('option');option.textContent=name;view.append(option)}}
left.value=data.Reference?'Reference':'Earlier geometry';right.value='Current geometry';
function update(){{for(const [sel,id] of [[left,'a'],[right,'b']]){{const img=document.getElementById(id),src=data[sel.value][view.value];img.hidden=!src;if(src)img.src=src;img.alt=sel.value+' '+view.value}}}}
for(const sel of [left,right,view])sel.onchange=update;update();</script>"#,
        escaped(candidate["id"].as_str().unwrap_or("")),
        escaped(before["id"].as_str().unwrap_or("")),
        escaped(&checks),
        payload
    );
    let page_path = directory.join("review.html");
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&page_path)
        .map_err(io)?
        .write_all(page.as_bytes())
        .map_err(io)?;
    write_json(&directory.join("review-data.json"),&json!({"candidate":candidate["mesh"],"before":before["mesh"],"renders":rendered,"references":spec["references"]})).map_err(io)?;
    if let Some(reason) = jobs::stale_reason(
        &initial,
        &inputs(&root, spec, candidate, regions, &before["mesh"], &[])?,
    ) {
        return Err(fail("review_inputs_changed", reason, 5));
    }
    let dependencies = jobs::bind(&inputs(
        &root,
        spec,
        candidate,
        regions,
        &before["mesh"],
        &rendered,
    )?)
    .map_err(|e| fail(e.code, e.message, e.exit_code))?;
    Ok(
        json!({"page":item(&page_path)?,"renders":rendered,"comparison":comparison,"review_candidate_id":candidate["id"],"review_before":before["mesh"],"review_dependencies":dependencies}),
    )
}
