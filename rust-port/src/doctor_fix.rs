//! Reversible repairs for the few doctor findings that declare a write scope.

use crate::doctor::{self, Depth, Options};
use crate::evidence::publish_no_replace;
use crate::machine::MachineContext;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct FixOptions {
    pub only: Option<String>,
    pub depth: Depth,
    pub online: bool,
    pub project: Option<PathBuf>,
    pub dry_run: bool,
    pub yes: bool,
}
#[derive(Debug)]
pub struct FixFailure {
    pub code: &'static str,
    pub message: String,
    pub field: Option<String>,
    pub hint: Option<String>,
    pub exit_code: i32,
}
fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> FixFailure {
    FixFailure {
        code,
        message: message.into(),
        field: None,
        hint: None,
        exit_code,
    }
}
pub struct ResultData {
    pub payload: Value,
    pub exit_code: i32,
}

#[derive(Clone)]
struct Plan {
    detector: String,
    op: &'static str,
    path: Option<PathBuf>,
    argv: Vec<String>,
    inverse_argv: Vec<String>,
    reason: String,
    target_under: Option<PathBuf>,
}
impl Plan {
    fn describe(&self) -> Value {
        let mut row = json!({"detector":self.detector,"op":self.op,"reason":self.reason});
        if let Some(path) = &self.path {
            row["path"] = json!(path);
        }
        if !self.argv.is_empty() {
            row["argv"] = json!(self.argv);
            row["inverse_argv"] = json!(self.inverse_argv);
        }
        row
    }
}
fn marketplace(root: &Path) -> Option<String> {
    let bytes = fs::read(root.join(".claude-plugin/marketplace.json")).ok()?;
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    data["name"].as_str().map(str::to_owned)
}
fn vendor_key(args: &[String]) -> Option<(&'static str, &'static str)> {
    let head: Vec<&str> = args.iter().map(String::as_str).collect();
    match head.as_slice() {
        ["claude", "plugin", "marketplace", "add", ..] => Some(("claude", "marketplace")),
        ["claude", "plugin", "install", ..] => Some(("claude", "installed")),
        ["codex", "plugin", "marketplace", "add", ..] => Some(("codex", "marketplace")),
        ["codex", "plugin", "add", ..] => Some(("codex", "installed")),
        _ => None,
    }
}
fn vendor_inverse(root: &Path, argv: &[String]) -> Option<Vec<String>> {
    let (agent, kind) = vendor_key(argv)?;
    if kind == "marketplace" {
        if Path::new(argv.get(4)?) != root {
            return None;
        }
        let name = marketplace(root)?;
        return Some(vec![
            agent.to_owned(),
            "plugin".to_owned(),
            "marketplace".to_owned(),
            "remove".to_owned(),
            name,
        ]);
    }
    let item = argv.get(3)?.clone();
    if agent == "claude" {
        Some(vec![
            "claude".to_owned(),
            "plugin".to_owned(),
            "uninstall".to_owned(),
            item,
        ])
    } else {
        Some(vec![
            "codex".to_owned(),
            "plugin".to_owned(),
            "remove".to_owned(),
            item,
        ])
    }
}
fn plan(finding: &Value, root: &Path) -> (Vec<Plan>, Option<Value>) {
    let id = finding["id"].as_str().unwrap_or("");
    let evidence = &finding["evidence"];
    let title = finding["title"].as_str().unwrap_or(id);
    let mut actions = Vec::new();
    match id {
        "project.base" => {
            if let Some(path) = evidence["path"].as_str()
                && evidence["exists"] != true
            {
                actions.push(Plan {
                    detector: id.to_owned(),
                    op: "mkdir",
                    path: Some(PathBuf::from(path)),
                    argv: vec![],
                    inverse_argv: vec![],
                    reason: format!("{path} is the configured engineered project root."),
                    target_under: None,
                });
            }
        }
        "project.tree" => {
            let project = evidence["project"]
                .as_str()
                .or_else(|| evidence["path"].as_str());
            if let Some(project) = project {
                if let Some(missing) = evidence["missing"].as_array() {
                    for name in ["brief", "cad", "output", "print", "qa"] {
                        if missing.iter().any(|v| v == name) {
                            actions.push(Plan {
                                detector: id.to_owned(),
                                op: "mkdir",
                                path: Some(Path::new(project).join(name)),
                                argv: vec![],
                                inverse_argv: vec![],
                                reason: format!(
                                    "project-layout.md §2 declares {name}/ for this project."
                                ),
                                target_under: None,
                            });
                        }
                    }
                } else if evidence["exists"] != true {
                    actions.push(Plan {
                        detector: id.to_owned(),
                        op: "mkdir",
                        path: Some(PathBuf::from(project)),
                        argv: vec![],
                        inverse_argv: vec![],
                        reason:
                            "Create the named project directory before its layout can be checked."
                                .to_owned(),
                        target_under: None,
                    });
                }
            }
        }
        "skills.link.stray" => {
            for row in evidence["links"].as_array().into_iter().flatten() {
                if row["into_this_repo"] == true
                    && let Some(path) = row["link"].as_str()
                {
                    actions.push(Plan {
                        detector: id.to_owned(),
                        op: "quarantine_link",
                        path: Some(PathBuf::from(path)),
                        argv: vec![],
                        inverse_argv: vec![],
                        reason: format!("{path} duplicates an installed bundled skill."),
                        target_under: Some(root.join("plugin/skills")),
                    });
                }
            }
        }
        "plugin.claude.marketplace"
        | "plugin.claude.installed"
        | "plugin.codex.marketplace"
        | "plugin.codex.installed" => {
            if let Some(args) = evidence["registration_command"].as_array() {
                let argv: Vec<String> = args
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if let Some(inverse_argv) = vendor_inverse(root, &argv) {
                    actions.push(Plan {
                        detector: id.to_owned(),
                        op: "vendor_register",
                        path: None,
                        argv,
                        inverse_argv,
                        reason: format!("{title} — register the bundle through the vendor CLI."),
                        target_under: None,
                    });
                }
            }
        }
        _ => {}
    }
    let refusal = if actions.is_empty() {
        Some(
            json!({"id":id,"title":title,"fixable":finding["fixable"],"reason":finding["fix_blocked_by"].as_str().unwrap_or("The finding carries no evidence this fixer can act on."),"remedy":finding["remedy"]}),
        )
    } else {
        None
    };
    (actions, refusal)
}
fn state(path: &Path) -> Value {
    let path_text = path.display().to_string();
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            json!({"kind":"absent","path":path_text})
        }
        Err(error) => json!({"kind":"unreadable","path":path_text,"error":error.to_string()}),
        Ok(meta) if meta.file_type().is_symlink() => {
            json!({"kind":"symlink","path":path_text,"target":fs::canonicalize(path).unwrap_or_else(|_| fs::read_link(path).unwrap_or_default())})
        }
        Ok(meta) if meta.is_dir() => {
            let mut names: Vec<_> = fs::read_dir(path)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|v| v.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            json!({"kind":"directory","path":path_text,"entries":names})
        }
        Ok(meta) if meta.is_file() => json!({"kind":"file","path":path_text,"size":meta.len()}),
        Ok(_) => json!({"kind":"other","path":path_text}),
    }
}
fn hash_state(value: &Value) -> String {
    let bytes = if value["kind"] == "absent" {
        Vec::new()
    } else {
        serde_json::to_vec(value).unwrap_or_default()
    };
    Sha256::digest(bytes)
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
fn write_scope(root: &Path, path: &Path, plan: &Plan) -> bool {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    if [
        home.join(".claude.json"),
        home.join(".codex/config.toml"),
        home.join(".claude/settings.json"),
        home.join(".codex/config.json"),
    ]
    .iter()
    .any(|v| path == v)
    {
        return false;
    }
    if plan.op == "quarantine_link" {
        let parent = path.parent();
        return parent == Some(home.join(".claude/skills").as_path())
            || parent == Some(home.join(".agents/skills").as_path());
    }
    if plan.op != "mkdir" {
        return false;
    }
    let base = MachineContext::from_process(root).project_base();
    if path == base {
        return plan.detector == "project.base";
    }
    let Ok(rel) = path.strip_prefix(&base) else {
        return false;
    };
    let components: Vec<_> = rel.components().collect();
    if components.is_empty() || components.len() > 2 {
        return false;
    }
    let Some(project) = components[0].as_os_str().to_str() else {
        return false;
    };
    if project.is_empty()
        || project.len() > 64
        || !project
            .bytes()
            .next()
            .is_some_and(|v| v.is_ascii_lowercase())
        || !project
            .bytes()
            .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || matches!(v, b'-' | b'_'))
    {
        return false;
    }
    if components.len() == 2
        && !["brief", "cad", "output", "print", "qa"]
            .contains(&components[1].as_os_str().to_string_lossy().as_ref())
    {
        return false;
    }
    plan.detector == "project.tree"
}
fn safe_parent(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if !parent.is_dir() {
        return false;
    }
    let mut current = parent;
    while !current.as_os_str().is_empty() {
        if fs::symlink_metadata(current).is_ok_and(|v| v.file_type().is_symlink()) {
            return false;
        }
        let Some(next) = current.parent() else { break };
        if next == current {
            break;
        }
        current = next;
    }
    true
}
fn append_line(path: &Path, row: &Value) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|v| v.file_type().is_symlink()) {
        return Err(io::Error::other("action log is a symlink"));
    }
    let mut file = OpenOptions::new().append(true).create(true).open(path)?;
    writeln!(file, "{row}")?;
    file.sync_all()
}
fn backup_path(run_dir: &Path, source: &Path) -> PathBuf {
    let rel = source.strip_prefix("/").unwrap_or(source);
    run_dir.join("backups").join(rel)
}
fn ensure_run_dir(home: &Path, run_dir: &Path) -> io::Result<()> {
    if home.exists() && !home.is_dir() {
        return Err(io::Error::other("doctor home is not a directory"));
    }
    if home.exists() && fs::symlink_metadata(home)?.file_type().is_symlink() {
        return Err(io::Error::other("doctor home is a symlink"));
    }
    if !home.exists() {
        fs::create_dir(home)?;
    }
    let runs = home.join("runs");
    if !runs.exists() {
        fs::create_dir(&runs)?;
    }
    if fs::symlink_metadata(&runs)?.file_type().is_symlink() {
        return Err(io::Error::other("doctor runs directory is a symlink"));
    }
    if !run_dir.exists() {
        fs::create_dir(run_dir)?;
    }
    if fs::symlink_metadata(run_dir)?.file_type().is_symlink() {
        return Err(io::Error::other("doctor run directory is a symlink"));
    }
    Ok(())
}
fn ensure_backup_parent(run_dir: &Path, destination: &Path) -> io::Result<()> {
    let rel = destination
        .strip_prefix(run_dir)
        .map_err(|_| io::Error::other("backup escaped run directory"))?;
    let mut cursor = run_dir.to_path_buf();
    for segment in rel.parent().unwrap_or(Path::new("")).components() {
        cursor.push(segment.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "backup parent {} is not a real directory",
                    cursor.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&cursor)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
fn vendor_state_paths(agent: &str) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    if agent == "claude" {
        vec![
            home.join(".claude/plugins/known_marketplaces.json"),
            home.join(".claude/plugins/installed_plugins.json"),
        ]
    } else {
        vec![home.join(".codex/config.toml")]
    }
}
fn vendor_state(paths: &[PathBuf]) -> Value {
    json!(
        paths
            .iter()
            .map(|path| {
                let mut entry = state(path);
                if path.is_file() {
                    entry["sha256"] = json!(fs::read(path).ok().map(|bytes| {
                        Sha256::digest(bytes)
                            .iter()
                            .map(|v| format!("{v:02x}"))
                            .collect::<String>()
                    }));
                }
                entry
            })
            .collect::<Vec<_>>()
    )
}
fn backup_vendor_files(run_dir: &Path, paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut saved = Vec::new();
    for source in paths {
        if !source.is_file() {
            continue;
        }
        let destination = backup_path(run_dir, source);
        ensure_backup_parent(run_dir, &destination)?;
        let mut writer = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&destination)?;
        let mut reader = File::open(source)?;
        io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        saved.push(destination);
    }
    Ok(saved)
}
#[expect(
    clippy::too_many_arguments,
    reason = "an action record includes its complete before and after evidence"
)]
fn action_line(
    plan: &Plan,
    run_id: &str,
    stamp: &str,
    seq: usize,
    before: Value,
    after: Value,
    inverse: Value,
    ok: bool,
    changed: bool,
    dry_run: bool,
    backup: Option<PathBuf>,
    note: Option<String>,
    error: Option<String>,
) -> Value {
    let before_hash = hash_state(&before);
    let after_hash = hash_state(&after);
    let mut row = json!({"path":plan.path.as_ref().map(|v|v.display().to_string()).unwrap_or_default(),"op":plan.op,"before":before,"after":after,"before_hash":before_hash,"after_hash":after_hash,"reason":plan.reason,"inverse":inverse,"ts":stamp,"seq":seq,"detector":plan.detector,"run_id":run_id,"ok":ok,"changed":changed,"dry_run":dry_run});
    if let Some(backup) = backup {
        row["backup"] = json!(backup);
    }
    if let Some(note) = note {
        row["note"] = json!(note);
    }
    if let Some(error) = error {
        row["error"] = json!(error);
    }
    row
}
#[expect(
    clippy::too_many_arguments,
    reason = "repair context and the planned action are explicit at the mutation boundary"
)]
fn apply_one(
    root: &Path,
    home: &Path,
    run_dir: &Path,
    run_id: &str,
    stamp: &str,
    seq: usize,
    plan: &Plan,
    dry_run: bool,
    yes: bool,
) -> Result<Value, FixFailure> {
    if plan.op == "vendor_register" {
        let Some((agent, kind)) = vendor_key(&plan.argv) else {
            return Err(fail(
                "refused_unsafe",
                "Vendor command is not on the allow-list.",
                2,
            ));
        };
        if vendor_inverse(root, &plan.argv).as_ref() != Some(&plan.inverse_argv) {
            return Err(fail(
                "refused_unsafe",
                "Vendor inverse or checkout path changed after planning.",
                2,
            ));
        }
        if !yes && !dry_run {
            return Err(fail(
                "refused_unsafe",
                "Vendor registration needs --yes as well as --fix.",
                2,
            ));
        }
        let paths = vendor_state_paths(agent);
        let before = vendor_state(&paths);
        let inverse = json!({"op":"vendor_unregister","argv":plan.inverse_argv});
        if dry_run {
            return Ok(action_line(
                plan,
                run_id,
                stamp,
                seq,
                before.clone(),
                before,
                inverse,
                true,
                false,
                true,
                None,
                Some(format!("would run {}", plan.argv.join(" "))),
                None,
            ));
        }
        ensure_run_dir(home, run_dir).map_err(|e| fail("refused_unsafe", e.to_string(), 2))?;
        let saved = backup_vendor_files(run_dir, &paths)
            .map_err(|e| fail("refused_unsafe", e.to_string(), 2))?;
        let binary = PathBuf::from(&plan.argv[0]);
        let arguments: Vec<&str> = plan.argv[1..].iter().map(String::as_str).collect();
        let result = doctor::probe(&binary, &arguments, Duration::from_secs(180));
        let after = vendor_state(&paths);
        let ok = result["exit"] == 0;
        let note = format!(
            "vendor {agent} {kind} exited {}; saved {} state file(s)",
            result["exit"],
            saved.len()
        );
        return Ok(action_line(
            plan,
            run_id,
            stamp,
            seq,
            before,
            after,
            inverse,
            ok,
            ok,
            false,
            saved.first().cloned(),
            Some(note),
            (!ok).then(|| format!("vendor command failed: {}", result["stderr"])),
        ));
    }
    let Some(path) = plan.path.as_ref() else {
        return Err(fail("refused_unsafe", "Path action has no path.", 2));
    };
    if !write_scope(root, path, plan) || !safe_parent(path) {
        return Err(fail(
            "refused_unsafe",
            format!(
                "{} is outside the declared write scope or crosses a symlink.",
                path.display()
            ),
            2,
        ));
    }
    let before = state(path);
    if before["kind"] != "absent" && !(plan.op == "quarantine_link" && before["kind"] == "symlink")
    {
        return Err(fail(
            "concurrency_lost",
            format!(
                "{} changed since the doctor finding was read.",
                path.display()
            ),
            5,
        ));
    }
    if plan.op == "mkdir" {
        let inverse = json!({"op":"rmdir","path":path});
        if dry_run {
            return Ok(action_line(
                plan,
                run_id,
                stamp,
                seq,
                before,
                json!({"kind":"directory","path":path,"entries":[]}),
                inverse,
                true,
                false,
                true,
                None,
                Some(format!("would create {}", path.display())),
                None,
            ));
        }
        ensure_run_dir(home, run_dir).map_err(|e| fail("refused_unsafe", e.to_string(), 2))?;
        if let Err(error) = fs::create_dir(path) {
            return Ok(action_line(
                plan,
                run_id,
                stamp,
                seq,
                before,
                state(path),
                json!({"op":"none"}),
                false,
                false,
                false,
                None,
                None,
                Some(error.to_string()),
            ));
        }
        let after = state(path);
        let ok = after["kind"] == "directory";
        if !ok {
            let _ = fs::remove_dir(path);
        }
        return Ok(action_line(
            plan,
            run_id,
            stamp,
            seq,
            before,
            after,
            inverse,
            ok,
            ok,
            false,
            None,
            Some(format!("created {}", path.display())),
            (!ok).then(|| "directory re-read failed; rolled back".to_owned()),
        ));
    }
    if plan.op != "quarantine_link" {
        return Err(fail("refused_unsafe", "Unknown doctor operation.", 2));
    }
    let Some(wanted) = plan.target_under.as_ref() else {
        return Err(fail("refused_unsafe", "Skill link has no target scope.", 2));
    };
    let Some(target) = before["target"].as_str() else {
        return Err(fail(
            "concurrency_lost",
            "Skill link target cannot be read.",
            5,
        ));
    };
    if !Path::new(target).starts_with(wanted) {
        return Err(fail(
            "refused_unsafe",
            format!("{} points outside {}", path.display(), wanted.display()),
            2,
        ));
    }
    let destination = backup_path(run_dir, path);
    let inverse = json!({"op":"restore_link","path":path,"from":destination,"target":target});
    if dry_run {
        return Ok(action_line(
            plan,
            run_id,
            stamp,
            seq,
            before,
            json!({"kind":"absent","path":path}),
            inverse,
            true,
            false,
            true,
            Some(destination.clone()),
            Some(format!("would move link to {}", destination.display())),
            None,
        ));
    }
    ensure_run_dir(home, run_dir).map_err(|e| fail("refused_unsafe", e.to_string(), 2))?;
    ensure_backup_parent(run_dir, &destination)
        .map_err(|e| fail("refused_unsafe", e.to_string(), 2))?;
    if let Err(error) = publish_no_replace(path, &destination) {
        return Ok(action_line(
            plan,
            run_id,
            stamp,
            seq,
            before,
            state(path),
            json!({"op":"none"}),
            false,
            false,
            false,
            Some(destination),
            None,
            Some(error.to_string()),
        ));
    }
    let after = state(path);
    let kept = state(&destination);
    let ok = after["kind"] == "absent" && kept["kind"] == "symlink" && kept["target"] == target;
    if !ok {
        let _ = publish_no_replace(&destination, path);
    }
    Ok(action_line(
        plan,
        run_id,
        stamp,
        seq,
        before,
        after,
        inverse,
        ok,
        ok,
        false,
        Some(destination),
        Some("the original link is retained in the run backup".to_owned()),
        (!ok).then(|| "link re-read failed; rolled back".to_owned()),
    ))
}
fn detector_options(options: &FixOptions, only: Option<String>) -> Options {
    Options {
        only,
        depth: options.depth,
        online: options.online,
        project: options.project.clone(),
        explain: None,
        no_artifacts: true,
    }
}
fn doctor_error(error: doctor::DoctorFailure) -> FixFailure {
    FixFailure {
        code: error.code,
        message: error.message,
        field: error.field,
        hint: error.hint,
        exit_code: error.exit_code,
    }
}
pub fn capabilities(root: &Path) -> Value {
    let inventory = doctor::inventory(root);
    let detectors = inventory["detectors"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let fixable: Vec<_> = detectors
        .iter()
        .filter(|v| v["fixable"] == true)
        .filter_map(|v| v["id"].as_str())
        .collect();
    let scopes: BTreeSet<_> = detectors
        .iter()
        .filter(|v| v["fixable"] == true)
        .flat_map(|v| v["write_paths"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    json!({"contract":"3dp/doctor/fix/1","allowed_ops":["mkdir","quarantine_link","vendor_register"],"inverse_ops":["rmdir","restore_link","vendor_unregister"],"fixable":["plugin.claude.installed","plugin.claude.marketplace","plugin.codex.installed","plugin.codex.marketplace","project.base","project.tree","skills.link.stray"],"fixable_detectors":fixable,"without_a_fixer":[],"needs_yes":["plugin.claude.installed","plugin.claude.marketplace","plugin.codex.installed","plugin.codex.marketplace"],"write_scopes":scopes,"vendor_commands":["claude plugin marketplace add","claude plugin install","codex plugin marketplace add","codex plugin add"],"artifacts":{"actions":".doctor/runs/<run>/actions.jsonl","backups":".doctor/runs/<run>/backups/<absolute path>","undo":".doctor/runs/<run>/undo.jsonl"},"error_code_exits":{"findings_present":1,"fix_partial":1,"refused_unsafe":2,"fix_rolled_back":4,"concurrency_lost":5},"deletes_nothing":"A stray symlink is moved into the run backups. Undo removes only an empty directory this run created."})
}
pub fn apply(root: &Path, options: &FixOptions) -> Result<ResultData, FixFailure> {
    let initial = doctor::run(root, &detector_options(options, options.only.clone()))
        .map_err(doctor_error)?;
    let mut payload = initial.payload;
    let findings = payload["findings"].as_array().cloned().unwrap_or_default();
    let run_id = payload["run"]["id"].as_str().unwrap_or("").to_owned();
    let stamp = payload["run"]["started_at"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let directory_name = payload["run"]["directory_name"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let home = doctor::home(root);
    let run_dir = home.join("runs").join(directory_name);
    let mut planned = Vec::new();
    let mut refused = Vec::new();
    for finding in &findings {
        let (actions, refusal) = plan(finding, root);
        planned.extend(actions);
        if let Some(row) = refusal {
            refused.push(row);
        }
    }
    if !findings.is_empty() && planned.is_empty() {
        let named = refused
            .iter()
            .take(4)
            .map(|row| format!("{} — {}", row["id"], row["reason"].as_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("; ");
        let mut error = fail(
            "refused_unsafe",
            format!(
                "{} finding(s) selected and not one of them is something this build may repair: {named}",
                findings.len()
            ),
            2,
        );
        error.field = Some("--fix".to_owned());
        error.hint = Some("Run `3dp doctor --explain <id>` for the exact edit.".to_owned());
        return Err(error);
    }
    let described: Vec<Value> = planned.iter().map(Plan::describe).collect();
    let mut applied = Vec::new();
    let mut rolled_back = false;
    let mut concurrency_lost = false;
    for (index, action) in planned.iter().enumerate() {
        match apply_one(
            root,
            &home,
            &run_dir,
            &run_id,
            &stamp,
            index + 1,
            action,
            options.dry_run,
            options.yes,
        ) {
            Ok(row) => {
                if !options.dry_run {
                    append_line(&run_dir.join("actions.jsonl"), &row)
                        .map_err(|e| fail("refused_unsafe", e.to_string(), 2))?;
                }
                rolled_back |= row["error"]
                    .as_str()
                    .is_some_and(|v| v.contains("rolled back"));
                applied.push(row);
            }
            Err(error) => {
                concurrency_lost |= error.code == "concurrency_lost";
                refused.push(json!({"id":action.detector,"title":action.reason,"fixable":true,"reason":format!("{}: {}",error.code,error.message),"remedy":null}));
                if concurrency_lost {
                    break;
                }
            }
        }
    }
    let after = if options.dry_run {
        json!({"rechecked":false,"note":"--dry-run changed nothing, so nothing was re-read."})
    } else {
        let ids: BTreeSet<String> = findings
            .iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        let selected = if ids.is_empty() {
            options.only.clone()
        } else {
            Some(ids.iter().cloned().collect::<Vec<_>>().join(","))
        };
        let rerun =
            doctor::run(root, &detector_options(options, selected)).map_err(doctor_error)?;
        let still: Vec<Value> = rerun.payload["findings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let remaining: Vec<Value> = still
            .iter()
            .map(|v| json!({"id":v["id"],"title":v["title"],"fixable":v["fixable"]}))
            .collect();
        let unresolved: BTreeSet<String> = still
            .iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        let resolved: Vec<String> = ids.difference(&unresolved).cloned().collect();
        json!({"rechecked":true,"ids":ids,"resolved":resolved,"remaining":remaining,"summary":rerun.payload["summary"]})
    };
    let failed_action = applied.iter().any(|v| v["ok"] == false);
    let code = if concurrency_lost {
        5
    } else if rolled_back {
        4
    } else if options.dry_run {
        initial.exit_code
    } else if failed_action
        || !refused.is_empty()
        || after["remaining"].as_array().is_some_and(|v| !v.is_empty())
    {
        1
    } else {
        0
    };
    let undo = if !options.dry_run && !applied.is_empty() {
        Some(
            json!({"argv":[root.join("3dp"),"doctor","undo",run_id],"effect":"Replay every action of this run in reverse, from the backups it wrote."}),
        )
    } else {
        None
    };
    payload["fix"] = json!({"dry_run":options.dry_run,"yes":options.yes,"planned":described,"applied":applied,"refused":refused,"run_dir":run_dir,"actions":if options.dry_run {Value::Null}else{json!(run_dir.join("actions.jsonl"))},"undo":undo,"after":after,"capabilities":capabilities(root)});
    payload["artifacts"] = if options.dry_run {
        json!({"written":false,"reason":"--dry-run writes nothing at all"})
    } else {
        doctor::write_run(&home, &payload, code)
    };
    Ok(ResultData {
        payload,
        exit_code: code,
    })
}
fn read_actions(run_dir: &Path) -> (Vec<Value>, Option<String>) {
    let path = run_dir.join("actions.jsonl");
    let Ok(raw) = fs::read_to_string(&path) else {
        return (Vec::new(), None);
    };
    let mut rows = Vec::new();
    for (index, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(value) => rows.push(value),
            Err(error) => {
                return (
                    rows,
                    Some(format!(
                        "{}:{} is not valid JSON ({error}); every earlier action was replayed.",
                        path.display(),
                        index + 1
                    )),
                );
            }
        }
    }
    (rows, None)
}
fn run_directories(home: &Path) -> Vec<PathBuf> {
    let mut rows: Vec<_> = fs::read_dir(home.join("runs"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|v| v.path())
        .filter(|v| {
            v.is_dir() && !fs::symlink_metadata(v).is_ok_and(|m| m.file_type().is_symlink())
        })
        .collect();
    rows.sort_by(|a, b| b.cmp(a));
    rows
}
fn run_identity(path: &Path) -> (String, String) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.rsplit_once("__")
        .map_or((name.to_string(), String::new()), |(stamp, id)| {
            (id.to_owned(), stamp.to_owned())
        })
}
pub fn ls(root: &Path) -> Value {
    let home = doctor::home(root);
    let directories = run_directories(&home);
    let rows: Vec<_> = directories.iter().take(25).map(|path| {
        let (actions,truncated) = read_actions(path);
        let (id,started_at) = run_identity(path);
        let changed = actions.iter().filter(|v|v["ok"]==true && v["changed"]==true).count();
        json!({"run_id":id,"started_at":started_at,"directory":path,"actions":actions.len(),"changed":changed,"undone":path.join("undo.jsonl").is_file(),"truncated":truncated,"detectors":actions.iter().map(|v|v["detector"].clone()).collect::<Vec<_>>(),"undo":if actions.is_empty(){Value::Null}else{json!({"argv":[root.join("3dp"),"doctor","undo",id]})}})
    }).collect();
    json!({"root":home,"runs":rows,"total":directories.len(),"note":"A run with 0 actions was a detect-only run; only a run with actions has anything to undo."})
}
fn find_run(root: &Path, identifier: &str) -> Result<PathBuf, FixFailure> {
    let home = doctor::home(root);
    let directories = run_directories(&home);
    if identifier == "latest" {
        return directories
            .into_iter()
            .find(|v| v.join("actions.jsonl").is_file())
            .ok_or_else(|| {
                let mut error = fail(
                    "refused_unsafe",
                    "No run under .doctor/runs/ recorded an action, so there is nothing to undo.",
                    2,
                );
                error.field = Some("RUN-ID".to_owned());
                error
            });
    }
    directories
        .into_iter()
        .find(|v| {
            let name = v.file_name().unwrap_or_default().to_string_lossy();
            name == identifier || name.ends_with(&format!("__{identifier}"))
        })
        .ok_or_else(|| {
            let mut error = fail(
                "refused_unsafe",
                format!("No doctor run is called {identifier:?}."),
                2,
            );
            error.field = Some("RUN-ID".to_owned());
            error
        })
}
fn valid_vendor_undo(root: &Path, argv: &[String]) -> bool {
    let Some(name) = marketplace(root) else {
        return false;
    };
    let manifest = fs::read(root.join("plugin/.claude-plugin/plugin.json"))
        .ok()
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok());
    let plugin = manifest
        .as_ref()
        .and_then(|v| v["name"].as_str())
        .unwrap_or("");
    let wanted = format!("{plugin}@{name}");
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["claude" | "codex", "plugin", "marketplace", "remove", value] => *value == name,
        ["claude", "plugin", "uninstall", value] | ["codex", "plugin", "remove", value] => {
            *value == wanted
        }
        _ => false,
    }
}
fn undo_action(root: &Path, run_dir: &Path, row: &Value, dry_run: bool) -> Value {
    let inverse = &row["inverse"];
    let op = inverse["op"].as_str().unwrap_or("none");
    let mut base = json!({"seq":row["seq"],"op":row["op"],"inverse_op":op,"path":row["path"],"detector":row["detector"]});
    let mut outcome = |status: &str, note: String| {
        base["status"] = json!(status);
        base["note"] = json!(note);
        base.clone()
    };
    if row["ok"] != true || row["changed"] != true || op == "none" {
        return outcome(
            "nothing_to_undo",
            "the action changed nothing, so its inverse is a no-op.".to_owned(),
        );
    }
    if op == "rmdir" {
        let Some(raw) = inverse["path"].as_str() else {
            return outcome("refused", "no directory path was recorded".to_owned());
        };
        let path = PathBuf::from(raw);
        let plan = Plan {
            detector: row["detector"].as_str().unwrap_or("").to_owned(),
            op: "mkdir",
            path: Some(path.clone()),
            argv: vec![],
            inverse_argv: vec![],
            reason: String::new(),
            target_under: None,
        };
        if !write_scope(root, &path, &plan) || !safe_parent(&path) {
            return outcome(
                "refused",
                format!("{raw} is outside this build's declared project directory scope"),
            );
        }
        let current = state(&path);
        if current["kind"] == "absent" {
            return outcome("already", format!("{raw} is already gone."));
        }
        if current["kind"] != "directory" {
            return outcome(
                "refused",
                format!(
                    "{raw} is a {} now, not the directory this run created.",
                    current["kind"]
                ),
            );
        }
        if let Some(entries) = current["entries"].as_array()
            && !entries.is_empty()
        {
            let mut result = outcome(
                "refused",
                format!(
                    "{raw} is not empty — {} entry/entries; the doctor removes only an empty directory it created.",
                    entries.len()
                ),
            );
            result["blocked_by"] = json!(entries.iter().take(20).collect::<Vec<_>>());
            return result;
        }
        if dry_run {
            return outcome(
                "would_undo",
                format!("would remove the empty directory {raw}."),
            );
        }
        return match fs::remove_dir(&path) {
            Ok(()) => outcome("undone", format!("removed the empty directory {raw}.")),
            Err(error) => outcome("failed", error.to_string()),
        };
    }
    if op == "restore_link" {
        let (Some(source), Some(destination), Some(target)) = (
            inverse["from"].as_str(),
            inverse["path"].as_str(),
            inverse["target"].as_str(),
        ) else {
            return outcome(
                "refused",
                "the inverse does not name the retained link, destination and target".to_owned(),
            );
        };
        let (source, destination, target) = (
            PathBuf::from(source),
            PathBuf::from(destination),
            PathBuf::from(target),
        );
        let backup_root = run_dir.join("backups");
        let plan = Plan {
            detector: "skills.link.stray".to_owned(),
            op: "quarantine_link",
            path: Some(destination.clone()),
            argv: vec![],
            inverse_argv: vec![],
            reason: String::new(),
            target_under: Some(root.join("plugin/skills")),
        };
        if !source.starts_with(&backup_root)
            || !write_scope(root, &destination, &plan)
            || !target.starts_with(root.join("plugin/skills"))
            || !safe_parent(&destination)
        {
            return outcome(
                "refused",
                "the saved link inverse crosses an undeclared path".to_owned(),
            );
        }
        let back = state(&destination);
        if back["kind"] == "symlink" && back["target"] == target.display().to_string() {
            return outcome(
                "already",
                format!("{} is already the link it was.", destination.display()),
            );
        }
        if back["kind"] != "absent" {
            return outcome(
                "refused",
                format!(
                    "{} exists again; the doctor never replaces it.",
                    destination.display()
                ),
            );
        }
        let kept = state(&source);
        if kept["kind"] != "symlink" || kept["target"] != target.display().to_string() {
            return outcome(
                "failed",
                format!(
                    "the quarantined link at {} changed or disappeared.",
                    source.display()
                ),
            );
        }
        if dry_run {
            return outcome(
                "would_undo",
                format!(
                    "would move {} back to {}.",
                    source.display(),
                    destination.display()
                ),
            );
        }
        return match publish_no_replace(&source, &destination) {
            Ok(()) if state(&destination)["target"] == target.display().to_string() => outcome(
                "undone",
                format!("the original link is back at {}.", destination.display()),
            ),
            Ok(()) => outcome(
                "failed",
                format!(
                    "{} came back with a different target.",
                    destination.display()
                ),
            ),
            Err(error) => outcome("failed", error.to_string()),
        };
    }
    if op == "vendor_unregister" {
        let argv: Vec<String> = inverse["argv"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if !valid_vendor_undo(root, &argv) {
            return outcome(
                "refused",
                "inverse vendor command is outside this build's allow-list".to_owned(),
            );
        }
        if dry_run {
            return outcome("would_undo", format!("would run `{}`.", argv.join(" ")));
        }
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        let result = doctor::probe(Path::new(&argv[0]), &args, Duration::from_secs(180));
        return if result["exit"] == 0 {
            outcome("undone", format!("`{}` exited 0.", argv.join(" ")))
        } else {
            outcome(
                "failed",
                format!(
                    "`{}` exited {}: {}",
                    argv.join(" "),
                    result["exit"],
                    result["stderr"]
                ),
            )
        };
    }
    outcome(
        "refused",
        format!("{op:?} is not an inverse this build knows how to replay."),
    )
}
pub fn undo(root: &Path, identifier: &str, dry_run: bool) -> Result<ResultData, FixFailure> {
    let directory = find_run(root, identifier)?;
    let (actions, truncated) = read_actions(&directory);
    if actions.is_empty() {
        let mut error = fail(
            "refused_unsafe",
            format!(
                "{} recorded no action, so there is nothing to undo.",
                directory.display()
            ),
            2,
        );
        error.field = Some("RUN-ID".to_owned());
        return Err(error);
    }
    let outcomes: Vec<_> = actions
        .iter()
        .rev()
        .map(|row| undo_action(root, &directory, row, dry_run))
        .collect();
    let mut counts = BTreeMap::new();
    for row in &outcomes {
        *counts
            .entry(row["status"].as_str().unwrap_or("failed").to_owned())
            .or_insert(0usize) += 1;
    }
    let (id, _) = run_identity(&directory);
    let mut payload = json!({"run":{"id":id,"directory":directory},"undo":{"dry_run":dry_run,"actions":actions.len(),"outcomes":outcomes,"counts":counts,"truncated":truncated}});
    if !dry_run {
        let record = directory.join("undo.jsonl");
        append_line(&record, &payload["undo"])
            .map_err(|error| fail("refused_unsafe", error.to_string(), 2))?;
        payload["undo"]["record"] = json!(record);
    }
    let code = if outcomes
        .iter()
        .any(|v| matches!(v["status"].as_str(), Some("refused" | "failed")))
    {
        2
    } else {
        0
    };
    Ok(ResultData {
        payload,
        exit_code: code,
    })
}
