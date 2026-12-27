//! Read-only cross-workspace next actions from retained project and job evidence.

use crate::assurance;
use crate::docs_authorisation;
use crate::docs_input;
use crate::machine::MachineContext;
use crate::readiness;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const OPEN_STAGES: [&str; 7] = ["brief", "cad", "board", "slice", "gate", "qa", "unreadable"];
const MARKERS: [&str; 6] = ["brief", "refs", "cad", "print", "qa", "output"];

pub struct TriageResult {
    pub payload: Value,
    pub warnings: Vec<Value>,
    pub code: i32,
    pub error: Option<(String, String, String, String)>,
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn entries(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    paths.sort();
    paths.truncate(512);
    paths
}

fn files(directory: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.to_string_lossy().ends_with(suffix))
        .collect();
    paths.sort();
    paths
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn action(bin: &str, args: Vec<String>, effect: impl Into<String>) -> Value {
    let argv = std::iter::once(bin.to_owned())
        .chain(args)
        .collect::<Vec<_>>();
    json!({"argv":argv,"effect":effect.into()})
}

fn row(id: &str, state: &str, detail: impl Into<String>) -> Value {
    json!({"id":id,"state":state,"ok":state=="pass","detail":detail.into()})
}

fn attempts(project: &Path) -> Vec<PathBuf> {
    entries(&project.join("print"))
        .into_iter()
        .filter(|child| name(child).chars().take(4).all(|ch| ch.is_ascii_digit()))
        .collect()
}

fn engineered_stage(project: &Path, bin: &str) -> (String, Vec<Value>, Value) {
    let project_name = name(project);
    let brief = project.join("brief/brief.md");
    let parts = files(&project.join("cad"), ".cad-part.json");
    let boards = files(project, ".kicad_pcb");
    let handoff = project.join("output/board_handoff.json");
    let tried = attempts(project);
    let sliced: Vec<_> = tried
        .iter()
        .filter(|path| path.join("summary.json").is_file())
        .collect();
    let authorised: Vec<_> = tried
        .iter()
        .filter(|path| path.join("authorisation.json").is_file())
        .collect();
    let measurements = files(&project.join("qa/measurement"), ".json");
    let evidence = json!({
        "brief":brief.is_file(),
        "cad_parts":parts.iter().map(|p|name(p)).collect::<Vec<_>>(),
        "kicad_board":!boards.is_empty(),
        "board_handoff":handoff.is_file(),
        "print_attempts":tried.iter().map(|p|name(p)).collect::<Vec<_>>(),
        "sliced_attempts":sliced.iter().map(|p|name(p)).collect::<Vec<_>>(),
        "authorised_attempts":authorised.iter().map(|p|name(p)).collect::<Vec<_>>(),
        "measurements":measurements.iter().map(|p|name(p)).collect::<Vec<_>>(),
        "arrival_recorded":project.join("qa/arrival.json").is_file()
    });
    let (stage, actions) = if !brief.is_file() {
        (
            "brief",
            vec![
                action(
                    bin,
                    vec![
                        "brief".into(),
                        "init".into(),
                        "--name".into(),
                        project_name,
                        "--intent".into(),
                        "WHAT IT IS FOR".into(),
                    ],
                    "Write the brief this project is missing; every later document cites it.",
                ),
                action(
                    bin,
                    vec!["help".into(), "brief".into()],
                    "The arguments brief init accepts.",
                ),
            ],
        )
    } else if !boards.is_empty() && !handoff.is_file() {
        (
            "board",
            vec![action(
                bin,
                vec!["board".into(), "handoff".into(), project_name],
                "Publish the origin-correct STEP and Edge.Cuts DXF the enclosure mates to.",
            )],
        )
    } else if parts.is_empty() {
        (
            "cad",
            vec![action(
                bin,
                vec![
                    "cad".into(),
                    "record".into(),
                    "--project".into(),
                    project_name,
                    "--part".into(),
                    "PART".into(),
                    "--from".into(),
                    "PATH/TO/PART.step".into(),
                ],
                "Record a CAD part: hashes every export and pins the toolchain versions.",
            )],
        )
    } else if sliced.is_empty() {
        (
            "slice",
            vec![action(
                bin,
                vec![
                    "slice".into(),
                    "--project".into(),
                    project_name,
                    "--route".into(),
                    "qidi".into(),
                ],
                "Slice the recorded part into a new append-only print/NNNN-* attempt.",
            )],
        )
    } else if let Some(latest) = sliced
        .last()
        .filter(|path| !path.join("authorisation.json").is_file())
    {
        let gcode = files(latest, ".gcode")
            .into_iter()
            .next()
            .unwrap_or_else(|| latest.join("plate_1.gcode"));
        (
            "gate",
            vec![action(
                bin,
                vec!["gate".into(), "render".into(), gcode.display().to_string()],
                format!(
                    "Render the confirmation block for {}; nothing is dispatched.",
                    name(latest)
                ),
            )],
        )
    } else if measurements.is_empty() {
        (
            "qa",
            vec![action(
                bin,
                vec!["help".into(), "qa".into()],
                "Create a 3dp/measurement/1 record from physical measurements, then use qa fit on that JSON.",
            )],
        )
    } else {
        (
            "complete",
            vec![action(
                bin,
                vec!["triage".into(), "--project".into(), project_name],
                "Re-read this project; every rung has evidence.",
            )],
        )
    };
    (stage.to_owned(), actions, evidence)
}

fn engineered_workspace(project: &Path, bin: &str) -> Value {
    let project = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let (mut stage, mut next, evidence) = engineered_stage(&project, bin);
    let tried = attempts(&project);
    let mut current = tried.last().cloned();
    let mut checks = Vec::new();
    if project.join("print").exists() {
        match readiness::current_selection_in(&project.join("print")) {
            Ok(selection) => {
                if let Some(gcode) = selection["selected"]["gcode"]["path"].as_str() {
                    let selected = Path::new(gcode);
                    if selected.parent().and_then(Path::parent)
                        == Some(project.join("print").as_path())
                    {
                        current = selected.parent().map(Path::to_path_buf);
                    } else {
                        checks.push(row(
                            "selection_history",
                            "stale",
                            "Selection names an output outside this project's print history",
                        ));
                    }
                }
            }
            Err(error) => checks.push(row("selection_history", "stale", error.message)),
        }
    }
    let details = current
        .as_ref()
        .map(|path| readiness::slice_readiness(path));
    if let Some(details) = details.as_ref() {
        checks.extend(details["checks"].as_array().cloned().unwrap_or_default());
        if let Some(gcode) = details["gcode"]["path"].as_str() {
            checks.push(readiness::selection_check(Path::new(gcode), true));
        }
        if details["state"] != "pass" {
            stage = "slice".to_owned();
            next = vec![action(
                bin,
                vec![
                    "assess".into(),
                    "slice".into(),
                    current.as_ref().unwrap().display().to_string(),
                ],
                "Inspect failed or stale slice evidence before making a new attempt.",
            )];
        } else if !checks.iter().all(|check| check["ok"] == true) {
            stage = "selection".to_owned();
            let gcode = details["gcode"]["path"].as_str().unwrap_or("");
            next = match readiness::current_selection(Path::new(gcode)) {
                Ok(selection) => vec![action(
                    bin,
                    vec![
                        "slice-select".into(),
                        gcode.into(),
                        "--reason".into(),
                        "REVIEWED REASON".into(),
                        "--expected-selection".into(),
                        selection["expected_selection"]
                            .as_str()
                            .unwrap_or("")
                            .into(),
                    ],
                    "Review and choose this exact verified attempt against the current selection; this does not authorise a print.",
                )],
                Err(error) => vec![action(
                    bin,
                    vec![
                        "assess".into(),
                        "slice".into(),
                        current.as_ref().unwrap().display().to_string(),
                    ],
                    format!(
                        "Inspect selection history before making a choice: {}",
                        error.message
                    ),
                )],
            };
        } else {
            stage = "gate".to_owned();
            next = vec![action(
                bin,
                vec![
                    "gate".into(),
                    "render".into(),
                    details["gcode"]["path"].as_str().unwrap_or("").into(),
                ],
                "Recheck this explicitly selected file and fresh printer evidence; nothing is dispatched.",
            )];
            let authorisation = current.as_ref().unwrap().join("authorisation.json");
            if authorisation.exists() {
                let verified = (|| -> Result<(), String> {
                    let validated = docs_authorisation::validate(&authorisation, true)
                        .map_err(|e| e.message)?;
                    let (_, doc) = docs_input::read_one(&authorisation).map_err(|e| e.message)?;
                    if doc["schema"] != "3dp/print-authorisation/1"
                        || validated.gates.iter().any(|gate| gate["ok"] != true)
                    {
                        return Err("Authorisation gates are not all satisfied".to_owned());
                    }
                    if doc["gcode"]["sha256"] != details["gcode"]["sha256"] {
                        return Err("Authorisation names a different G-code".to_owned());
                    }
                    Ok(())
                })();
                match verified {
                    Ok(()) => {
                        checks.push(row(
                            "authorisation",
                            "pass",
                            "Exact selected authorisation verified",
                        ));
                        stage = "qa".to_owned();
                        next = vec![action(
                            bin,
                            vec!["help".into(), "qa".into()],
                            "Record physical measurements and run qa fit on measurement JSON.",
                        )];
                    }
                    Err(error) => checks.push(row("authorisation", "stale", error)),
                }
            }
        }
    }
    let mut cad = Vec::new();
    for path in files(&project.join("cad"), ".cad-part.json") {
        if let Some(details) = details.as_ref().filter(|d| !d["source_model"].is_null()) {
            let Some(document) = read_json(&path) else {
                continue;
            };
            let source_sha = &details["source_model"]["sha256"];
            if !document["exports"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|entry| &entry["file"]["sha256"] == source_sha)
            }) {
                continue;
            }
        }
        cad.push(assurance::cad_readiness(&path));
    }
    if details.is_none() {
        checks.push(row("slice", "unmeasured", "No verified slice attempt"));
    }
    let blocked = checks.is_empty() || checks.iter().any(|check| check["ok"] != true);
    let cad_ready = !cad.is_empty() && cad.iter().all(|item| item["state"] == "pass");
    json!({
        "kind":"engineered","name":name(&project),"path":project,"stage":stage,
        "blocked":blocked,"cad_evidence_ready":cad_ready,
        "physical_readiness":"unmeasured; assess named features and support removal separately",
        "checks":checks,"current_attempt":details,"cad":cad,"next":next,
        "evidence":evidence,"scope":"Offline readiness only; printer state and explicit print consent are separate."
    })
}

