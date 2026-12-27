//! Start an engineered project from explicit references and honest unknown dimensions.

use crate::docs_brief;
use crate::docs_examples;
use crate::evidence::{digest, python_json_pretty};
use chrono::Utc;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const VIEW_KINDS: [&str; 5] = ["photo", "sketch", "screenshot", "datasheet", "render"];
const FILE_KINDS: [&str; 4] = ["dxf", "step", "summary", "file"];
const DIRECTIONS: [&str; 6] = ["+X", "-X", "+Y", "-Y", "+Z", "-Z"];
const UNKNOWN_DERIVATION: &str = "not measured yet - replace with a caliper reading, a line from a vendor drawing, or a pixel measurement scaled from a known dimension";
const NON_VIEW_NOTE: &str = "\nA reference marked **not a view** is a file nobody photographed, so it has no viewing direction and the block below writes `none`. `3dp/brief/1` has one kind for every non-view input, `file`, so the list above is where `dxf`, `step` and `summary` are distinguished; the direction in the block is the one stated here.\n";

#[derive(Debug)]
pub struct BriefFailure {
    pub code: &'static str,
    pub field: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn refused(field: &'static str, message: impl Into<String>) -> BriefFailure {
    BriefFailure {
        code: "refused",
        field,
        message: message.into(),
        exit_code: 2,
    }
}
fn io_failure(error: std::io::Error) -> BriefFailure {
    BriefFailure {
        code: "os_error",
        field: "project",
        message: error.to_string(),
        exit_code: 4,
    }
}
fn expand_user(path: &str) -> PathBuf {
    if path == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

#[derive(Clone)]
struct Reference {
    path: PathBuf,
    direction: String,
    kind: String,
}

fn default_kind(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "datasheet",
        "svg" => "sketch",
        "dxf" => "dxf",
        "step" | "stp" => "step",
        "stl" | "3mf" => "file",
        "json" | "csv" => "summary",
        "txt" | "md" => "file",
        _ => "photo",
    }
}

fn parse_ref(spec: &str) -> Result<Reference, BriefFailure> {
    let parts: Vec<_> = spec.split('@').collect();
    if parts.len() > 3 {
        return Err(refused(
            "--ref",
            format!("{spec:?} has more than three @-separated fields"),
        ));
    }
    let path = expand_user(parts[0]);
    let kind = parts
        .get(2)
        .copied()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_kind(&path));
    if !VIEW_KINDS.contains(&kind) && !FILE_KINDS.contains(&kind) {
        return Err(refused(
            "--ref",
            format!(
                "kind {kind:?} is not one of photo, sketch, screenshot, datasheet, render, dxf, step, summary, file"
            ),
        ));
    }
    let file_kind = FILE_KINDS.contains(&kind);
    let default_direction = if file_kind { "none" } else { "-Y" };
    let direction = parts
        .get(1)
        .copied()
        .filter(|s| !s.is_empty())
        .unwrap_or(default_direction);
    if !DIRECTIONS.contains(&direction) && direction != "none" {
        return Err(refused(
            "--ref",
            format!(
                "direction {direction:?} is not one of +X, -X, +Y, -Y, +Z, -Z or none (not a view)"
            ),
        ));
    }
    if direction == "none" && !file_kind {
        return Err(refused(
            "--ref",
            format!(
                "direction none says the input is not a view, but {kind:?} is a view kind. Give it a file kind (dxf, step, summary, file) if it is geometry or data, or name the direction it was taken from"
            ),
        ));
    }
    Ok(Reference {
        path,
        direction: direction.to_owned(),
        kind: kind.to_owned(),
    })
}

