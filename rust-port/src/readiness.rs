//! Read-only readiness of one retained engineered slice attempt.

use crate::evidence::{JobLock, artifact, digest, write_json};
use crate::repository;
use crate::{docs_slice, native_slice};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

fn row(id: &str, state: &str, detail: impl Into<String>) -> Value {
    json!({"id":id,"state":state,"ok":state=="pass","detail":detail.into()})
}
fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}
fn artifact_value(path: &Path) -> Result<Value, String> {
    serde_json::to_value(artifact(path).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}
fn bound(value: &Value, base: &Path) -> Result<PathBuf, String> {
    let path = value["path"].as_str().ok_or("Artifact path missing")?;
    let sha = value["sha256"].as_str().ok_or("Artifact SHA missing")?;
    let path = base.join(path);
    if digest(&path).map_err(|error| error.to_string())? != sha {
        return Err(format!(
            "Artifact changed or disappeared: {}",
            path.display()
        ));
    }
    Ok(path)
}

pub fn coverage_current(report: &Value, gcode: &Path) -> Result<bool, String> {
    let root = repository::root().map_err(|error| error.message)?;
    let policy = digest(&root.join("profiles/thresholds-default.toml"))
        .map_err(|error| error.to_string())?;
    if report["gcode"]["sha256"] != digest(gcode).map_err(|error| error.to_string())?
        || report["policy_sha256"] != policy
    {
        return Ok(false);
    }
    // Exact hashes of the retired Python implementation, retained only to read its evidence.
    let legacy = report["implementation_sha256"]
        == "0a13209de533f2fdcb58df21d62032f25823b9d4755e0845947d0efd969e1603"
        && report["parser_sha256"]
            == "734bfcd3b7a9870b6e2d52608d75331de6a50730664db78e153284d322b31b24";
    let rust_exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let rust_hash = digest(&rust_exe).map_err(|error| error.to_string())?;
    let native =
        report["implementation_sha256"] == rust_hash && report["parser_sha256"] == rust_hash;
    Ok(legacy || native)
}

struct NativeReadinessError {
    state: &'static str,
    code: String,
    message: String,
}
impl NativeReadinessError {
    fn new(state: &'static str, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            state,
            code: code.into(),
            message: message.into(),
        }
    }
}
impl From<String> for NativeReadinessError {
    fn from(message: String) -> Self {
        Self::new("stale", "invalid_native_evidence", message)
    }
}
impl From<&'static str> for NativeReadinessError {
    fn from(message: &'static str) -> Self {
        Self::new("stale", "invalid_native_evidence", message)
    }
}
fn native_record(path: &Path, max_bytes: u64) -> Result<Value, NativeReadinessError> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > max_bytes {
        return Err("Native attempt record exceeds 16 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string().into())
}

fn native_readiness_inner(
    directory: &Path,
    checks: &mut Vec<Value>,
    result: &mut Value,
) -> Result<(), NativeReadinessError> {
    let record_path = directory.join("result.json");
    let record_metadata = fs::symlink_metadata(&record_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            NativeReadinessError::new(
                "unmeasured",
                "attempt_unfinished",
                "Native attempt has no terminal result.json",
            )
        } else {
            NativeReadinessError::new("unmeasured", "attempt_unavailable", e.to_string())
        }
    })?;
    if !record_metadata.file_type().is_file() || record_metadata.len() > 16 * 1024 * 1024 {
        return Err("Native attempt record must be a regular document of at most 16 MiB".into());
    }
    let record = native_record(&record_path, 16 * 1024 * 1024)?;
    match record["state"].as_str() {
        Some("completed" | "needs_attention") => {}
        Some("failed") => {
            return Err(NativeReadinessError::new(
                "fail",
                record["error"]["code"].as_str().unwrap_or("attempt_failed"),
                "Native slice attempt failed; inspect its recorded error",
            ));
        }
        Some("running") => {
            return Err(NativeReadinessError::new(
                "unmeasured",
                "attempt_unfinished",
                "Native slice attempt has not completed",
            ));
        }
        _ => return Err("Native attempt record has an invalid state".into()),
    }
    let expected_sha = match (record["schema"].as_str(), record["route"].as_str()) {
        (Some("3dp/native-attempt/1"), Some("fslicer")) => {
            record["payload"]["native_package"]["sha256"].as_str()
        }
        (Some("3dp/attempt/1"), Some("fslicer")) if record["command"] == "slice-native" => {
            record["native_package"]["sha256"].as_str()
        }
        _ => return Err("Not a native FSlicer terminal attempt record".into()),
    }
    .ok_or("Native attempt does not bind its package SHA-256")?;
    let manifest_path = directory.join("native-package.json");
    if !fs::symlink_metadata(&manifest_path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_file()
    {
        return Err("Native package manifest must be a regular file".into());
    }
    if digest(&manifest_path).map_err(|e| e.to_string())? != expected_sha {
        return Err("Native package manifest differs from its terminal attempt record".into());
    }
    // Member-hash verification of the whole sealed package plus the FS03 byte
    // audit re-run on the archived final bytes. No stage is regenerated here;
    // the `native-package` verb is the opt-in semantic replay.
    let inspection = native_slice::verify_package(
        directory,
        expected_sha,
        &crate::deposition::Limits::default(),
        &native_slice::ReaderResources::default(),
    )
    .map_err(|e| {
        NativeReadinessError::new(
            if matches!(
                e.code.as_str(),
                "resource_budget" | "cancelled" | "interrupted" | "invalid_budget"
            ) {
                "unmeasured"
            } else {
                "stale"
            },
            e.code,
            e.message,
        )
    })?;
    let gcode = directory.join("native.gcode");
    if digest(&gcode).map_err(|e| e.to_string())? != inspection.gcode_sha256 {
        return Err("Native final G-code differs from its sealed package".into());
    }
    let parent = directory
        .parent()
        .ok_or("Native attempt has no history parent")?;
    let history_layout = parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let expected_layout = match inspection.workspace_layout {
        crate::manufacturing::WorkspaceKind::Engineered
        | crate::manufacturing::WorkspaceKind::Model => "print",
        crate::manufacturing::WorkspaceKind::Artwork => "attempts",
        crate::manufacturing::WorkspaceKind::Scene => "unsupported-scene-history",
    };
    checks.push(row(
        "native_archive",
        if inspection.byte_integrity_verified && inspection.byte_audit_verified {
            "pass"
        } else {
            "fail"
        },
        "Exact manifest, archived sources and final bytes verified by member hash; FS03 byte audit re-run on read",
    ));
    checks.push(row(
        "native_history_layout",
        if history_layout == expected_layout {
            "pass"
        } else {
            "fail"
        },
        format!(
            "{} package requires workspace/{expected_layout}/",
            inspection.route
        ),
    ));
    for (index, gate) in inspection.gates.iter().enumerate() {
        checks.push(row(
            &format!("native_gate/{index}"),
            "fail",
            format!("{} / {}: {}", gate.stage, gate.code, gate.message),
        ));
    }
    checks.push(row(
        "native_selection_eligibility",
        if inspection.pipeline_completed
            && inspection.selection_eligible
            && inspection.gates.is_empty()
        {
            "pass"
        } else {
            "fail"
        },
        "Use the package's sealed eligibility and unresolved gates without relaxing them",
    ));
    result["gcode"] = artifact_value(&gcode)?;
    result["package"] = artifact_value(&manifest_path)?;
    result["record"] = artifact_value(&record_path)?;
    result["kind"] = json!("native_route_package");
    result["package_sha256"] = json!(inspection.package_sha256);
    result["request_sha256"] = json!(inspection.request_sha256);
    result["candidate_sha256"] = json!(inspection.candidate_sha256);
    result["plate"] = json!(inspection.plate);
    result["gates"] = json!(inspection.gates);
    result["workspace_layout"] = json!(inspection.workspace_layout);
    result["workspace"] = json!(parent.parent().ok_or("Native attempt has no workspace")?);
    result["state"] = json!(if checks.iter().all(|check| check["ok"] == true) {
        "pass"
    } else {
        "blocked"
    });
    Ok(())
}