fn job_workspace(job: &Path, bin: &str) -> Value {
    let spec = read_json(&job.join("job.json"));
    let tried: Vec<_> = entries(&job.join("attempts"))
        .into_iter()
        .filter(|path| name(path).chars().take(4).all(|ch| ch.is_ascii_digit()))
        .collect();
    let latest = tried.last();
    let record = latest.and_then(|path| read_json(&path.join("result.json")));
    let stage = if tried.is_empty() {
        "import".to_owned()
    } else {
        record
            .as_ref()
            .and_then(|doc| doc["command"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                name(latest.unwrap())
                    .split_once('-')
                    .map(|(_, suffix)| suffix.to_owned())
                    .unwrap_or_default()
            })
    };
    let state = record.as_ref().and_then(|doc| doc.get("state"));
    let evidence = json!({"height_mm":spec.as_ref().and_then(|doc|doc.get("height_mm")),
        "palette":spec.as_ref().and_then(|doc|doc.get("palette")),"attempt_count":tried.len(),
        "latest_attempt":latest.map(|path|name(path)),"latest_state":state,"job_spec_readable":spec.is_some()});
    let (stage, blocked, next) = if spec.is_none() {
        (
            "unreadable".to_owned(),
            true,
            vec![action(
                bin,
                vec!["status".into(), job.display().to_string()],
                "job.json could not be parsed; status reports the damage without touching the attempts.",
            )],
        )
    } else {
        let mut actions = vec![action(
            bin,
            vec!["guide".into(), job.display().to_string()],
            "The per-job mega-command: current evidence plus the available next actions.",
        )];
        if let Some(state) = state
            .and_then(Value::as_str)
            .filter(|s| ["failed", "interrupted", "needs_attention"].contains(s))
        {
            actions.push(action(
                bin,
                vec![
                    "status".into(),
                    job.display().to_string(),
                    "--history".into(),
                ],
                format!("The newest attempt is {state}; list retained attempts and their errors."),
            ));
        }
        (stage, false, actions)
    };
    json!({"kind":"job","name":name(job),"path":job,"stage":stage,"blocked":blocked,"next":next,"evidence":evidence})
}

