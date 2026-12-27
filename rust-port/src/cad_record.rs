//! Carry Solidcraft or build123d exports from a scratch directory into exact CAD evidence.

use crate::docs_cad;
use crate::evidence::{digest, write_json};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FORMATS: [&str; 5] = ["step", "stl", "3mf", "dxf", "svg"];

#[derive(Debug)]
pub struct CadFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn fail(code: &'static str, message: impl Into<String>) -> CadFailure {
    CadFailure {
        code,
        message: message.into(),
        exit_code: if code == "document" { 1 } else { 2 },
    }
}

#[derive(Clone)]
pub struct RecordOptions {
    pub project: PathBuf,
    pub part: String,
    pub source: PathBuf,
    pub project_namespace: PathBuf,
    pub brief: Option<PathBuf>,
    pub toolchain_json: Option<String>,
    pub toolchain_source: Option<String>,
    pub export_check: Option<PathBuf>,
    pub printability: Option<PathBuf>,
    pub measure: Option<PathBuf>,
    pub criteria: Option<PathBuf>,
    pub parameters_json: Option<String>,
    pub objects: Option<String>,
    pub notes: Option<String>,
    pub validate_passed: bool,
    pub replace: bool,
    pub dry_run: bool,
    pub validate_doc: Option<PathBuf>,
}

fn flag_text(flag: &str, text: &str) -> Result<String, CadFailure> {
    if let Some(path) = text.strip_prefix('@') {
        fs::read_to_string(path).map_err(|e| {
            fail(
                "invalid_arguments",
                format!("{flag} names {path}, which cannot be read: {e}"),
            )
        })
    } else {
        Ok(text.to_owned())
    }
}