fn readiness_inner(
    directory: &Path,
    checks: &mut Vec<Value>,
    result: &mut Value,
) -> Result<(), String> {
    if fs::symlink_metadata(directory.join("native-package.json")).is_ok() {
        if let Err(error) = native_readiness_inner(directory, checks, result) {
            let mut check = row("evidence", error.state, error.message);
            check["code"] = json!(error.code);
            checks.push(check);
        }
        return Ok(());
    }
    let summary_path = directory.join("summary.json");
    let record_path = directory.join("slice-record.json");
    let summary = read_json(&summary_path)?;
    let run = read_json(&record_path)?;
    if summary["schema"] == "3dp/native-slice-bundle/1" {
        let package =
            crate::lowering::read_package(directory, &crate::deposition::Limits::default())
                .map_err(|e| format!("{}: {}", e.code, e.message))?;
        if run["schema"] != "3dp/native-slice-record/1" || run["route"] != "fslicer" {
            return Err("Native bundle lacks its native route record".into());
        }
        bound(&run["summary"], directory)?;
        let gcode = bound(&summary["gcode"], directory)?;
        checks.push(row(
            "native_geometry",
            if package.audit.nominal_geometry_verified {
                "pass"
            } else {
                "fail"
            },
            "Exact output, attribution, dimensions and commanded extrusion reopened",
        ));
        checks.push(row(
            "native_machine",
            if package.audit.complete && run["ok"] == true {
                "pass"
            } else {
                "unmeasured"
            },
            package.audit.unresolved.join("; "),
        ));
        result["gcode"] = artifact_value(&gcode)?;
        result["summary"] = artifact_value(&summary_path)?;
        result["record"] = artifact_value(&record_path)?;
        result["source_model"] = summary["source_model"].clone();
        result["workspace"] = summary["workspace"].clone();
        result["workspace_layout"] = summary["workspace_layout"].clone();
        result["state"] = json!(if checks.iter().all(|c| c["ok"] == true) {
            "pass"
        } else {
            "blocked"
        });
        return Ok(());
    }
    if !summary.is_object() || !run.is_object() || summary["schema"] != "3dp/slice-bundle/1" {
        return Err("Not a normalised slice bundle".to_owned());
    }
    let validated = docs_slice::validate(&summary_path, true).map_err(|error| error.message)?;
    for gate in validated.gates {
        checks.push(row(
            &format!("bundle/{}", gate["id"].as_str().unwrap()),
            if gate["ok"] == true { "pass" } else { "fail" },
            gate["detail"].as_str().unwrap(),
        ));
    }
    let declared = run.get("gates");
    if !declared.is_some_and(|item| item.as_array().is_some_and(|items| !items.is_empty())) {
        checks.push(row(
            "slice_checks",
            "unmeasured",
            "No recorded slicer gates",
        ));
    } else if declared
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .any(|gate| !gate.is_object() || gate["ok"] != true)
    {
        checks.push(row(
            "slice_checks",
            "fail",
            "One or more recorded slicer gates failed or are unchecked",
        ));
    }
    if run["ok"] == true {
        checks.push(row("slice", "pass", "Slice run succeeded"));
    } else {
        let detail = run["failed_gate"]
            .as_str()
            .filter(|value| !value.is_empty())
            .unwrap_or("Slice attempt failed");
        checks.push(row("slice", "fail", detail));
    }
    let gcode = bound(&summary["gcode"], directory)?;
    bound(&summary["source_model"], directory)?;
    if let Some(value) = run.get("summary").filter(|value| !value.is_null()) {
        bound(value, directory)?;
    }
    if let Some(raw) = run.get("raw").and_then(Value::as_object) {
        for value in raw.values() {
            if value.get("path").is_some() && value.get("sha256").is_some() {
                bound(value, directory)?;
            }
        }
    }
    if summary.get("input_profiles").is_some() && summary["input_profiles"] != run["input_profiles"] {
        return Err("The frozen profiles differ between the run and its slice summary".into());
    }
    if let Some(profiles) = run.get("input_profiles").and_then(Value::as_array) {
        for value in profiles {
            bound(value, directory)?;
        }
    }
    result["gcode"] = artifact_value(&gcode)?;
    result["summary"] = artifact_value(&summary_path)?;
    result["record"] = artifact_value(&record_path)?;
    result["source_model"] = summary["source_model"].clone();
    if let Some(reference) = run.get("support_coverage").filter(|value| !value.is_null()) {
        let report = read_json(&bound(reference, directory)?)?;
        let current = coverage_current(&report, &gcode)?;
        let state = if !current {
            "stale"
        } else if report["complete"] == true && report["status"] == "pass" {
            "pass"
        } else {
            "fail"
        };
        let mut foundation = row(
            "foundation",
            state,
            "Exact G-code, checker and policy binding required",
        );
        foundation["findings"] = report.get("finding_count").unwrap_or(&report["unsupported_component_count"]).clone();
        checks.push(foundation);
    } else {
        checks.push(row(
            "foundation",
            "unmeasured",
            "Full support foundation audit missing",
        ));
    }
    result["state"] = json!(
        if !checks.is_empty() && checks.iter().all(|check| check["ok"] == true) {
            "pass"
        } else {
            "blocked"
        }
    );
    Ok(())
}