fn is_engineered(path: &Path) -> bool {
    MARKERS.iter().any(|marker| path.join(marker).is_dir()) || !files(path, ".kicad_pro").is_empty()
}

fn job_roots(repo: &Path, machine: &MachineContext) -> Vec<PathBuf> {
    if let Some(raw) = std::env::var_os("THREEDP_JOB_ROOTS").filter(|s| !s.is_empty()) {
        return std::env::split_paths(&raw)
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
    }
    let mut roots = vec![repo.join("jobs")];
    if let Ok(Some(declared)) = machine.resolve("resources", "jobs", None, false) {
        if !roots.contains(&declared) {
            roots.insert(0, declared);
        }
    }
    roots
}

fn payload(workspaces: Vec<Value>, roots: Vec<Value>, bin: &str) -> Value {
    let open: Vec<_> = workspaces
        .iter()
        .filter(|workspace| {
            OPEN_STAGES.contains(&workspace["stage"].as_str().unwrap_or(""))
                || workspace["blocked"] == true
        })
        .collect();
    let next_actions: Vec<_> = open
        .iter()
        .filter_map(|workspace| workspace["next"].as_array()?.first().cloned())
        .collect();
    json!({
        "counts":{"workspaces":workspaces.len(),"engineered":workspaces.iter().filter(|w|w["kind"]=="engineered").count(),"jobs":workspaces.iter().filter(|w|w["kind"]=="job").count(),"needing_action":open.len()},
        "workspaces":workspaces,"roots":roots,"next_actions":next_actions,
        "discovery":[
            action(bin,vec!["capabilities".into()],"Every verb, every argument, the schemas and the exit dictionary."),
            action(bin,vec!["help".into(),"VERB".into()],"One verb: usage, arguments, how to invoke it."),
            action(bin,vec!["robot-docs".into(),"guide".into()],"The machine-integration handbook: envelope, exit codes, parsing.")
        ],
        "quick_ref":{"contract":"one 3dp/1 JSON object on stdout, always","exit_codes":"0 ok · 1 gate failed · 2 bad arguments · 3 environment · 4 engine · 5 conflict · 130 interrupted","read_only":true,"engineered_selector":"--project NAME-OR-PATH","job_selector":"a positional job directory"}
    })
}

