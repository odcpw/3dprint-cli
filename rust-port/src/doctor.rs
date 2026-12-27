//! Read-only machine, checkout and agent diagnostics. No detector writes or dispatches a print.

use crate::machine::MachineContext;
use crate::{
    docs_authorisation, docs_brief, docs_cad, docs_machine, docs_other, docs_slice,
    skillcheck_native,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct DoctorFailure {
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
    pub field: Option<String>,
    pub exit_code: i32,
}
fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> DoctorFailure {
    DoctorFailure {
        code,
        message: message.into(),
        hint: None,
        field: None,
        exit_code,
    }
}
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub only: Option<String>,
    pub depth: Depth,
    pub online: bool,
    pub project: Option<PathBuf>,
    pub explain: Option<String>,
    pub no_artifacts: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Depth {
    Quick,
    #[default]
    Normal,
    Deep,
}
impl Depth {
    fn text(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Normal => "normal",
            Self::Deep => "deep",
        }
    }
    fn accepts(self, cost: &str) -> bool {
        match self {
            Self::Quick => cost == "cheap",
            Self::Normal => cost != "deep",
            Self::Deep => true,
        }
    }
}
#[derive(Debug)]
pub struct Run {
    pub payload: Value,
    pub exit_code: i32,
}

pub(crate) fn home(root: &Path) -> PathBuf {
    std::env::var_os("THREEDP_DOCTOR_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".doctor"))
}
fn source_inventory() -> Value {
    let data: Value = serde_json::from_str(include_str!("../spec/doctor-inventory.json"))
        .expect("checked reference inventory");
    data["doctor"].clone()
}
fn template<'a>(baseline: &'a [Value], id: &str) -> Option<&'a Value> {
    baseline.iter().find(|row| row["id"] == id)
}
fn dynamic_machine(root: &Path, baseline: &[Value], found: &mut Vec<Value>) {
    let machine = MachineContext::from_process(root);
    if let Ok(profile) = machine.load(None) {
        for (kind, severity) in [("interpreters", 0), ("engines", 0), ("resources", 1)] {
            if let Some(entries) = profile.get(kind).and_then(toml::Value::as_table) {
                for name in entries.keys() {
                    let id = format!("machine.{kind}.{name}");
                    if let Some(existing) = template(baseline, &id) {
                        found.push(existing.clone());
                    } else {
                        found.push(json!({"id":id,"group":"machine","severity":severity,"severity_label":if severity == 0 {"blocker"} else {"warn"},"question":format!("the declared {kind} role {name:?} resolves to an existing path"),"cost":"cheap","online_required":false,"needs_project":false,"fixable":false,"write_paths":[],"fix_blocked_by":"An absent engine or interpreter belongs to its installer and machine profile."}));
                    }
                }
            }
        }
    }
}
fn dynamic_skills(root: &Path, baseline: &[Value], found: &mut Vec<Value>) {
    if let Ok(entries) = fs::read_dir(root.join("plugin/skills")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.join("SKILL.md").is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = format!("skills.structural.{name}");
            if let Some(existing) = template(baseline, &id) {
                found.push(existing.clone());
            } else {
                found.push(json!({"id":id,"group":"skills","severity":1,"severity_label":"warn","question":format!("{name} passes the repository skill checker"),"cost":"normal","online_required":false,"needs_project":false,"fixable":false,"write_paths":[],"fix_blocked_by":"The doctor does not rewrite a skill."}));
            }
        }
    }
}
/// Discovery includes every detector that could run, even those skipped by the current depth.
pub fn inventory(root: &Path) -> Value {
    let mut data = source_inventory();
    let baseline: Vec<Value> = data["detectors"].as_array().cloned().unwrap_or_default();
    let mut rows: Vec<Value> = baseline
        .iter()
        .filter(|row| {
            let id = row["id"].as_str().unwrap_or("");
            !((id.starts_with("machine.") && id != "machine.profile")
                || id.starts_with("skills.structural."))
        })
        .cloned()
        .collect();
    dynamic_machine(root, &baseline, &mut rows);
    dynamic_skills(root, &baseline, &mut rows);
    for row in &mut rows {
        match row["id"].as_str() {
            Some("env.python") => {
                row["question"] = json!(
                    "Python for the retained Blender, KiCad and mesh engine scripts is available"
                );
                row["fix_blocked_by"] = json!(
                    "External engine runtimes are installed separately from the Rust conductor."
                );
            }
            Some("repo.contract") => {
                row["question"] = json!(
                    "the installed 3dp entry point emits the required success and error envelopes"
                );
            }
            _ => {}
        }
    }
    let groups = [
        "env", "machine", "kicad", "cad", "slicer", "skills", "plugin", "project",
        "printer", "repo",
    ];
    rows.sort_by_key(|row| {
        (
            groups
                .iter()
                .position(|g| row["group"] == *g)
                .unwrap_or(usize::MAX),
            row["id"].as_str().unwrap_or("").to_owned(),
        )
    });
    data["detectors"] = json!(rows);
    data["groups"] = json!(
        groups
            .iter()
            .filter(|group| rows.iter().any(|row| row["group"] == **group))
            .collect::<Vec<_>>()
    );
    data["robot_docs"] = json!(root.join("docs/DOCTOR_ROBOT.md"));
    data
}
fn select(only: Option<&str>, rows: &[Value]) -> Result<Option<BTreeSet<String>>, DoctorFailure> {
    let Some(raw) = only else {
        return Ok(None);
    };
    let groups: HashSet<&str> = rows
        .iter()
        .filter_map(|row| row["group"].as_str())
        .collect();
    let mut selected = BTreeSet::new();
    let mut unknown = Vec::new();
    for token in raw
        .replace(' ', ",")
        .split(',')
        .filter(|token| !token.is_empty())
    {
        let matched: Vec<_> = rows
            .iter()
            .filter_map(|row| row["id"].as_str())
            .filter(|id| {
                groups.contains(token) && id.starts_with(&format!("{token}."))
                    || *id == token
                    || id.starts_with(&format!("{token}."))
            })
            .collect();
        if matched.is_empty() {
            unknown.push(token.to_owned());
        } else {
            selected.extend(matched.into_iter().map(str::to_owned));
        }
    }
    if !unknown.is_empty() {
        let mut error = fail(
            "invalid_arguments",
            format!(
                "--only names nothing this build knows: {}",
                unknown.join(", ")
            ),
            2,
        );
        error.field = Some("--only".to_owned());
        error.hint = Some(format!(
            "Give a group, detector id or id prefix. Groups: {}",
            groups
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        return Err(error);
    }
    Ok(Some(selected))
}
fn utc() -> String {
    let epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse::<i64>().ok());
    let date = epoch
        .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
        .unwrap_or_else(Utc::now);
    date.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
fn identity(root: &Path) -> Value {
    let head = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "rev-parse", "HEAD"])
        .output()
        .ok()
        .and_then(|result| String::from_utf8(result.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "no-git".to_owned());
    let started = utc();
    let hash = Sha256::digest(format!("{head}{started}").as_bytes());
    let id: String = hash[..3].iter().map(|b| format!("{b:02x}")).collect();
    json!({"id":id,"git_head":head,"started_at":started,"directory_name":format!("{}__{id}",started.replace(':',"-"))})
}
fn skip_reason(
    row: &Value,
    options: &Options,
    selected: Option<&BTreeSet<String>>,
) -> Option<String> {
    let id = row["id"].as_str().unwrap_or("");
    if selected.is_some_and(|s| !s.contains(id)) {
        return Some("not selected by --only".to_owned());
    }
    let cost = row["cost"].as_str().unwrap_or("cheap");
    if !options.depth.accepts(cost) {
        return Some(if cost == "deep" {
            "needs --deep (cost deep)".to_owned()
        } else {
            format!("skipped by --quick (cost {cost})")
        });
    }
    if row["online_required"] == true && !options.online {
        return Some("needs --online".to_owned());
    }
    if row["needs_project"] == true && options.project.is_none() {
        return Some("needs --project PATH".to_owned());
    }
    None
}
fn manual(id: &str, text: &str, reason: &str, path: Option<&Path>, root: &Path) -> Value {
    let mut data = json!({"kind":"manual","text":text,"reason":reason,"see":{"kind":"command","argv":[root.join("3dp"),"doctor","--explain",id],"text":"Read the full evidence for this finding."}});
    if let Some(path) = path {
        data["path"] = json!(path);
    }
    data
}
fn pass(summary: impl Into<String>, evidence: Value) -> Value {
    json!({"status":"pass","summary":summary.into(),"evidence":evidence})
}
pub(crate) fn probe(binary: &Path, args: &[&str], timeout: Duration) -> Value {
    let argv: Vec<String> = std::iter::once(binary.display().to_string())
        .chain(args.iter().map(|s| (*s).to_owned()))
        .collect();
    let child = Command::new(binary)
        .args(args)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        return json!({"argv":argv,"exit":null,"stdout":"","stderr":"","failure":child.err().map(|e|e.to_string())});
    };
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(8192).read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).trim().to_owned()
    });
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(8192).read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).trim().to_owned()
    });
    let until = Instant::now() + timeout;
    let (exit, failure) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status.code(), None),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break (
                    None,
                    Some(format!("timed out after {}s", timeout.as_secs())),
                );
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break (None, Some(error.to_string()));
            }
        }
    };
    json!({"argv":argv,"exit":exit,"stdout":output.join().unwrap_or_default(),"stderr":errors.join().unwrap_or_default(),"failure":failure})
}
fn external_python(machine: &MachineContext, name: &str) -> Option<PathBuf> {
    machine
        .resolve("interpreters", name, None, false)
        .ok()
        .flatten()
}
fn external_engine(machine: &MachineContext, name: &str, fallback: &str) -> Option<PathBuf> {
    machine
        .resolve("engines", name, None, false)
        .ok()
        .flatten()
        .or_else(|| machine.present(fallback))
}
fn hdd_root(machine: &MachineContext) -> Option<PathBuf> {
    machine
        .load(None)
        .ok()
        .and_then(|v| {
            v.get("resources")?
                .get("hdd")?
                .get("paths")?
                .as_array()?
                .first()?
                .as_str()
                .map(PathBuf::from)
        })
}
fn json_file(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
fn toml_file(path: &Path) -> Option<Value> {
    serde_json::to_value(toml::from_str::<toml::Value>(&fs::read_to_string(path).ok()?).ok()?).ok()
}
fn user_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default()
}
fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".codex"))
}
fn plugin_names(root: &Path) -> Option<(String, String)> {
    let data = json_file(&root.join(".claude-plugin/marketplace.json"))?;
    Some((
        data["name"].as_str()?.to_owned(),
        data["plugins"].as_array()?.first()?["name"]
            .as_str()?
            .to_owned(),
    ))
}
fn plugin_cache(root: &Path, agent: &str) -> Option<PathBuf> {
    let (marketplace, plugin) = plugin_names(root)?;
    let manifest = json_file(&root.join(format!("plugin/.{agent}-plugin/plugin.json")))?;
    let version = manifest["version"].as_str()?;
    let base = if agent == "claude" {
        user_home().join(".claude/plugins/cache")
    } else {
        codex_home().join("plugins/cache")
    };
    Some(base.join(marketplace).join(plugin).join(version))
}
fn installed(root: &Path, agent: &str) -> bool {
    let Some((marketplace, plugin)) = plugin_names(root) else {
        return false;
    };
    let wanted = format!("{plugin}@{marketplace}");
    let home = user_home();
    if agent == "claude" {
        let Some(data) = json_file(&home.join(".claude/plugins/installed_plugins.json")) else {
            return false;
        };
        (data["plugins"].get(&wanted).is_some() || data["plugins"].get(&plugin).is_some())
            && plugin_cache(root, agent).is_some_and(|path| path.is_dir())
    } else {
        let codex = codex_home();
        let Some(config) = toml_file(&codex.join("config.toml")) else {
            return false;
        };
        config["plugins"].get(&wanted).and_then(|entry| entry["enabled"].as_bool()) == Some(true)
            && plugin_cache(root, agent).is_some_and(|path| path.is_dir())
    }
}
fn failing(
    id: &str,
    title: impl Into<String>,
    detail: impl Into<String>,
    impact: impl Into<String>,
    evidence: Value,
    root: &Path,
) -> Value {
    json!({"status":"fail","summary":title.into(),"detail":detail.into(),"impact":impact.into(),"evidence":evidence,"confidence":1.0,"remedy":manual(id,"Inspect the evidence and correct the named path or configuration.","Doctor does not change this resource.",None,root)})
}
fn validate_document(path: &Path, schema: &str) -> Result<Value, String> {
    let (actual, gates, unresolved) = match schema {
        "3dp/brief/1" => {
            let r = docs_brief::validate(path, true).map_err(|e| e.message)?;
            (schema.to_owned(), r.gates, r.unresolved)
        }
        "3dp/cad-part/1" => {
            let r = docs_cad::validate(path, true).map_err(|e| e.message)?;
            (schema.to_owned(), r.gates, r.unresolved)
        }
        "3dp/slice-bundle/1" => {
            let r = docs_slice::validate(path, true).map_err(|e| e.message)?;
            (schema.to_owned(), r.gates, r.unresolved)
        }
        "3dp/print-authorisation/1" => {
            let r = docs_authorisation::validate(path, true).map_err(|e| e.message)?;
            (schema.to_owned(), r.gates, r.unresolved)
        }
        "3dp/machine-command/1" => {
            let r = docs_machine::validate(path, true).map_err(|e| e.message)?;
            (schema.to_owned(), r.gates, r.unresolved)
        }
        _ => {
            let r = docs_other::validate(path, true).map_err(|e| e.message)?;
            (r.schema.to_owned(), r.gates, r.unresolved)
        }
    };
    let unmet: Vec<_> = gates
        .iter()
        .filter(|g| g["ok"] != true)
        .filter_map(|g| g["id"].as_str())
        .collect();
    Ok(
        json!({"path":path,"ok":actual==schema && unmet.is_empty() && unresolved.is_empty(),"schema":actual,"expected":schema,"gates_unmet":unmet,"artifacts_unresolved":unresolved}),
    )
}
fn project_documents(project: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut result = Vec::new();
    let brief = project.join("brief/brief.md");
    if brief.is_file() {
        result.push((brief, "3dp/brief/1"));
    }
    for (directory, suffix, schema) in [
        ("cad", ".cad-part.json", "3dp/cad-part/1"),
        ("qa/measurement", ".json", "3dp/measurement/1"),
        ("qa/machine-command", ".json", "3dp/machine-command/1"),
    ] {
        if let Ok(entries) = fs::read_dir(project.join(directory)) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().ends_with(suffix))
                {
                    result.push((path, schema));
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(project.join("print")) {
        for entry in entries.flatten() {
            let directory = entry.path();
            if !directory.is_dir() {
                continue;
            }
            for (name, schema) in [
                ("summary.json", "3dp/slice-bundle/1"),
                ("authorisation.json", "3dp/print-authorisation/1"),
            ] {
                let path = directory.join(name);
                if path.is_file() {
                    result.push((path, schema));
                }
            }
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    result
}
fn previous_qidi_digest(root: &Path) -> Option<String> {
    let runs = home(root).join("runs");
    let mut directories: Vec<_> = fs::read_dir(runs)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    directories.sort();
    directories.reverse();
    for directory in directories {
        let Some(data) = json_file(&directory.join("report.json")) else {
            continue;
        };
        for row in data["detectors"].as_array().into_iter().flatten() {
            if row["id"] == "slicer.qidi.digest"
                && let Some(sha) = row["evidence"]["sha256"].as_str()
            {
                return Some(sha.to_owned());
            }
        }
    }
    None
}
fn qidi_binary(declared: &Path) -> Result<PathBuf, String> {
    let bytes = fs::metadata(declared).map_err(|e| e.to_string())?.len();
    if bytes > 1024 * 1024 {
        return Ok(declared.to_path_buf());
    }
    if declared
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        let dll = declared.with_file_name("QIDIStudio.dll");
        return dll
            .is_file()
            .then_some(dll)
            .ok_or_else(|| "Small Windows launcher has no QIDIStudio.dll beside it".to_owned());
    }
    let parent = declared
        .parent()
        .ok_or("QIDI engine has no parent directory")?;
    let mut candidates: Vec<_> = fs::read_dir(parent)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("AppImage"))
                && p.metadata().is_ok_and(|m| m.len() > 1024 * 1024)
        })
        .collect();
    candidates.sort_by_key(|p| std::cmp::Reverse(p.metadata().map(|m| m.len()).unwrap_or(0)));
    candidates.into_iter().next().ok_or_else(|| {
        "The declared QIDI path is a wrapper without a real AppImage beside it".to_owned()
    })
}
fn printer_info(address: SocketAddr) -> Result<(u16, Value), String> {
    let mut stream =
        TcpStream::connect_timeout(&address, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    stream.write_all(format!("GET /server/info HTTP/1.1\r\nHost: {address}\r\nUser-Agent: 3dp-doctor/1 (read-only)\r\nConnection: close\r\n\r\n").as_bytes()).map_err(|e|e.to_string())?;
    let mut bytes = Vec::new();
    stream
        .take(8192)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("Moonraker reply has no HTTP body")?;
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("Moonraker reply has no HTTP status")?;
    let data = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
    Ok((status, data))
}
fn check(row: &Value, root: &Path, machine: &MachineContext, options: &Options) -> Value {
    let id = row["id"].as_str().unwrap_or("");
    match id {
        "machine.profile" => {
            let path = machine.profile_path(None);
            let mut evidence = json!({
                "profile": path,
                "resolved_profile": path.canonicalize().ok(),
                "symlink": path.is_symlink(),
                "selected_host": machine.hostname(),
            });
            match machine.load(None) {
                Ok(data) => {
                    let host = data.get("host").and_then(toml::Value::as_str);
                    evidence["host"] = json!(host);
                    evidence["recorded"] = json!(data.get("recorded").and_then(toml::Value::as_str));
                    pass(format!("{}: {}", path.display(), host.unwrap_or("unknown")), evidence)
                }
                Err(error) => {
                    evidence["host"] = json!(machine.hostname());
                    evidence["error_code"] = json!(error.code);
                    let mut failure = failing(
                        id,
                        format!("This machine has no usable profile at {}", path.display()),
                        error.message,
                        "Profile-backed engine lookup is unavailable.",
                        evidence,
                        root,
                    );
                    failure["remedy"]["text"] = json!(error.hint);
                    failure
                }
            }
        }
        "env.hdd_mount" => {
            let Some(hdd) = hdd_root(machine) else {
                return json!({"status":"skip","summary":"no optional large-file volume is configured"});
            };
            let mounted = is_mount(&hdd);
            if mounted {
                pass(
                    format!("{} is a mountpoint", hdd.display()),
                    json!({"path":hdd,"exists":true,"mountpoint":true}),
                )
            } else {
                failing(
                    id,
                    format!(
                        "{} is not a mounted filesystem on this machine",
                        hdd.display()
                    ),
                    "The large-file volume is unavailable; a plain directory at that path would write to the system disk.",
                    "Weights, generated meshes and caches on that volume are unreachable.",
                    json!({"path":hdd,"exists":hdd.exists(),"mountpoint":false}),
                    root,
                )
            }
        }
        "env.disk_job" => {
            let hdd = hdd_root(machine);
            let fallback = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from)
                .unwrap_or_else(|| root.to_path_buf());
            let measured = hdd.as_ref().filter(|path| path.is_dir()).unwrap_or(&fallback);
            match crate::engine::available_bytes(measured) {
                Ok(free) if free >= 2 * 1024_u64.pow(3) => pass(
                    format!(
                        "{:.1} GiB free on {}",
                        free as f64 / 1024_f64.powi(3),
                        measured.display()
                    ),
                    json!({"free_bytes":free,"free_gib":(free as f64 / 1024_f64.powi(3) * 10.0).round()/10.0,"measured":measured}),
                ),
                Ok(free) => failing(
                    id,
                    format!(
                        "Only {:.1} GiB free on {}",
                        free as f64 / 1024_f64.powi(3),
                        measured.display()
                    ),
                    "A job wants at least 2 GiB for append-only attempts.",
                    "Generation or slicing may fail part-way.",
                    json!({"free_bytes":free,"floor_gib":2,"measured":measured}),
                    root,
                ),
                Err(error) => failing(
                    id,
                    "Free space could not be measured",
                    error.to_string(),
                    "A job may fail on a full volume.",
                    json!({"measured":measured}),
                    root,
                ),
            }
        }
        "env.systemd_run" => {
            if cfg!(windows) {
                pass(
                    "Windows Job Object runner is available",
                    json!({"runner":"windows_job_object"}),
                )
            } else if let Some(path) = machine.present("systemd-run") {
                let manager = machine.present("systemctl").map(|ctl| {
                    probe(
                        &ctl,
                        &["--user", "is-system-running"],
                        Duration::from_secs(5),
                    )
                });
                let state = manager
                    .as_ref()
                    .and_then(|v| v["stdout"].as_str())
                    .unwrap_or("unknown")
                    .trim();
                if manager
                    .as_ref()
                    .and_then(|v| v["exit"].as_i64())
                    .is_some_and(|code| code == 0 || code == 1)
                    && !matches!(state, "offline" | "unknown" | "")
                {
                    pass(
                        format!("systemd-run at {}; user manager {state}", path.display()),
                        json!({"binary":path,"user_manager":state}),
                    )
                } else {
                    failing(
                        id,
                        format!("The systemd user manager is {state:?}"),
                        "A transient user scope cannot start without a running manager.",
                        "Engines fail before executing.",
                        json!({"binary":path,"user_manager":state,"probe":manager}),
                        root,
                    )
                }
            } else {
                failing(
                    id,
                    "systemd-run is not installed",
                    "Bounded engines need a user scope.",
                    "Every engine verb refuses at exit 3.",
                    json!({"binary":null,"path_searched":"PATH"}),
                    root,
                )
            }
        }
        "env.python" => {
            let interpreter = machine.present(if cfg!(windows) { "python" } else { "python3" });
            if let Some(path) = interpreter {
                pass(
                    format!(
                        "External Python integration interpreter at {}",
                        path.display()
                    ),
                    json!({"executable":path}),
                )
            } else {
                failing(
                    id,
                    "Python integration interpreter is unavailable",
                    "Blender and KiCad scripts still use their external Python engines.",
                    "Engine integration scripts cannot run.",
                    json!({"executable":null}),
                    root,
                )
            }
        }
        "kicad.cli" => {
            let Some(binary) = external_engine(machine, "kicad_cli", "kicad-cli") else {
                return failing(
                    id,
                    "kicad-cli is unavailable",
                    "KiCad CLI produces the board export pair.",
                    "Board handoff cannot produce exports.",
                    json!({"binary":null}),
                    root,
                );
            };
            let result = probe(&binary, &["version"], Duration::from_secs(20));
            let version = result["stdout"]
                .as_str()
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .trim();
            if result["exit"] == 0 && !version.is_empty() {
                pass(
                    format!("kicad-cli {version} at {}", binary.display()),
                    json!({"binary":binary,"version":version}),
                )
            } else {
                failing(
                    id,
                    format!("kicad-cli at {} did not answer version", binary.display()),
                    "Its version cannot be recorded with a board export.",
                    "Board exports are unverifiable.",
                    json!({"binary":binary,"probe":result}),
                    root,
                )
            }
        }
        "kicad.gui" => {
            if let Some(binary) = external_engine(machine, "kicad_gui", "kicad") {
                pass(
                    format!("kicad at {}", binary.display()),
                    json!({"binary":binary}),
                )
            } else {
                failing(
                    id,
                    "The KiCad GUI is not installed",
                    "A human must review the board elsewhere.",
                    "Human board review moves to another machine.",
                    json!({"binary":null}),
                    root,
                )
            }
        }
        "kicad.pcbnew" | "cad.venv" => {
            let (role, module, expression, seconds) = if id == "cad.venv" {
                (
                    "cad",
                    "build123d",
                    "import build123d; print(build123d.__version__)",
                    120,
                )
            } else {
                (
                    "pcb",
                    "pcbnew",
                    "import pcbnew; print(pcbnew.GetBuildVersion())",
                    60,
                )
            };
            if role == "cad"
                && machine.candidates("interpreters", role, None)
                    .is_ok_and(|(paths, _)| paths.is_empty())
            {
                return json!({"status":"skip","summary":"No optional build123d interpreter declared."});
            }
            let Some(python) = external_python(machine, role) else {
                return failing(
                    id,
                    format!("No interpreter on this host declares {module}"),
                    machine
                        .describe_missing("interpreters", role, None)
                        .unwrap_or_default(),
                    format!("The {module} integration cannot run."),
                    json!({"profile":machine.profile_path(None)}),
                    root,
                );
            };
            let result = probe(
                &python,
                &["-B", "-c", expression],
                Duration::from_secs(seconds),
            );
            if result["exit"] == 0 {
                pass(
                    format!(
                        "{module} {} via {}",
                        result["stdout"].as_str().unwrap_or("").trim(),
                        python.display()
                    ),
                    json!({"interpreter":python,"version":result["stdout"],"wx_assert_on_stderr":id=="kicad.pcbnew" && result["stderr"].as_str().unwrap_or("").contains("No enum choices defined")}),
                )
            } else {
                failing(
                    id,
                    format!("{} cannot import {module}", python.display()),
                    format!("Interpreter exit: {}", result["exit"]),
                    format!("The {module} integration cannot run."),
                    json!({"interpreter":python,"probe":result}),
                    root,
                )
            }
        }
        "slicer.qidi.wrapper" => {
            let wrappers = [
                root.join("kernel/slice-q2.sh"),
                root.join("kernel/slice-q2-prusa.sh"),
            ];
            let missing: Vec<_> = wrappers.iter().filter(|p| !p.is_file()).collect();
            if !missing.is_empty() {
                return failing(
                    id,
                    "A slicing wrapper is missing",
                    "This checkout lacks a required wrapper.",
                    "One slicing route is unavailable.",
                    json!({"missing":missing}),
                    root,
                );
            }
            let Some(app) = external_engine(machine, "qidi_studio", "qidi-studio") else {
                return failing(
                    id,
                    "QIDI Studio is unavailable",
                    "The declared QIDI engine path is absent.",
                    "QIDI slicing refuses at exit 3.",
                    json!({"wrappers":wrappers}),
                    root,
                );
            };
            let apprun = app.with_file_name("squashfs-root").join("AppRun");
            if app
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                || apprun.is_file()
            {
                pass(
                    format!("QIDI wrappers and engine present ({})", app.display()),
                    json!({"appimage":app,"apprun":apprun,"wrappers":wrappers}),
                )
            } else {
                failing(
                    id,
                    format!(
                        "{} is present but {} is missing",
                        app.display(),
                        apprun.display()
                    ),
                    "The QIDI wrapper runs the extracted AppRun.",
                    "QIDI slicing cannot start.",
                    json!({"appimage":app,"apprun":apprun}),
                    root,
                )
            }
        }
        "slicer.prusa" => {
            let Some(binary) = external_engine(machine, "prusa_slicer", "prusa-slicer") else {
                return failing(
                    id,
                    "PrusaSlicer is unavailable",
                    "No declared or PATH binary exists.",
                    "The Prusa route refuses at exit 3.",
                    json!({"binary":null}),
                    root,
                );
            };
            let result = probe(&binary, &["--help"], Duration::from_secs(30));
            let version = result["stdout"]
                .as_str()
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .trim();
            if version.starts_with("PrusaSlicer-") {
                pass(
                    format!("{version} at {}", binary.display()),
                    json!({"binary":binary,"version":version}),
                )
            } else {
                failing(
                    id,
                    format!("{} did not print a version banner", binary.display()),
                    "The slicer version cannot be bound to its output.",
                    "Prusa route evidence lacks a version.",
                    json!({"binary":binary,"probe":result}),
                    root,
                )
            }
        }
        "slicer.qidi.digest" => {
            let Some(declared) = external_engine(machine, "qidi_studio", "qidi-studio") else {
                return json!({"status":"skip","summary":"the QIDI AppImage is not on this machine"});
            };
            let target = match qidi_binary(&declared) {
                Ok(path) => path,
                Err(problem) => {
                    return failing(
                        id,
                        "The QIDI path is a wrapper with no binary behind it",
                        problem,
                        "Slicer identity cannot be recorded.",
                        json!({"declared":declared}),
                        root,
                    );
                }
            };
            let current = match crate::evidence::digest(&target) {
                Ok(sha) => sha,
                Err(error) => {
                    return failing(
                        id,
                        "The QIDI binary cannot be hashed",
                        error.to_string(),
                        "Slicer identity cannot be recorded.",
                        json!({"appimage":target}),
                        root,
                    );
                }
            };
            let bytes = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
            let sums = target.parent().unwrap().join("SHA256SUMS");
            let published = fs::read_to_string(&sums).ok().and_then(|text| {
                text.lines().find_map(|line| {
                    let mut words = line.split_whitespace();
                    let sha = words.next()?;
                    let name = words.next()?.trim_start_matches('*');
                    (name == target.file_name()?.to_str()?).then(|| sha.to_owned())
                })
            });
            let baseline = published.clone().or_else(|| previous_qidi_digest(root));
            if baseline.as_deref().is_some_and(|sha| sha != current) {
                failing(
                    id,
                    "The QIDI binary differs from the recorded digest",
                    "Slices from the earlier binary may no longer be reproducible.",
                    "Earlier slice evidence needs revalidation.",
                    json!({"sha256":current,"baseline":baseline,"baseline_source":if published.is_some(){"SHA256SUMS"}else{"last doctor run"},"appimage":target,"bytes":bytes}),
                    root,
                )
            } else {
                pass(
                    format!("sha256 {}… recorded for comparison", &current[..16]),
                    json!({"sha256":current,"baseline":baseline,"appimage":target,"bytes":bytes}),
                )
            }
        }
        _ if id.starts_with("plugin.") => {
            let Some((marketplace, plugin)) = plugin_names(root) else {
                return failing(
                    id,
                    "Plugin manifest is unreadable",
                    "The marketplace and plugin names cannot be discovered.",
                    "Bundle installation cannot be diagnosed.",
                    json!({"manifest":root.join(".claude-plugin/marketplace.json")}),
                    root,
                );
            };
            let wanted = format!("{plugin}@{marketplace}");
            let home = user_home();
            match id {
                "plugin.claude.marketplace" => {
                    let path = home.join(".claude/plugins/known_marketplaces.json");
                    let state = json_file(&path).unwrap_or(Value::Null);
                    if state.get(&marketplace).is_some() {
                        pass(
                            format!("claude knows marketplace {marketplace}"),
                            json!({"marketplace":marketplace,"state_file":path}),
                        )
                    } else {
                        failing(
                            id,
                            format!("claude has no marketplace named {marketplace:?}"),
                            "The bundle is not registered with Claude.",
                            "Its skills may be absent.",
                            json!({"state_file":path,"registration_command":["claude","plugin","marketplace","add",root]}),
                            root,
                        )
                    }
                }
                "plugin.claude.installed" => {
                    let path = home.join(".claude/plugins/installed_plugins.json");
                    let state = json_file(&path).unwrap_or(Value::Null);
                    let present = state["plugins"].get(&wanted).is_some()
                        || state["plugins"].get(&plugin).is_some();
                    if present {
                        pass(
                            format!("{wanted} is installed for claude"),
                            json!({"plugin":wanted,"state_file":path}),
                        )
                    } else {
                        failing(
                            id,
                            format!("{wanted} is not installed for claude"),
                            "The bundle's skills are unavailable through Claude.",
                            "Claude may use old manual registrations only.",
                            json!({"plugin":wanted,"state_file":path,"registration_command":["claude","plugin","install",wanted,"--yes"]}),
                            root,
                        )
                    }
                }
                "plugin.codex.marketplace" => {
                    let path = codex_home().join("config.toml");
                    let state = toml_file(&path).unwrap_or(Value::Null);
                    if state["marketplaces"].get(&marketplace).is_some() {
                        pass(
                            format!("codex knows marketplace {marketplace}"),
                            json!({"marketplace":marketplace,"state_file":path}),
                        )
                    } else {
                        failing(
                            id,
                            format!("codex has no marketplace named {marketplace:?}"),
                            "The bundle is not registered with Codex.",
                            "Its skills may be absent.",
                            json!({"state_file":path,"registration_command":["codex","plugin","marketplace","add",root]}),
                            root,
                        )
                    }
                }
                _ => {
                    let path = codex_home().join("config.toml");
                    let state = toml_file(&path).unwrap_or(Value::Null);
                    let entry = state["plugins"].get(&wanted).is_some();
                    let cache = plugin_cache(root, "codex").unwrap_or_else(|| codex_home().join("plugins/cache").join(&marketplace));
                    if entry && installed(root, "codex") {
                        pass(
                            format!("{wanted} is installed for codex and cached"),
                            json!({"plugin":wanted,"cache":cache}),
                        )
                    } else {
                        failing(
                            id,
                            format!("{wanted} is not installed for codex"),
                            "Codex requires both an installed plugin entry and a cached copy.",
                            "Codex may lack the bundled skills.",
                            json!({"plugin":wanted,"entry_present":entry,"cache_present":cache.is_dir(),"state_file":path,"cache_dir":cache,"registration_command":["codex","plugin","add",wanted]}),
                            root,
                        )
                    }
                }
            }
        }
        "skills.link.stray" => {
            let names: HashSet<String> = fs::read_dir(root.join("plugin/skills"))
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.path().join("SKILL.md").is_file())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            let mut links = Vec::new();
            for directory in [
                user_home().join(".claude/skills"),
                user_home().join(".agents/skills"),
            ] {
                if let Ok(entries) = fs::read_dir(directory) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if names.contains(&entry.file_name().to_string_lossy().into_owned())
                            && path.is_symlink()
                        {
                            links.push(json!({"link":path,"target":fs::canonicalize(&path).ok(),"into_this_repo":fs::canonicalize(&path).is_ok_and(|resolved|resolved.starts_with(root))}));
                        }
                    }
                }
            }
            let active = installed(root, "claude") || installed(root, "codex");
            if !active || links.is_empty() {
                pass(
                    format!(
                        "{} skill symlink(s); bundle installed: {active}",
                        links.len()
                    ),
                    json!({"installed":active,"links":links}),
                )
            } else {
                failing(
                    id,
                    format!(
                        "{} skill symlinks survive alongside the installed bundle",
                        links.len()
                    ),
                    "The plugin and manual links both expose these skills.",
                    "Skill discovery duplicates entries.",
                    json!({"installed":active,"links":links}),
                    root,
                )
            }
        }
        "project.base" => {
            let base = machine.project_base();
            if base.is_dir() {
                let projects: Vec<_> = fs::read_dir(&base)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                pass(
                    format!("{} holds {} project(s)", base.display(), projects.len()),
                    json!({"path":base,"exists":true,"projects":projects}),
                )
            } else {
                failing(
                    id,
                    format!(
                        "The engineered project root {} does not exist",
                        base.display()
                    ),
                    "Engineered project commands expect this directory.",
                    "Engineered project paths are unavailable.",
                    json!({"path":base,"exists":base.exists()}),
                    root,
                )
            }
        }
        "project.tree" => {
            let project = options.project.as_ref().unwrap();
            if !project.is_dir() {
                return failing(
                    id,
                    format!("--project {} is not a directory", project.display()),
                    "A project must exist before its layout can be inspected.",
                    "Engineered verbs refuse this project.",
                    json!({"path":project,"exists":project.exists()}),
                    root,
                );
            }
            let name = project.file_name().and_then(|v| v.to_str()).unwrap_or("");
            let flat = !name.is_empty()
                && name.len() <= 64
                && name.bytes().next().is_some_and(|v| v.is_ascii_lowercase())
                && name.bytes().all(|v| {
                    v.is_ascii_lowercase() || v.is_ascii_digit() || v == b'_' || v == b'-'
                });
            if !flat {
                return failing(
                    id,
                    format!("Project directory name {name:?} is not a flat-name"),
                    "Use a lowercase flat name beginning with a letter.",
                    "The name cannot be recorded as a CAD project identifier.",
                    json!({"name":name,"rule":"^[a-z][a-z0-9_-]{0,63}$"}),
                    root,
                );
            }
            let layout = ["brief", "cad", "output", "print", "qa"];
            let missing: Vec<_> = layout
                .iter()
                .filter(|name| !project.join(name).is_dir())
                .copied()
                .collect();
            let present: Vec<_> = layout
                .iter()
                .filter(|name| project.join(name).is_dir())
                .copied()
                .collect();
            if missing.is_empty() {
                pass(
                    format!("{name}: all 5 layout directories present"),
                    json!({"project":project,"present":present,"under_base":project.starts_with(machine.project_base())}),
                )
            } else {
                failing(
                    id,
                    format!(
                        "{name} is missing {} of 5 layout directories",
                        missing.len()
                    ),
                    format!("Missing: {}", missing.join(", ")),
                    "Skills may write into an unexpected location.",
                    json!({"project":project,"missing":missing,"present":present,"under_base":project.starts_with(machine.project_base())}),
                    root,
                )
            }
        }
        "project.docs" => {
            let project = options.project.as_ref().unwrap();
            if !project.is_dir() {
                return json!({"status":"skip","summary":format!("{} is not a directory",project.display())});
            }
            let mut checked = Vec::new();
            let mut bad = Vec::new();
            for (path, schema) in project_documents(project) {
                let report = validate_document(&path, schema).unwrap_or_else(
                    |error| json!({"path":path,"expected":schema,"ok":false,"error":error}),
                );
                if report["ok"] != true {
                    bad.push(report["path"].clone());
                }
                checked.push(report);
            }
            let name = project.file_name().unwrap_or_default().to_string_lossy();
            if bad.is_empty() {
                pass(
                    format!("{name}: {} document(s) valid", checked.len()),
                    json!({"project":project,"documents":checked}),
                )
            } else {
                failing(
                    id,
                    format!(
                        "{} of {} documents in {name} do not stand up",
                        bad.len(),
                        checked.len()
                    ),
                    format!("First invalid document: {}", bad[0]),
                    "A gate may read invalid evidence.",
                    json!({"project":project,"documents":checked,"bad":bad}),
                    root,
                )
            }
        }
        "printer.reach" => {
            let Some(url) = machine.environment.get("MOONRAKER_URL") else {
                return json!({"status":"skip","summary":"Set MOONRAKER_URL to the printer's HTTP base URL to enable this check."});
            };
            let address = match crate::operating::moonraker_address(url) {
                Ok(address) => address,
                Err(reason) => {
                    return failing(
                        id,
                        "MOONRAKER_URL is invalid",
                        reason,
                        "The doctor did not open a connection.",
                        json!({"contacted":false}),
                        root,
                    );
                }
            };
            let redacted = "<redacted>";
            match printer_info(address) {
                Ok((status, body)) if status < 400 => pass(
                    format!("Moonraker answered {status} at /server/info"),
                    json!({"url":redacted,"status":status,"contacted":true,"klippy_state":body["result"]["klippy_state"],"moonraker_version":body["result"]["moonraker_version"]}),
                ),
                Ok((status, _)) => failing(
                    id,
                    "The printer did not answer /server/info",
                    format!("Moonraker replied HTTP {status}."),
                    "No printer status can be read.",
                    json!({"url":redacted,"status":status,"contacted":true}),
                    root,
                ),
                Err(error) => failing(
                    id,
                    "The printer did not answer /server/info",
                    error.clone(),
                    "No printer status can be read.",
                    json!({"url":redacted,"endpoint":"/server/info","contacted":true,"error":error}),
                    root,
                ),
            }
        }
        "repo.contract" => {
            let binary = root.join("3dp");
            if !binary.is_file() {
                return failing(
                    id,
                    "3dp entry point is absent",
                    "This checkout cannot be invoked.",
                    "The envelope contract cannot be exercised.",
                    json!({"binary":binary}),
                    root,
                );
            };
            let success = probe(
                &binary,
                &["capabilities", "--json"],
                Duration::from_secs(20),
            );
            let invalid = probe(
                &binary,
                &["definitely-not-a-verb", "--json"],
                Duration::from_secs(20),
            );
            let parse = |v: &Value| {
                v["stdout"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
            };
            let a = parse(&success);
            let b = parse(&invalid);
            let sound = success["exit"] == 0
                && a.as_ref().is_some_and(|v| {
                    v["schema"] == "3dp/1" && v["ok"] == true && v["error"].is_null()
                })
                && invalid["exit"] == 2
                && b.as_ref().is_some_and(|v| {
                    v["schema"] == "3dp/1"
                        && v["ok"] == false
                        && v["error"].is_object()
                        && v["recovery"].is_array()
                });
            if sound {
                pass(
                    "3dp success and invalid-command envelopes are valid",
                    json!({"binary":binary,"checks":2}),
                )
            } else {
                failing(
                    id,
                    "3dp envelope self-check failed",
                    "Success or refusal did not produce the required single 3dp/1 object.",
                    "Machine callers may fail to parse the command.",
                    json!({"binary":binary,"success":success,"invalid":invalid}),
                    root,
                )
            }
        }
        _ if id.starts_with("skills.structural.") => {
            let name = id.trim_start_matches("skills.structural.");
            let directory = root.join("plugin/skills").join(name);
            let findings = skillcheck_native::check_skill(root, &directory, true);
            let errors: Vec<_> = findings.iter().filter(|f| f.level == "error").collect();
            let rows: Vec<_> = findings.iter().take(20).map(|f| json!({"check":f.check_id,"level":f.level,"path":f.path,"line":f.line,"message":f.message})).collect();
            if errors.is_empty() {
                pass(
                    format!("{name}: 0 errors under --strict"),
                    json!({"skill":name,"findings":findings.len(),"rows":rows}),
                )
            } else {
                let checks: BTreeSet<_> = errors.iter().map(|f| f.check_id.as_str()).collect();
                let first = errors[0];
                failing(
                    id,
                    format!(
                        "{name} fails {} structural check(s) under --strict: {}",
                        errors.len(),
                        checks.iter().copied().collect::<Vec<_>>().join(", ")
                    ),
                    format!(
                        "SKILL-STANDARD.md §11 is what makes a skill loadable and routable by both agents. First finding: {} at {}:{} — {}",
                        first.check_id, first.path, first.line, first.message
                    ),
                    "The skill may load with a broken reference, or route badly against its peers.",
                    json!({"skill":name,"errors":errors.len(),"checks":checks,"rows":rows,"directory":directory}),
                    root,
                )
            }
        }
        _ if id.starts_with("machine.") => {
            let words: Vec<_> = id.split('.').collect();
            if words.len() != 3 {
                return failing(
                    id,
                    "Invalid machine detector id",
                    id,
                    "Machine lookup cannot be completed.",
                    json!({"id":id}),
                    root,
                );
            }
            let (kind, name) = (words[1], words[2]);
            match machine.resolve(kind, name, None, false) {
                Ok(Some(path)) => pass(
                    format!("{kind}.{name} -> {}", path.display()),
                    json!({"resolved":path}),
                ),
                Ok(None) => failing(
                    id,
                    format!("{kind}.{name} has no path on this host"),
                    machine
                        .describe_missing(kind, name, None)
                        .unwrap_or_else(|_| "No candidate exists.".to_owned()),
                    "The engine or resource is unavailable.",
                    json!({"candidates":machine.candidates(kind,name,None).ok().map(|x|x.0),"profile":machine.profile_path(None)}),
                    root,
                ),
                Err(error) => failing(
                    id,
                    format!("{kind}.{name} cannot be resolved"),
                    error.message,
                    "The engine or resource is unavailable.",
                    json!({"profile":machine.profile_path(None)}),
                    root,
                ),
            }
        }
        _ => {
            let _ = options;
            failing(
                id,
                format!("Native {id} probe has not been ported"),
                "This detector needs its Rust implementation before cutover.",
                "The doctor cannot assert this condition yet.",
                json!({"id":id,"probe":"unimplemented"}),
                root,
            )
        }
    }
}
#[cfg(target_os = "linux")]
fn is_mount(path: &Path) -> bool {
    let Ok(candidate) = fs::canonicalize(path) else {
        return false;
    };
    fs::read_to_string("/proc/self/mountinfo").is_ok_and(|text| {
        text.lines().any(|line| {
            line.split_whitespace()
                .nth(4)
                .is_some_and(|mount| mount == candidate.to_string_lossy())
        })
    })
}
#[cfg(not(target_os = "linux"))]
fn is_mount(path: &Path) -> bool {
    path.is_dir()
}