pub fn slice_readiness(directory: &Path) -> Value {
    let path = directory.canonicalize().unwrap_or_else(|_| {
        if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(directory)
        }
    });
    let mut checks = Vec::new();
    let mut result = json!({"path":path,"state":"blocked","checks":[]});
    if let Err(error) = readiness_inner(&path, &mut checks, &mut result) {
        checks.push(row("evidence", "stale", error));
    }
    let gcode = result["gcode"]["path"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| {
            read_json(&path.join("summary.json"))
                .ok()
                .and_then(|s| s["gcode"]["path"].as_str().map(|p| path.join(p)))
        });
    result["selection_state"] = match gcode {
        Some(gcode) => match current_selection(&gcode) {
            Ok(mut state) => {
                state["state"] = json!("current");
                state
            }
            Err(e) => json!({"state":"error","error":{"code":e.code,"message":e.message}}),
        },
        None => {
            json!({"state":"error","error":{"code":"missing_artifact","message":"No bound G-code is available for selection-token discovery"}})
        }
    };
    result["checks"] = json!(checks);
    result
}

#[derive(Debug)]
pub struct SelectionFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl SelectionFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

fn selection_folder(history_parent: &Path) -> PathBuf {
    if history_parent.file_name().is_some_and(|s| s == "attempts") {
        history_parent.parent().unwrap().join("slice-selections")
    } else {
        history_parent.join("selections")
    }
}