fn result(payload: Value, warnings: Vec<Value>) -> TriageResult {
    TriageResult {
        payload,
        warnings,
        code: 0,
        error: None,
    }
}

fn refusal(what: &str, given: &Path, roots: Vec<Value>, bin: &str) -> TriageResult {
    TriageResult {
        payload: json!({"roots":roots}),
        warnings: Vec::new(),
        code: 2,
        error: Some((
            "missing_workspace".into(),
            format!("No {what} at {}.", given.display()),
            given.display().to_string(),
            format!(
                "Nothing on disk at {}. Run `{bin} triage` with no arguments to list the workspaces that do exist.",
                given.display()
            ),
        )),
    }
}

pub fn run(project: Option<&str>, job: Option<&Path>, repo: &Path, bin: &str) -> TriageResult {
    let machine = MachineContext::from_process(repo);
    let base = machine.project_base();
    if project.is_some() && job.is_some() {
        return TriageResult{payload:json!({}),warnings:Vec::new(),code:2,error:Some(("ambiguous_selector".into(),"Give exactly one of: a job directory (organic route) or --project PATH (engineered route).".into(),"--project".into(),format!("Drop one of them. `{bin} triage` with neither scans both routes.")))};
    }
    if let Some(project) = project {
        let mut candidate = PathBuf::from(project);
        if !candidate.is_absolute() && candidate.components().count() == 1 {
            candidate = base.join(project);
        }
        if !candidate.is_dir() {
            return refusal(
                "engineered project",
                &candidate,
                vec![json!({"kind":"engineered","path":base,"exists":base.is_dir()})],
                bin,
            );
        }
        return result(
            payload(
                vec![engineered_workspace(&candidate, bin)],
                vec![json!({"kind":"engineered","path":candidate.parent(),"exists":true})],
                bin,
            ),
            Vec::new(),
        );
    }
    if let Some(job) = job {
        if !job.join("job.json").is_file() {
            if job.is_dir() && is_engineered(job) {
                return result(
                    payload(
                        vec![engineered_workspace(job, bin)],
                        vec![json!({"kind":"engineered","path":job.parent(),"exists":true})],
                        bin,
                    ),
                    Vec::new(),
                );
            }
            return refusal(
                "artwork job (no job.json)",
                job,
                vec![json!({"kind":"jobs","path":job,"exists":job.is_dir()})],
                bin,
            );
        }
        return result(
            payload(
                vec![job_workspace(job, bin)],
                vec![json!({"kind":"jobs","path":job.parent(),"exists":true})],
                bin,
            ),
            Vec::new(),
        );
    }
    let mut workspaces = Vec::new();
    let mut warnings = Vec::new();
    let mut roots = vec![json!({"kind":"engineered","path":base,"exists":base.is_dir()})];
    if base.is_dir() {
        for child in entries(&base) {
            if is_engineered(&child) {
                workspaces.push(engineered_workspace(&child, bin));
            }
        }
    } else {
        warnings.push(json!({"code":"project_base_missing","message":format!("No engineered project base at {}; set THREEDP_PROJECT_BASE if projects live elsewhere.",base.display())}));
    }
    let mut seen = HashSet::new();
    for root in job_roots(repo, &machine) {
        roots.push(json!({"kind":"jobs","path":root,"exists":root.is_dir()}));
        if root.is_dir() {
            for child in entries(&root) {
                if child.join("job.json").is_file() && seen.insert(child.clone()) {
                    workspaces.push(job_workspace(&child, bin));
                }
            }
        }
    }
    workspaces.sort_by(|a, b| {
        (a["kind"].as_str(), a["name"].as_str()).cmp(&(b["kind"].as_str(), b["name"].as_str()))
    });
    result(payload(workspaces, roots, bin), warnings)
}