pub fn run(root: &Path, options: &Options) -> Result<Run, DoctorFailure> {
    let inventory = inventory(root);
    let all = inventory["detectors"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let (detectors, selected): (Vec<Value>, Option<BTreeSet<String>>) =
        if let Some(id) = &options.explain {
            let Some(row) = all.iter().find(|row| row["id"] == *id) else {
                let mut error = fail(
                    "unknown_detector",
                    format!("No detector is called {id:?}."),
                    2,
                );
                error.field = Some("--explain".to_owned());
                error.hint = Some("Run 3dp doctor and read detectors[].id.".to_owned());
                return Err(error);
            };
            (vec![row.clone()], Some(BTreeSet::from([id.clone()])))
        } else {
            (
                all,
                select(
                    options.only.as_deref(),
                    inventory["detectors"].as_array().unwrap(),
                )?,
            )
        };
    let machine = MachineContext::from_process(root);
    let began = Instant::now();
    let mut rows = Vec::new();
    for mut row in detectors {
        let started = Instant::now();
        let outcome = if let Some(reason) = skip_reason(&row, options, selected.as_ref()) {
            json!({"status":"skip","summary":reason})
        } else {
            check(&row, root, &machine, options)
        };
        let status = outcome["status"].as_str().unwrap_or("error");
        if let Some(map) = row.as_object_mut() {
            map.extend(outcome.as_object().unwrap().clone());
        }
        row["duration_ms"] = json!(if status == "skip" {
            0.0
        } else {
            (started.elapsed().as_secs_f64() * 10000.0).round() / 10.0
        });
        if status == "fail" || status == "error" {
            row["title"] = row["summary"].clone();
        }
        rows.push(row);
    }
    let mut findings = Vec::new();
    for row in &rows {
        if !matches!(row["status"].as_str(), Some("fail" | "error")) {
            continue;
        }
        let mut finding = Map::new();
        for key in [
            "id",
            "group",
            "severity",
            "severity_label",
            "status",
            "title",
            "detail",
            "impact",
            "confidence",
            "fixable",
            "remedy",
            "evidence",
            "fix_blocked_by",
        ] {
            if let Some(value) = row.get(key) {
                finding.insert(key.to_owned(), value.clone());
            }
        }
        finding.insert(
            "blocking".to_owned(),
            json!(row["severity"].as_u64().unwrap_or(2) <= 1),
        );
        finding.insert(
            "explain".to_owned(),
            json!({"argv":[root.join("3dp"),"doctor","--explain",row["id"]]}),
        );
        findings.push(Value::Object(finding));
    }
    findings.sort_by_key(|finding| {
        (
            finding["severity"].as_u64().unwrap_or(2),
            finding["id"].as_str().unwrap_or("").to_owned(),
        )
    });
    let blocking = findings.iter().filter(|f| f["blocking"] == true).count();
    let fixable = findings.iter().filter(|f| f["fixable"] == true).count();
    let ran = rows.iter().filter(|r| r["status"] != "skip").count();
    let passed = rows.iter().filter(|r| r["status"] == "pass").count();
    let count = findings.len();
    let identity = identity(root);
    let summary = json!({"detectors":rows.len(),"ran":ran,"skipped":rows.len()-ran,"passed":passed,"findings":count,"blocking":blocking,"advisory":count-blocking,"by_severity":{"blocker":findings.iter().filter(|f|f["severity"]==0).count(),"warn":findings.iter().filter(|f|f["severity"]==1).count(),"advisory":findings.iter().filter(|f|f["severity"]==2).count()},"fixable_findings":fixable,"automation_degree":{"fixable":fixable,"total":count,"ratio":if count==0 {Value::Null}else{json!((fixable as f64/count as f64*100.0).round()/100.0)},"why":if count==0 {"Nothing to fix in this run."} else {"Only declared fixable findings can be changed by --fix."}}});
    let mut run = identity.as_object().unwrap().clone();
    run.extend(json!({"host":machine.hostname(),"depth":options.depth.text(),"online":options.online,"project":options.project,"only":selected,"duration_ms":(began.elapsed().as_secs_f64()*10000.0).round()/10.0}).as_object().unwrap().clone());
    if let Some(id) = &options.explain {
        run.insert("explain".to_owned(), json!(id));
    }
    let code = if blocking > 0 { 1 } else { 0 };
    let mut payload = json!({"run":run,"summary":summary,"findings":findings,"detectors":rows,
      "capabilities":{"argv":[root.join("3dp"),"capabilities"],"doctor_contract":inventory["contract"],"note":"Every detector id and fixable flag is listed in detectors and capabilities."}});
    if !options.online
        && options.only.is_some()
        && payload["summary"]["ran"] == 0
        && rows.iter().any(|row| {
            row["online_required"] == true
                && selected
                    .as_ref()
                    .is_some_and(|s| s.contains(row["id"].as_str().unwrap_or("")))
        })
    {
        let mut error = fail(
            "online_required",
            format!(
                "--only={} selects only detectors that need the network, and --online was not given, so nothing ran.",
                options.only.as_deref().unwrap()
            ),
            3,
        );
        error.field = Some("--online".to_owned());
        error.hint = Some("Re-run with --online to permit the read-only printer probe.".to_owned());
        return Err(error);
    }
    payload["artifacts"] = if options.no_artifacts {
        json!({"written":false,"reason":"--no-artifacts"})
    } else {
        write_run(&home(root), &payload, code)
    };
    Ok(Run {
        payload,
        exit_code: code,
    })
}
fn free_name(directory: &Path, stem: &str, extension: &str) -> PathBuf {
    for index in 1.. {
        let file = if index == 1 {
            format!("{stem}{extension}")
        } else {
            format!("{stem}.{index}{extension}")
        };
        let path = directory.join(file);
        if !path.exists() {
            return path;
        }
    }
    unreachable!()
}
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}
pub(crate) fn write_run(home: &Path, payload: &Value, code: i32) -> Value {
    let result = (|| -> std::io::Result<Value> {
        fs::create_dir_all(home)?;
        let ignore = home.join(".gitignore");
        if !ignore.exists() {
            write_new(&ignore, b"# Local doctor run evidence\n*\n")?;
        }
        let directory = home
            .join("runs")
            .join(payload["run"]["directory_name"].as_str().unwrap());
        fs::create_dir_all(&directory)?;
        let report = free_name(&directory, "report", ".json");
        let notes = free_name(&directory, "report", ".md");
        let detectors = free_name(&directory, "detectors", ".jsonl");
        let mut saved = payload.clone();
        saved["exit_code"] = json!(code);
        write_new(
            &report,
            format!("{}\n", serde_json::to_string_pretty(&saved)?).as_bytes(),
        )?;
        let mut markdown = format!(
            "# 3dp doctor — {}\n\n{} of {} detectors ran; {} blocking findings.\n\n",
            payload["run"]["host"],
            payload["summary"]["ran"],
            payload["summary"]["detectors"],
            payload["summary"]["blocking"]
        );
        for finding in payload["findings"].as_array().into_iter().flatten() {
            markdown.push_str(&format!(
                "## {}\n\n{}\n\n",
                finding["id"],
                finding["detail"].as_str().unwrap_or("")
            ));
        }
        write_new(&notes, markdown.as_bytes())?;
        let jsonl = payload["detectors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| format!("{}\n", row))
            .collect::<String>();
        write_new(&detectors, jsonl.as_bytes())?;
        let history = home.join("history.jsonl");
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&history)?,
            "{}",
            json!({"run_id":payload["run"]["id"],"started_at":payload["run"]["started_at"],"exit_code":code,"summary":payload["summary"]})
        )?;
        Ok(
            json!({"written":true,"directory":directory,"report":report,"report_md":notes,"detectors":detectors,"history":history}),
        )
    })();
    result.unwrap_or_else(|error| json!({"written":false,"reason":error.to_string(),"root":home}))
}