fn native_terminal_eligible(
    terminal: &Value,
    layout: &str,
    package_sha256: &Value,
    gcode: &Value,
) -> bool {
    let eligible = match layout {
        "print" => {
            terminal["schema"] == "3dp/native-attempt/1"
                && terminal["payload"]["selection_eligible"] == true
                && terminal["payload"]["pipeline_completed"] == true
                && &terminal["payload"]["native_package"]["sha256"] == package_sha256
                && terminal["payload"]["gcode"]["sha256"] == gcode["sha256"]
        }
        "attempts" => {
            terminal["schema"] == "3dp/attempt/1"
                && terminal["command"] == "slice-native"
                && terminal["selection_eligible"] == true
                && terminal["pipeline_completed"] == true
                && &terminal["native_package"]["sha256"] == package_sha256
        }
        _ => false,
    };
    terminal["route"] == "fslicer"
        && terminal["state"] == "completed"
        && terminal["ok"] == true
        && eligible
}

fn history(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match fs::read_dir(folder) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut records = std::collections::BTreeMap::new();
    let mut count = 0usize;
    for entry in entries {
        count += 1;
        if count > 1_000_000 {
            return Err("Selection history budget exceeded".into());
        }
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().is_none_or(|s| s != "json") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("Invalid selection filename")?;
        let n = stem
            .parse::<u64>()
            .map_err(|_| format!("Invalid selection filename: {}", path.display()))?;
        if n == 0
            || stem != format!("{n:06}")
            || !entry.file_type().map_err(|e| e.to_string())?.is_file()
        {
            return Err(format!("Noncanonical selection record: {}", path.display()));
        }
        if records.insert(n, path).is_some() {
            return Err("Duplicate selection sequence".into());
        }
    }
    // Validate record readability and the append chain without requiring an old
    // selected output to remain eligible merely to discover its replacement token.
    let mut previous = None::<String>;
    for path in records.values() {
        if fs::metadata(path).map_err(|e| e.to_string())?.len() > 1024 * 1024 {
            return Err("Selection record exceeds 1 MiB".into());
        }
        let saved = read_json(path)?;
        let native_package = saved["schema"] == "3dp/slice-selection/3";
        if saved["schema"] != "3dp/slice-selection/1"
            && saved["schema"] != "3dp/slice-selection/2"
            && !native_package
        {
            return Err("Invalid selection schema".into());
        }
        for key in [
            "gcode",
            if native_package { "package" } else { "summary" },
            "record",
        ] {
            if saved[key]["path"].as_str().is_none()
                || saved[key]["sha256"].as_str().is_none_or(|s| {
                    s.len() != 64
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            {
                return Err(format!("Invalid {key} binding in selection history"));
            }
        }
        if native_package {
            // Keep v3 history readable after relocation or loss of an old
            // output. Current workspace and artifact bytes are gate checks.
            let (layout, history_name) = match folder.file_name().and_then(|s| s.to_str()) {
                Some("selections") => ("engineered", "print"),
                Some("slice-selections") => ("artwork", "attempts"),
                _ => return Err("Invalid native selection history folder".into()),
            };
            let gcode = Path::new(saved["gcode"]["path"].as_str().unwrap());
            let attempt = gcode.parent().ok_or("Native selection attempt missing")?;
            if saved["kind"] != "native_route_package"
                || saved["workspace"]
                    .as_str()
                    .is_none_or(|path| !Path::new(path).is_absolute())
                || saved["workspace_layout"] != layout
                || saved["package_sha256"] != saved["package"]["sha256"]
                || !gcode.is_absolute()
                || gcode != attempt.join("native.gcode")
                || attempt
                    .parent()
                    .and_then(Path::file_name)
                    .is_none_or(|name| name != history_name)
                || saved["package"]["path"] != json!(attempt.join("native-package.json"))
                || saved["record"]["path"] != json!(attempt.join("result.json"))
            {
                return Err(
                    "Native selection binding differs from its workspace, layout or attempt".into(),
                );
            }
        }
        if (saved["schema"] == "3dp/slice-selection/2" || native_package)
            && saved["previous_selection_sha256"] != json!(previous)
        {
            return Err("Selection predecessor changed".into());
        }
        previous = Some(digest(path).map_err(|e| e.to_string())?);
    }
    Ok(records.into_values().collect())
}

/// Read the current CAS token without mutating a lock or requiring the previous
/// output still to pass readiness. select_cas rechecks this token under lock.
pub fn current_selection(gcode: &Path) -> Result<Value, SelectionFailure> {
    let gcode = gcode
        .canonicalize()
        .map_err(|e| SelectionFailure::new("missing_file", e.to_string(), 2))?;
    let parent = gcode.parent().and_then(Path::parent).ok_or_else(|| {
        SelectionFailure::new("invalid_input", "Missing workspace history directory", 2)
    })?;
    current_selection_in(parent)
}

/// Discover selection history even if the latest attempt has no output or the
/// previously selected file disappeared. This does not requalify that output.
pub fn current_selection_in(history_parent: &Path) -> Result<Value, SelectionFailure> {
    let parent = history_parent
        .canonicalize()
        .map_err(|e| SelectionFailure::new("invalid_history", e.to_string(), 5))?;
    if !parent.is_dir() {
        return Err(SelectionFailure::new(
            "invalid_history",
            "Selection history parent is not a directory",
            5,
        ));
    }
    if parent
        .file_name()
        .is_none_or(|s| s != "print" && s != "attempts")
    {
        return Err(SelectionFailure::new(
            "invalid_input",
            "Selection requires workspace/print/ or workspace/attempts/",
            2,
        ));
    }
    let records = history(&selection_folder(&parent))
        .map_err(|e| SelectionFailure::new("invalid_history", e, 5))?;
    match records.last() {
        None => Ok(json!({"expected_selection":"none","selection":null,"selected":null})),
        Some(path) => {
            let a =
                artifact_value(path).map_err(|e| SelectionFailure::new("invalid_history", e, 5))?;
            let saved =
                read_json(path).map_err(|e| SelectionFailure::new("invalid_history", e, 5))?;
            Ok(json!({"expected_selection":a["sha256"],"selection":a,"selected":saved}))
        }
    }
}

/// Compare-and-swap selection. `none` means no selection record exists; otherwise
/// the argument is the SHA-256 of the currently reviewed selection record.
/// The lock covers current-history read, readiness revalidation and publication.
pub fn select_cas(
    gcode: &Path,
    reason: &str,
    expected_selection: &str,
) -> Result<Value, SelectionFailure> {
    let error = |code, message, exit| SelectionFailure::new(code, message, exit);
    if reason.trim().is_empty()
        || !(expected_selection == "none"
            || expected_selection.len() == 64
                && expected_selection
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    {
        return Err(error("invalid_input","Selection needs a reason and --expected-selection none or the current record's lowercase SHA-256".to_string(),2));
    }
    let gcode = gcode
        .canonicalize()
        .map_err(|e| error("missing_file", e.to_string(), 2))?;
    let attempt = gcode
        .parent()
        .ok_or_else(|| error("invalid_input", "Missing attempt directory".into(), 2))?;
    let parent = attempt.parent().ok_or_else(|| {
        error(
            "invalid_input",
            "Missing workspace history directory".into(),
            2,
        )
    })?;
    let workspace = parent
        .parent()
        .ok_or_else(|| error("invalid_input", "Missing workspace".into(), 2))?;
    let layout = parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !matches!(layout, "print" | "attempts") {
        return Err(error(
            "invalid_input",
            "Select an exact file inside workspace/print/ or workspace/attempts/".into(),
            2,
        ));
    }
    let _lock = JobLock::acquire(workspace).map_err(|e| error("job_busy", e.to_string(), 5))?;
    let folder = selection_folder(parent);
    let records = history(&folder).map_err(|e| error("invalid_history", e, 5))?;
    let previous = records
        .last()
        .map(|p| digest(p).map_err(|e| error("stale_hash", e.to_string(), 5)))
        .transpose()?;
    if expected_selection != previous.as_deref().unwrap_or("none") {
        return Err(error(
            "selection_conflict",
            format!(
                "Selection changed: expected {expected_selection}, current {}. Re-read and review before selecting.",
                previous.as_deref().unwrap_or("none")
            ),
            5,
        ));
    }
    let state = slice_readiness(attempt);
    if state["state"] != "pass" || state["gcode"]["path"] != json!(gcode) {
        return Err(error(
            "slice_not_ready",
            "Cannot select a failed, unchecked or stale exact output".into(),
            1,
        ));
    }
    let native_package = state["kind"] == "native_route_package";
    let native = if native_package {
        true
    } else {
        read_json(&attempt.join("summary.json")).map_err(|e| error("stale_hash", e, 5))?["route"]
            == "fslicer"
    };
    if layout == "attempts" && !native {
        return Err(error("invalid_input","Artwork CAS currently requires a complete native bundle; legacy engineered records remain supported in print/".into(),2));
    }
    if native && state["workspace"] != json!(workspace) {
        return Err(error(
            "workspace_mismatch",
            "Native package belongs to a different immutable source workspace".into(),
            5,
        ));
    }
    if native_package {
        let expected_layout = if layout == "print" {
            "engineered"
        } else {
            "artwork"
        };
        if state["workspace_layout"] != expected_layout
            || state["package_sha256"] != state["package"]["sha256"]
        {
            return Err(error(
                "workspace_mismatch",
                "Native package layout or manifest identity differs from its current attempt"
                    .into(),
                5,
            ));
        }
        for (key, name) in [
            ("gcode", "native.gcode"),
            ("package", "native-package.json"),
            ("record", "result.json"),
        ] {
            let path = bound(&state[key], attempt).map_err(|e| error("stale_hash", e, 5))?;
            if path != attempt.join(name) {
                return Err(error(
                    "workspace_mismatch",
                    format!("Native {key} is outside its current attempt"),
                    5,
                ));
            }
        }
        let terminal = native_record(&attempt.join("result.json"), 16 * 1024 * 1024)
            .map_err(|e| error("stale_hash", e.message, 5))?;
        if !native_terminal_eligible(&terminal, layout, &state["package_sha256"], &state["gcode"]) {
            return Err(error(
                "slice_not_ready",
                "Native terminal result does not declare a completed eligible package".into(),
                1,
            ));
        }
    }
    fs::create_dir_all(&folder).map_err(|e| error("os_error", e.to_string(), 2))?;
    let n = records
        .iter()
        .map(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| {
                    error(
                        "invalid_history",
                        "Unrecognized selection record name".into(),
                        5,
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| error("invalid_history", "Selection counter overflow".into(), 5))?;
    let destination = folder.join(format!("{n:06}.json"));
    let saved = if native_package {
        json!({"schema":"3dp/slice-selection/3","kind":"native_route_package","reason":reason,
            "workspace":workspace,"workspace_layout":state["workspace_layout"],
            "previous_selection_sha256":previous,"gcode":state["gcode"],
            "package":state["package"],"package_sha256":state["package_sha256"],"record":state["record"]})
    } else {
        json!({"schema":"3dp/slice-selection/2","reason":reason,"workspace":workspace,"workspace_layout":if native {state["workspace_layout"].clone()}else{json!("engineered")},
            "previous_selection_sha256":previous,"gcode":state["gcode"],"summary":state["summary"],"record":state["record"]})
    };
    write_json(&destination, &saved)
        .map_err(|e| error("publication_conflict", e.to_string(), 5))?;
    Ok(
        json!({"selection":artifact_value(&destination).map_err(|e|error("missing_artifact",e,4))?,"selected":saved}),
    )
}

pub fn selection_check(gcode: &Path, required: bool) -> Value {
    let Ok(gcode) = gcode.canonicalize() else {
        return row("selected_slice", "stale", "Selected G-code is missing");
    };
    let Some(attempt) = gcode.parent() else {
        return row("selected_slice", "stale", "Invalid G-code path");
    };
    let Some(print) = attempt.parent() else {
        return row("selected_slice", "stale", "Invalid G-code path");
    };
    let native_summary = read_json(&attempt.join("summary.json"))
        .ok()
        .is_some_and(|s| s["schema"] == "3dp/native-slice-bundle/1");
    // A missing or unreadable summary must not turn an artwork-native attempt
    // into standalone G-code. Inspect the directory entry, not `exists()`, so
    // a dangling package symlink remains a native marker.
    let native_package = match fs::symlink_metadata(attempt.join("native-package.json")) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return row("selected_slice", "stale", error.to_string()),
    };
    let native_name = gcode.file_name().is_some_and(|name| name == "native.gcode")
        && attempt
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("-slice-native"));
    let native = native_summary || native_package || native_name;
    if print
        .file_name()
        .is_none_or(|name| name != "print" && !(native && name == "attempts"))
    {
        if native {
            return row(
                "selected_slice",
                "stale",
                "Native output is outside its bound workspace selection layout",
            );
        }
        return row(
            "selected_slice",
            "pass",
            "Standalone G-code; gate binds its exact hash",
        );
    }
    let folder = selection_folder(print);
    let records = match history(&folder) {
        Ok(r) => r,
        Err(e) => return row("selected_slice", "stale", e),
    };
    let Some(latest) = records.last() else {
        return row(
            "selected_slice",
            if required { "unmeasured" } else { "pass" },
            "Choose an attempt with 3dp slice-select before authorisation",
        );
    };
    let check = || -> Result<Value, String> {
        let mut saved_bytes = Vec::new();
        fs::File::open(latest)
            .map_err(|e| e.to_string())?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut saved_bytes)
            .map_err(|e| e.to_string())?;
        if saved_bytes.len() > 1024 * 1024 {
            return Err("Selection record exceeds 1 MiB".into());
        }
        let saved: Value = serde_json::from_slice(&saved_bytes).map_err(|e| e.to_string())?;
        let native_v3 = saved["schema"] == "3dp/slice-selection/3";
        let selected_sha = native_v3.then(|| crate::evidence::digest_bytes(&saved_bytes));
        if saved["schema"] != "3dp/slice-selection/1"
            && saved["schema"] != "3dp/slice-selection/2"
            && !native_v3
        {
            return Err("Invalid selection schema".to_owned());
        }
        if saved["schema"] == "3dp/slice-selection/2" || native_v3 {
            let workspace = print
                .parent()
                .ok_or("Selection workspace missing")?
                .canonicalize()
                .map_err(|e| e.to_string())?;
            if saved["workspace"] != json!(workspace) {
                return Err("Selection workspace identity changed".into());
            }
            let previous = records.iter().rev().nth(1);
            let expected = previous
                .map(|p| digest(p).map_err(|e| e.to_string()))
                .transpose()?;
            if saved["previous_selection_sha256"] != json!(expected) {
                return Err("Selection predecessor changed".into());
            }
        }
        if native_v3 {
            let layout = match print.file_name().and_then(|name| name.to_str()) {
                Some("print") => "engineered",
                Some("attempts") => "artwork",
                _ => return Err("Native selection history layout changed".into()),
            };
            if !native
                || saved["kind"] != "native_route_package"
                || saved["workspace_layout"] != layout
                || saved["package_sha256"] != saved["package"]["sha256"]
            {
                return Err("Native selection package or layout binding changed".into());
            }
            for (key, name) in [
                ("gcode", "native.gcode"),
                ("package", "native-package.json"),
                ("record", "result.json"),
            ] {
                if bound(&saved[key], &folder)? != attempt.join(name) {
                    return Err(format!("Native selection {key} moved outside its attempt"));
                }
            }
            if latest.canonicalize().map_err(|e| e.to_string())?.as_path() != latest.as_path() {
                return Err("Native selection record moved outside its history".into());
            }
        } else {
            for key in ["gcode", "summary", "record"] {
                bound(&saved[key], &folder)?;
            }
        }
        let selected = Path::new(
            saved["gcode"]["path"]
                .as_str()
                .ok_or("Selection lacks G-code path")?,
        )
        .canonicalize()
        .map_err(|error| error.to_string())?;
        if selected != gcode {
            return Err("This is not the selected G-code".to_owned());
        }
        let state = slice_readiness(attempt);
        if state["state"] != "pass" {
            let mut result = row(
                "selected_slice",
                "stale",
                "Selected attempt no longer passes current checks",
            );
            result["checks"] = state["checks"].clone();
            return Ok(result);
        }
        if native_v3 {
            let workspace = print.parent().ok_or("Selection workspace missing")?;
            if state["kind"] != "native_route_package"
                || state["workspace"] != json!(workspace)
                || state["workspace_layout"] != saved["workspace_layout"]
                || state["package_sha256"] != saved["package_sha256"]
                || state["gcode"] != saved["gcode"]
                || state["package"] != saved["package"]
                || state["record"] != saved["record"]
            {
                return Err("Selected native package no longer matches verified readiness".into());
            }
            let terminal = native_record(&attempt.join("result.json"), 16 * 1024 * 1024)
                .map_err(|e| e.message)?;
            let layout = print
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if !native_terminal_eligible(
                &terminal,
                layout,
                &state["package_sha256"],
                &state["gcode"],
            ) {
                return Err("Selected native terminal result is not eligible".into());
            }
        }
        let mut result = row(
            "selected_slice",
            "pass",
            "Explicit selection and exact dependencies verified",
        );
        let selection = artifact_value(latest)?;
        if selected_sha.is_some_and(|sha| selection["sha256"] != sha) {
            return Err("Native selection record changed during revalidation".into());
        }
        result["selection"] = selection;
        Ok(result)
    };
    check().unwrap_or_else(|error| row("selected_slice", "stale", error))
}