fn reference_name(path: &Path, taken: &HashSet<String>) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ref")
        .to_ascii_lowercase();
    let stem = Regex::new("[^a-z0-9_-]+").unwrap().replace_all(&stem, "-");
    let stem = stem.trim_matches(['-', '_']);
    let mut stem = if stem.is_empty() {
        "ref".to_owned()
    } else {
        stem.to_owned()
    };
    if !stem.starts_with(|c: char| c.is_ascii_lowercase()) {
        stem.insert(0, 'r');
    }
    let first = stem.chars().take(64).collect::<String>();
    if !taken.contains(&first) {
        return first;
    }
    let mut n = 2;
    loop {
        let candidate = format!("{}-{n}", stem.chars().take(60).collect::<String>());
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn unknown_dimension() -> Value {
    json!({"value":null,"unit":"mm","confidence":"unknown","derivation":UNKNOWN_DERIVATION})
}

fn skeleton(name: &str, intent: &str, references: Value, route: &str, who: &str) -> Value {
    let (_, mut doc) = docs_examples::example("brief").expect("brief example is embedded");
    doc["name"] = json!(name);
    doc["intent"] = json!(intent);
    doc["references"] = references;
    doc.as_object_mut().unwrap().shift_remove("use");
    doc.as_object_mut().unwrap().shift_remove("requirements");
    doc["interfaces"] = json!([{
        "id":"mate_1", "mates_with":"name the object this part touches, concretely", "kind":"other",
        "contact":"locates", "datum":"which feature of our part fixes this position", "fit_class":"component",
        "who_measures":who, "fails_if":"the observable failure, in the words you would use looking at the part",
        "dims":{"size_1":unknown_dimension()}
    }]);
    doc["envelope"] = json!({"x_mm":unknown_dimension(),"y_mm":unknown_dimension(),"z_mm":unknown_dimension(),"hard":false});
    doc["tolerances"] = json!({"default_class":"component"});
    doc["material"] = json!({"family":"PLA"});
    doc["print"] = json!({"orientation":"state which face sits on the plate","supports":"none","min_wall_mm":2.0,"nozzle_mm":0.4});
    doc["electronics"] = json!({"required":false});
    doc["route"] = json!({"choice":route,"rationale":format!("provisional: {route} has not been argued yet, and the route word is rewritten once the interfaces are filled in")});
    doc["acceptance"] = json!([]);
    doc["assumptions"] = json!([]);
    doc["open_questions"] = json!([
        "What does it touch, and which of those objects do you physically have?",
        "Which single dimension is not negotiable, and what is it?",
        "Does it need to hold, seal, slide, or just sit there?",
        "Is there electronics inside, and is the board one you have or one we design?",
        "What would make you throw the print away?",
        format!(
            "Route: provisional `{route}` - confirm or rewrite it once the interfaces table is filled in. No gate flags a provisional route, because route_matches_interfaces passes trivially on a table of unknowns."
        )
    ]);
    doc
}

fn render(doc: &Value, created: &str, inputs: &[Reference]) -> Result<String, BriefFailure> {
    let rows = doc["interfaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            format!(
                "| `{}` | {} | {} | {} | {} | {} | {} |",
                row["id"].as_str().unwrap(),
                row["mates_with"].as_str().unwrap(),
                row["kind"].as_str().unwrap(),
                row["contact"].as_str().unwrap(),
                row["fit_class"].as_str().unwrap_or("(catalogue)"),
                row["who_measures"].as_str().unwrap(),
                row["fails_if"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut refs = if inputs.is_empty() {
        "- none yet".to_owned()
    } else {
        inputs
            .iter()
            .map(|r| {
                let path = format!("../refs/{}", r.path.file_name().unwrap().to_string_lossy());
                if r.direction == "none" {
                    format!("- `{path}` ({} file, **not a view**, no direction)", r.kind)
                } else {
                    format!("- `{path}` ({}, looking along {})", r.kind, r.direction)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if inputs.iter().any(|r| FILE_KINDS.contains(&r.kind.as_str())) {
        refs.push('\n');
        refs.push_str(NON_VIEW_NOTE);
    }
    let questions = doc["open_questions"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, q)| format!("{}. {}", i + 1, q.as_str().unwrap()))
        .collect::<Vec<_>>()
        .join("\n");
    let document = python_json_pretty(doc).map_err(|e| refused("brief", e.to_string()))?;
    Ok(format!(
        "# Brief: {}\n\n{}\n\nSkeleton written by `3dp brief init` on {created}. Every dimension below is\n`unknown` until it is measured, derived or explicitly assumed; the validator\nlists the ones still missing. Do not fill a number in without its derivation.\n\n## References\n\n{refs}\n\n## What it touches\n\n| id | mates with | kind | contact | fit class | who measures | fails if |\n|---|---|---|---|---|---|---|\n{rows}\n\nEvery number lives in the single fenced block below. The prose above it is for\narguing with, not for parsing.\n\n```json\n{document}\n```\n\n## Open questions\n\n{questions}\n",
        doc["name"].as_str().unwrap(),
        doc["intent"].as_str().unwrap()
    ))
}

pub struct InitOptions {
    pub name: String,
    pub intent: String,
    pub refs: Vec<String>,
    pub route: String,
    pub base: PathBuf,
}

pub fn init(options: &InitOptions) -> Result<Value, BriefFailure> {
    if !Regex::new(r"^[a-z][a-z0-9_-]{0,63}$")
        .unwrap()
        .is_match(&options.name)
    {
        return Err(refused(
            "--name",
            format!(
                "{:?} does not match ^[a-z][a-z0-9_-]{{0,63}}$, the project identifier rule this repo uses",
                options.name
            ),
        ));
    }
    let project = options.base.join(&options.name);
    if project.exists() && fs::read_dir(&project).map_err(io_failure)?.next().is_some() {
        return Err(refused(
            "--name",
            format!(
                "{} already exists and is not empty; a brief never overwrites a project. Pick another flat-name, or work in the project that is already there",
                project.display()
            ),
        ));
    }
    let parsed = options
        .refs
        .iter()
        .map(|r| parse_ref(r))
        .collect::<Result<Vec<_>, _>>()?;
    for r in &parsed {
        if !r.path.is_file() {
            return Err(refused(
                "--ref",
                format!("{} is not a file", r.path.display()),
            ));
        }
    }
    let brief_dir = project.join("brief");
    let refs_dir = project.join("refs");
    fs::create_dir_all(&brief_dir).map_err(io_failure)?;
    fs::create_dir_all(&refs_dir).map_err(io_failure)?;
    fs::create_dir_all(project.join("qa/measurement")).map_err(io_failure)?;
    let mut references = Vec::new();
    let mut copied = Vec::new();
    let mut taken = HashSet::new();
    for r in &parsed {
        let filename = r.path.file_name().unwrap();
        let target = refs_dir.join(filename);
        let source_sha = digest(&r.path).map_err(io_failure)?;
        if target.exists() && digest(&target).map_err(io_failure)? != source_sha {
            return Err(refused(
                "--ref",
                format!(
                    "{} already exists with different content; refs/ is immutable, so give the new file a new name",
                    target.display()
                ),
            ));
        }
        if !target.exists() {
            fs::copy(&r.path, &target).map_err(io_failure)?;
        }
        let sha = digest(&target).map_err(io_failure)?;
        let name = reference_name(&r.path, &taken);
        taken.insert(name.clone());
        let document_kind = if FILE_KINDS.contains(&r.kind.as_str()) {
            "file"
        } else {
            &r.kind
        };
        references.push(json!({"name":name,"direction":r.direction,"kind":document_kind,"image":{"path":format!("../refs/{}",filename.to_string_lossy()),"sha256":sha}}));
        copied.push(json!({"path":target,"sha256":sha,"kind":r.kind,"direction":r.direction,"document_kind":document_kind,"document_direction":r.direction}));
    }
    let who = if !parsed.is_empty() && parsed.iter().all(|r| FILE_KINDS.contains(&r.kind.as_str()))
    {
        "file-derived"
    } else {
        "derived-from-image"
    };
    let created = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let doc = skeleton(
        &options.name,
        &options.intent,
        json!(references),
        &options.route,
        who,
    );
    let brief = brief_dir.join("brief.md");
    let body = render(&doc, &created, &parsed)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&brief)
        .map_err(io_failure)?;
    file.write_all(body.as_bytes()).map_err(io_failure)?;
    file.sync_all().map_err(io_failure)?;
    let checked = docs_brief::validate(&brief, true).map_err(|e| BriefFailure {
        code: "invalid_document",
        field: "brief",
        message: e.message,
        exit_code: e.exit_code,
    })?;
    let unmet = checked
        .gates
        .iter()
        .filter(|g| g["ok"] == false)
        .map(|g| g["id"].clone())
        .collect::<Vec<_>>();
    Ok(
        json!({"document":"3dp/brief/1","project":project,"brief":brief,"references":copied,"created_utc":created,"gates_unmet":unmet,"next":format!("fill the interfaces table, then re-run 3dp brief validate {} --require-artifacts",brief.display())}),
    )
}