fn versions(text: &str, claim: Option<&str>) -> Result<Map<String, Value>, CadFailure> {
    let raw = flag_text("--toolchain-json", text)?;
    let raw = raw.trim();
    let pairs: Vec<(String, Value)> = if raw.starts_with('{') {
        let data: Value = serde_json::from_str(raw).map_err(|e| {
            fail(
                "invalid_arguments",
                format!("--toolchain-json is not valid JSON: {e}"),
            )
        })?;
        data.as_object()
            .ok_or_else(|| fail("invalid_arguments", "--toolchain-json must be an object"))?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    } else if let Some(version) = raw.strip_prefix("solidcraft-cli ") {
        vec![("solidcraft".to_owned(), json!(version.trim()))]
    } else {
        let pattern = Regex::new(r#"([A-Za-z0-9_.-]+)\s*[:=]\s*([0-9][^\s,;"']*)"#).unwrap();
        pattern
            .captures_iter(raw)
            .map(|m| (m[1].to_owned(), json!(&m[2])))
            .collect()
    };
    let mut found = Map::new();
    for (key, version) in pairs {
        let key = key.to_ascii_lowercase().replace('-', "_");
        let field = match key.as_str() {
            "solidcraft_cli" | "solidcraft" => "solidcraft",
            "build123d_mcp" => "build123d_mcp",
            "build123d" => "build123d",
            "bd_warehouse" => "bd_warehouse",
            "augura" => "augura",
            "source" => "source",
            _ => continue,
        };
        if found.insert(field.to_owned(), version).is_some() {
            return Err(fail(
                "toolchain",
                format!("Duplicate toolchain entry for {field}"),
            ));
        }
    }
    let inferred = if found.contains_key("solidcraft") {
        "solidcraft_cli"
    } else if found.contains_key("build123d_mcp") {
        "mcp_version_tool"
    } else {
        "importlib"
    };
    if let Some(source) = claim {
        if !["solidcraft_cli", "importlib", "mcp_version_tool"].contains(&source) {
            return Err(fail(
                "invalid_arguments",
                "Use solidcraft_cli or importlib for --toolchain-source",
            ));
        }
        if found
            .get("source")
            .is_some_and(|existing| existing != source)
        {
            return Err(fail(
                "toolchain",
                "Version evidence conflicts with --toolchain-source",
            ));
        }
    }
    found
        .entry("source")
        .or_insert(json!(claim.unwrap_or(inferred)));
    docs_cad::validate_toolchain(&Value::Object(found.clone()))
        .map_err(|e| fail("toolchain", format!("{}: {}", e.field, e.message)))?;
    Ok(found)
}

fn artifact(path: &Path, cad_dir: &Path) -> Result<Value, CadFailure> {
    let name = path
        .strip_prefix(cad_dir)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .or_else(|| {
            cad_dir
                .parent()
                .and_then(|project| path.strip_prefix(project).ok())
                .map(|relative| format!("../{}", relative.to_string_lossy().replace('\\', "/")))
        })
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    Ok(json!({"path":name,"sha256":digest(path).map_err(|e| fail("os_error", e.to_string()))?}))
}

fn export_verdict(path: &Path, sha: &str) -> Result<(), CadFailure> {
    let report: Value = serde_json::from_slice(&fs::read(path).map_err(|e| {
        fail(
            "export_unclean",
            format!("unreadable export-check report: {e}"),
        )
    })?)
    .map_err(|e| {
        fail(
            "export_unclean",
            format!("unreadable export-check report: {e}"),
        )
    })?;
    if !report.is_object() {
        return Err(fail(
            "export_unclean",
            "export-check report is not a JSON object",
        ));
    }
    let intersection = report["intersections"]
        .as_object()
        .ok_or_else(|| fail("export_unclean", "Intersection report must be an object"))?;
    if intersection.get("status") == Some(&json!("unchecked")) {
        return Err(fail(
            "export_unclean",
            "Intersection query incomplete; re-run with open3d==0.19.0",
        ));
    }
    let gates = report["gates"].as_object().ok_or_else(|| {
        fail(
            "export_unclean",
            "Export gates are missing, failed, or unchecked",
        )
    })?;
    if [
        "watertight",
        "outward_winding",
        "finite",
        "nondegenerate",
        "duplicate_faces",
        "self_intersections",
    ]
    .iter()
    .any(|k| gates.get(*k) != Some(&json!(true)))
        || gates.values().any(|v| v != true)
    {
        return Err(fail(
            "export_unclean",
            "Export gates are missing, failed, or unchecked",
        ));
    }
    if report["ok"] != true || intersection.get("status") != Some(&json!("clear")) {
        return Err(fail(
            "export_unclean",
            "Export or intersection check failed",
        ));
    }
    if intersection.get("complete") != Some(&json!(true)) {
        return Err(fail(
            "export_unclean",
            "Intersection query did not complete",
        ));
    }
    if report["source_sha256"] != sha {
        return Err(fail(
            "export_unclean",
            "Export-check source SHA does not match the exported mesh",
        ));
    }
    Ok(())
}

pub fn record(options: &RecordOptions) -> Result<Value, CadFailure> {
    if !Regex::new(r"^[a-z][a-z0-9_-]{0,63}$")
        .unwrap()
        .is_match(&options.part)
    {
        return Err(fail(
            "part_name",
            format!(
                "--part {:?} is not [a-z][a-z0-9_-] within 64 characters",
                options.part
            ),
        ));
    }
    let source = options.source.canonicalize().map_err(|_| {
        fail(
            "invalid_arguments",
            format!("--from {} is not a directory", options.source.display()),
        )
    })?;
    if !source.is_dir() {
        return Err(fail(
            "invalid_arguments",
            format!("--from {} is not a directory", source.display()),
        ));
    }
    let namespace = options
        .project_namespace
        .canonicalize()
        .unwrap_or_else(|_| options.project_namespace.clone());
    if source.starts_with(&namespace) {
        return Err(fail(
            "source_root",
            format!(
                "--from {} is under {}; export to a temporary directory",
                source.display(),
                namespace.display()
            ),
        ));
    }
    let project = options.project.canonicalize().map_err(|_| {
        fail(
            "invalid_arguments",
            format!("--project {} is not a directory", options.project.display()),
        )
    })?;
    if !project.is_dir() {
        return Err(fail(
            "invalid_arguments",
            format!("--project {} is not a directory", project.display()),
        ));
    }
    let brief = if let Some(path) = &options.brief {
        let path = project.join(path).canonicalize().map_err(|_| {
            fail(
                "brief",
                format!(
                    "--brief names {}, which does not exist",
                    project.join(path).display()
                ),
            )
        })?;
        if !path.is_file() {
            return Err(fail(
                "brief",
                format!("--brief names {}, which does not exist", path.display()),
            ));
        }
        Some(path)
    } else {
        None
    };
    let toolchain_input = options.toolchain_json.as_deref().ok_or_else(|| {
        fail(
            "toolchain_unattested",
            r#"Supply --toolchain-json "$(solidcraft-cli --version)" or version JSON from the build123d interpreter"#,
        )
    })?;
    let toolchain = versions(toolchain_input, options.toolchain_source.as_deref())?;
    let source_claim = toolchain["source"].as_str().unwrap();
    let (extension, method) = match source_claim {
        "solidcraft_cli" => ("sc", "Solidcraft CLI version supplied by the caller"),
        "mcp_version_tool" => (
            "py",
            "Legacy build123d server versions supplied by the caller",
        ),
        _ => (
            "py",
            "Python package versions supplied by the caller from importlib metadata",
        ),
    };
    let parameters = if let Some(text) = &options.parameters_json {
        let raw = flag_text("--parameters-json", text)?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| {
            fail(
                "invalid_arguments",
                format!("--parameters-json is not valid JSON: {e}"),
            )
        })?;
        if !value.is_object() {
            return Err(fail(
                "invalid_arguments",
                "--parameters-json must be a JSON object of name -> number",
            ));
        }
        Some(value)
    } else {
        None
    };
    if let Some(script) = &options.validate_doc
        && !script.is_file()
    {
        return Err(fail(
            "document",
            format!(
                "{} is missing; the record cannot be validated",
                script.display()
            ),
        ));
    }
    let objects: Vec<_> = options
        .objects
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut exports = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    for fmt in FORMATS {
        let direct = source.join(format!("{}.{fmt}", options.part));
        if direct.is_file() {
            exports.insert(fmt, direct);
            continue;
        }
        for stem in FORMATS {
            if stem == fmt {
                continue;
            }
            let alias = source.join(format!("{}.{}.{}", options.part, stem, fmt));
            if alias.is_file() {
                aliases.insert(fmt, alias.clone());
                exports.insert(fmt, alias);
                break;
            }
        }
    }
    if !exports.contains_key("step") {
        return Err(fail(
            "step_missing",
            format!(
                "no {}.step in {}; STEP is the interop format",
                options.part,
                source.display()
            ),
        ));
    }
    if !options.validate_passed {
        return Err(fail(
            "validate_first",
            "Pass --validate-passed only after the CAD kernel validated the exact design being exported",
        ));
    }
    let design_name = format!("{}.{extension}", options.part);
    let design = source.join(&design_name);
    if !design.is_file() {
        return Err(fail(
            "source",
            format!(
                "Expected {design_name} in the source directory for {source_claim}. Save a copy of the editable design there."
            ),
        ));
    }
    let mesh: Vec<_> = exports
        .iter()
        .filter(|(fmt, _)| **fmt == "stl" || **fmt == "3mf")
        .collect();
    if !mesh.is_empty() && options.export_check.is_none() {
        return Err(fail(
            "export_check",
            format!(
                "{} exported with no --export-check report",
                mesh.iter().map(|(f, _)| **f).collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    if let Some(check) = &options.export_check {
        for (_, mesh) in &mesh {
            export_verdict(
                check,
                &digest(mesh).map_err(|e| fail("export_unclean", e.to_string()))?,
            )?;
        }
    }
    if options.validate_doc.is_none() && (brief.is_none() || options.printability.is_none()) {
        return Err(fail(
            "document",
            "Provide both --brief and --printability for the standard CAD checks before moving any files.",
        ));
    }
    let cad_dir = project.join("cad");
    let mut moves: Vec<(PathBuf, PathBuf, String)> =
        vec![(design, cad_dir.join(design_name), "source".to_owned())];
    for (fmt, path) in &exports {
        moves.push((
            path.clone(),
            cad_dir.join(format!("{}.{fmt}", options.part)),
            format!("export:{fmt}"),
        ));
    }
    for (role, path, suffix) in [
        ("export_check", &options.export_check, "export-check.json"),
        ("printability", &options.printability, "printability.json"),
        ("measure", &options.measure, "measure.json"),
        ("manufacturing", &options.criteria, "manufacturing.json"),
    ] {
        if let Some(path) = path {
            moves.push((
                path.clone(),
                cad_dir
                    .join("checks")
                    .join(format!("{}.{}", options.part, suffix)),
                role.to_owned(),
            ));
        }
    }
    let mut unique = std::collections::HashSet::new();
    for (src, dst, _) in &moves {
        if !src.is_file() {
            return Err(fail(
                "destination",
                format!("{} is not a file", src.display()),
            ));
        }
        if !unique.insert(dst.clone()) {
            return Err(fail(
                "destination",
                format!("duplicate destination {}", dst.display()),
            ));
        }
        if dst.exists() && !options.replace {
            return Err(fail(
                "destination",
                format!(
                    "{} already exists; pass --replace or use a new part name",
                    dst.display()
                ),
            ));
        }
    }
    let document_path = cad_dir.join(format!("{}.cad-part.json", options.part));
    if document_path.exists() && !options.replace {
        return Err(fail(
            "destination",
            format!(
                "{} already exists; pass --replace or use a new part name",
                document_path.display()
            ),
        ));
    }
    let renamed: Vec<_> = aliases
        .iter()
        .map(|(fmt, path)| json!({"from":path,"to":format!("{}.{fmt}",options.part)}))
        .collect();
    let move_rows: Vec<_> = moves
        .iter()
        .map(|(src, dst, role)| json!({"from":src,"to":dst,"role":role}))
        .collect();
    if options.dry_run {
        return Ok(
            json!({"dry_run":true,"toolchain":toolchain.iter().filter(|(k,_)| *k != "source").map(|(k,v)|(k.clone(),v.clone())).collect::<Map<_,_>>(),"toolchain_method":method,"toolchain_source":source_claim,"renamed":renamed,"moves":move_rows}),
        );
    }
    for (src, dst, _) in &moves {
        fs::create_dir_all(dst.parent().unwrap()).map_err(|e| fail("os_error", e.to_string()))?;
        if options.replace && dst.exists() {
            fs::remove_file(dst).map_err(|e| fail("os_error", e.to_string()))?;
        }
        fs::rename(src, dst)
            .or_else(|_| {
                fs::copy(src, dst)?;
                fs::remove_file(src)
            })
            .map_err(|e| fail("os_error", e.to_string()))?;
    }
    let placed: BTreeMap<_, _> = moves
        .iter()
        .map(|(_, dst, role)| (role.as_str(), dst))
        .collect();
    let mut document = json!({"schema":"3dp/cad-part/1","name":options.part,"created_utc":utc_now(),"source":artifact(placed["source"],&cad_dir)?,"exports":[],"toolchain":toolchain,"checks":{"validate_passed":true}});
    if let Some(brief) = brief {
        document["brief"] = artifact(&brief, &cad_dir)?;
    }
    for (role, path) in &placed {
        if let Some(fmt) = role.strip_prefix("export:") {
            document["exports"].as_array_mut().unwrap().push(
                json!({"format":fmt,"object_name":options.part,"file":artifact(path,&cad_dir)?}),
            );
        }
    }
    if let Some(parameters) = parameters {
        document["parameters"] = parameters;
    }
    if !objects.is_empty() {
        document["objects"] = json!(objects);
    }
    for role in ["export_check", "printability", "measure", "manufacturing"] {
        document["checks"][role] = if let Some(path) = placed.get(role) {
            artifact(path, &cad_dir)?
        } else {
            Value::Null
        };
    }
    let mut notes = vec![options.notes.clone().unwrap_or_else(|| {
        "3dp cad record hashed the design and exports after moving them into cad/.".to_owned()
    })];
    notes.push(method.to_owned());
    for (fmt, path) in &aliases {
        notes.push(format!(
            "Renamed {} to {}.{fmt} on the way into cad/: one export call naming several formats appends each one to the whole filename.",
            path.file_name().unwrap().to_string_lossy(), options.part
        ));
    }
    document["notes"] = json!(
        notes
            .into_iter()
            .map(|s| if s.ends_with(['.', '!', '?']) {
                s
            } else {
                format!("{s}.")
            })
            .collect::<Vec<_>>()
            .join(" ")
    );
    if options.replace && document_path.exists() {
        fs::remove_file(&document_path).map_err(|e| fail("os_error", e.to_string()))?;
    }
    write_json(&document_path, &document).map_err(|e| fail("os_error", e.to_string()))?;
    let (validation, unmet) = if let Some(script) = &options.validate_doc {
        let (ok, payload) = alternate_validator(script, &document_path)?;
        let unmet: Vec<Value> = payload["gates"]
            .as_array()
            .map(|gates| {
                gates
                    .iter()
                    .filter(|gate| gate["ok"] == false)
                    .map(|gate| gate["id"].clone())
                    .collect()
            })
            .unwrap_or_default();
        if !ok {
            return Err(fail(
                "document",
                format!("the alternate validator rejected the record: {payload}"),
            ));
        }
        (payload, unmet)
    } else {
        let checked =
            docs_cad::validate(&document_path, true).map_err(|e| fail("document", e.message))?;
        let unmet: Vec<Value> = checked
            .gates
            .iter()
            .filter(|gate| gate["ok"] == false)
            .map(|gate| gate["id"].clone())
            .collect();
        (
            json!({"ok":true,"gates":checked.gates,"gates_unmet":unmet,"artifacts_unresolved":checked.unresolved}),
            unmet,
        )
    };
    if !unmet.is_empty() {
        return Err(fail(
            "document",
            format!(
                "the 3dp/cad-part/1 contract left gates unmet: {}",
                unmet
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(
        json!({"document":document_path,"toolchain":document["toolchain"].as_object().unwrap().iter().filter(|(k,_)| *k != "source").map(|(k,v)|(k.clone(),v.clone())).collect::<Map<_,_>>(),"toolchain_method":method,"toolchain_source":source_claim,"toolchain_source_in_document":true,"renamed":renamed,"moves":move_rows,"gates_unmet":[],"validate_doc":validation}),
    )
}

fn alternate_validator(script: &Path, document: &Path) -> Result<(bool, Value), CadFailure> {
    let base = std::env::temp_dir().join(format!("3dp-rs-cad-validator-{}", uuid::Uuid::new_v4()));
    let stdout = base.with_extension("out");
    let stderr = base.with_extension("err");
    let result = (|| {
        let out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stdout)
            .map_err(|e| fail("os_error", e.to_string()))?;
        let err = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stderr)
            .map_err(|e| fail("os_error", e.to_string()))?;
        let python = std::env::var_os("THREEDP_PYTHON")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "python" } else { "python3" }));
        let mut child = Command::new(python)
            .arg(script)
            .arg(document)
            .args(["--require-artifacts", "--strict"])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| fail("document", e.to_string()))?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| fail("document", e.to_string()))?
            {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(
                    "document",
                    "alternate validator timed out after 120 seconds",
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let out = fs::read_to_string(&stdout).map_err(|e| fail("document", e.to_string()))?;
        let err = fs::read_to_string(&stderr).map_err(|e| fail("document", e.to_string()))?;
        let payload=serde_json::from_str(&out).unwrap_or_else(|_|json!({"stdout":out.chars().rev().take(2000).collect::<String>().chars().rev().collect::<String>(),"stderr":err.chars().rev().take(2000).collect::<String>().chars().rev().collect::<String>()}));
        Ok((status.success(), payload))
    })();
    let _ = fs::remove_file(stdout);
    let _ = fs::remove_file(stderr);
    result
}

fn utc_now() -> String {
    let seconds = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse().ok());
    seconds
        .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
        .unwrap_or_else(Utc::now)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

pub fn self_test() -> Value {
    let mut failed = Vec::new();
    if versions("build123d-mcp: 0.2.0, build123d: 0.9.0", None).is_err() {
        failed.push("legacy toolchain text");
    }
    if versions(r#"{"build123d_mcp":"0.2","build123d":"0.9"}"#, None).is_err() {
        failed.push("legacy toolchain JSON");
    }
    if versions("build123d: 0.9", Some("mcp_version_tool")).is_ok() {
        failed.push("missing server version in legacy evidence");
    }
    if versions("solidcraft-cli 0.62.0", None).is_err() {
        failed.push("Solidcraft CLI output");
    }
    if versions(r#"{"build123d":"0.9"}"#, None).is_err() {
        failed.push("build123d package metadata");
    }
    if versions("build123d: 0.9", Some("solidcraft_cli")).is_ok() {
        failed.push("mismatched CAD evidence");
    }
    json!({"checks":6,"failed":failed})
}
