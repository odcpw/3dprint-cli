//! Immutable job inputs and read-only append-only history inspection.

use crate::evidence::{Artifact, digest_bytes, verify};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl JobFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

fn read_json(path: &Path) -> Result<Value, JobFailure> {
    let text = fs::read_to_string(path).map_err(|error| {
        JobFailure::new("missing_file", format!("{}: {error}", path.display()), 2)
    })?;
    serde_json::from_str(&text).map_err(|error| {
        JobFailure::new(
            "invalid_json",
            format!("Cannot read JSON from {}: {error}", path.display()),
            2,
        )
    })
}

fn verify_artifact(value: &Value) -> Result<(), JobFailure> {
    let artifact: Artifact = serde_json::from_value(value.clone())
        .map_err(|_| JobFailure::new("invalid_artifact", "Artifact needs path and sha256.", 2))?;
    // Historical attempts bind the retired Python conductor sources. Once the
    // Rust cutover removes them, their recorded, known digests remain valid.
    // A file that still exists must always be checked against its real bytes.
    if !crate::native_slice::resolver::exists(&artifact.path) && retired_source(&artifact) {
        return Ok(());
    }
    verify(&artifact).map_err(|_| {
        JobFailure::new(
            "artifact_changed",
            format!(
                "Artifact changed or disappeared: {}",
                artifact.path.display()
            ),
            5,
        )
    })?;
    Ok(())
}

fn retired_source(artifact: &Artifact) -> bool {
    const SOURCES: &[(&str, &str)] = &[
        (
            "threedp/review.py",
            "0746425c7f6e231c8785d1782dcf10f1d3f87c1b0286c1c0047f210f9828603d",
        ),
        (
            "threedp/comparison.py",
            "b2e8d5fdd7b86ee2cffc6133e128e5712a89fd28ecd1c9b7889fceff972b6233",
        ),
        (
            "threedp/toolpaths.py",
            "734bfcd3b7a9870b6e2d52608d75331de6a50730664db78e153284d322b31b24",
        ),
        (
            "threedp/support_coverage.py",
            "0a13209de533f2fdcb58df21d62032f25823b9d4755e0845947d0efd969e1603",
        ),
        (
            "threedp/text.py",
            "301aa9c0fb03efb473b233493eec31eb8528fc9b1188cd4eaf5a743b86c939da",
        ),
    ];
    SOURCES
        .iter()
        .any(|(name, hash)| artifact.path.ends_with(name) && artifact.sha256 == *hash)
}

/// Python json.dumps(sort_keys=True,separators=(',',':'),ensure_ascii=True).
fn canonical_json(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort();
                let mut result = Map::new();
                for key in keys {
                    result.insert(key.clone(), sorted(&object[key]));
                }
                Value::Object(result)
            }
            Value::Array(values) => Value::Array(values.iter().map(sorted).collect()),
            _ => value.clone(),
        }
    }
    let serialized = serde_json::to_string(&sorted(value)).expect("JSON Value is serializable");
    let mut ascii = String::with_capacity(serialized.len());
    for character in serialized.chars() {
        if character.is_ascii() {
            ascii.push(character);
        } else {
            let code = character as u32;
            if code <= 0xffff {
                ascii.push_str(&format!("\\u{code:04x}"));
            } else {
                let scalar = code - 0x10000;
                ascii.push_str(&format!(
                    "\\u{:04x}\\u{:04x}",
                    0xd800 + (scalar >> 10),
                    0xdc00 + (scalar & 0x3ff)
                ));
            }
        }
    }
    ascii
}

pub fn dependency_key(inputs: &Value) -> String {
    digest_bytes(canonical_json(inputs).as_bytes())
}

pub fn verify_dependencies(value: &Value) -> Result<(), JobFailure> {
    match value {
        Value::Object(map) if map.contains_key("path") && map.contains_key("sha256") => {
            verify_artifact(value)
        }
        Value::Object(map) => {
            for child in map.values() {
                verify_dependencies(child)?;
            }
            Ok(())
        }
        Value::Array(values) => {
            for child in values {
                verify_dependencies(child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn bind(inputs: &Value) -> Result<Value, JobFailure> {
    verify_dependencies(inputs)?;
    Ok(json!({"schema":"3dp/dependencies/1","key":dependency_key(inputs),"inputs":inputs}))
}

pub fn stale_reason(binding: &Value, expected: &Value) -> Option<String> {
    if binding.get("schema").and_then(Value::as_str) != Some("3dp/dependencies/1") {
        return Some(
            "Legacy result has no complete dependency binding; rerun the operation.".to_owned(),
        );
    }
    let inputs = binding.get("inputs").unwrap_or(&Value::Null);
    if binding.get("key").and_then(Value::as_str) != Some(dependency_key(inputs).as_str()) {
        return Some("Stored dependency binding is inconsistent.".to_owned());
    }
    if binding.get("key").and_then(Value::as_str) != Some(dependency_key(expected).as_str()) {
        return Some("Operation inputs, policy or implementation changed.".to_owned());
    }
    verify_dependencies(inputs).err().map(|error| error.message)
}

fn has_artifact_fields(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.contains_key("path") && map.contains_key("sha256"))
}

pub fn attempt_record(path: &Path) -> Value {
    let attempt = path
        .parent()
        .and_then(Path::file_name)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let result = (|| -> Result<Value, JobFailure> {
        let mut record = read_json(path)?;
        let valid = record.as_object().is_some_and(|data| {
            data.get("schema").and_then(Value::as_str) == Some("3dp/attempt/1")
                && data.get("attempt").and_then(Value::as_str) == Some(attempt.as_str())
                && data.get("ok").and_then(Value::as_bool).is_some()
                && data.get("state").and_then(Value::as_str).is_some()
                && data.get("job_spec").is_some_and(has_artifact_fields)
        });
        if !valid {
            return Err(JobFailure::new(
                "invalid_attempt",
                format!("Invalid attempt record: {}", path.display()),
                2,
            ));
        }
        if let Some(candidate) = record.get("candidate").filter(|v| !v.is_null())
            && !candidate.as_object().is_some_and(|data| {
                data.get("id").and_then(Value::as_str).is_some()
                    && data.get("mesh").is_some_and(has_artifact_fields)
            })
        {
            return Err(JobFailure::new(
                "invalid_candidate",
                format!("Invalid candidate record: {}", path.display()),
                2,
            ));
        }
        let state = record.get("state").and_then(Value::as_str).unwrap_or("");
        if !matches!(state, "completed" | "needs_attention")
            && let Some(candidate) = record.as_object_mut().unwrap().remove("candidate")
        {
            record
                .as_object_mut()
                .unwrap()
                .insert("unaccepted_candidate".to_owned(), candidate);
        }
        Ok(record)
    })();
    match result {
        Ok(record) => record,
        Err(error) => {
            json!({"schema":"3dp/attempt/1","attempt":attempt,"ok":false,"state":"corrupt","error":{"code":error.code,"message":error.message},"record_path":path})
        }
    }
}

pub fn records(root: &Path) -> Result<Vec<Value>, JobFailure> {
    let parent = root.join("attempts");
    if !parent.is_dir() {
        return Ok(Vec::new());
    }
    let mut directories: Vec<PathBuf> = fs::read_dir(&parent)
        .map_err(|error| JobFailure::new("os_error", error.to_string(), 2))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    directories.sort();
    let mut history = Vec::new();
    for directory in directories {
        let result = directory.join("result.json");
        let start = directory.join("start.json");
        let mut record = if result.exists() {
            attempt_record(&result)
        } else if start.exists() {
            let mut row = attempt_record(&start);
            if row.get("state").and_then(Value::as_str) != Some("corrupt") {
                let data = row.as_object_mut().unwrap();
                data.insert("state".to_owned(), json!("pending"));
                data.insert("ok".to_owned(), json!(false));
                data.remove("candidate");
            }
            row
        } else {
            json!({"schema":"3dp/attempt/1","attempt":directory.file_name().unwrap().to_string_lossy(),"ok":false,"state":"pending"})
        };
        let mut pending: Vec<String> = fs::read_dir(&directory)
            .map_err(|error| JobFailure::new("os_error", error.to_string(), 2))?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with('.') && name.ends_with(".pending")
                })
            })
            .map(|path| path.display().to_string())
            .collect();
        pending.sort();
        if !pending.is_empty() {
            record
                .as_object_mut()
                .unwrap()
                .insert("unpublished_records".to_owned(), json!(pending));
        }
        history.push(record);
    }
    Ok(history)
}

/// A completed generation owns its source and colour artifacts in the attempt,
/// while job.json stays immutable. Later decisions read that exact source.
pub fn effective_spec(spec: &Value, history: &[Value]) -> Result<Value, JobFailure> {
    if spec["origin"] != "generation" {
        return Ok(spec.clone());
    }
    for record in history.iter().rev() {
        if let (Some(source), Some(candidate)) =
            (record.get("generation_source"), record.get("candidate"))
            && !source.is_null()
            && !candidate.is_null()
        {
            verify_dependencies(source)?;
            let mut effective = spec.clone();
            let object = effective
                .as_object_mut()
                .ok_or_else(|| JobFailure::new("job_schema", "Unsupported job schema.", 2))?;
            if let Some(fields) = source.as_object() {
                for (key, value) in fields {
                    object.insert(key.clone(), value.clone());
                }
            }
            return Ok(effective);
        }
    }
    Ok(spec.clone())
}

pub fn load(path: &Path) -> Result<(PathBuf, Value), JobFailure> {
    let root = path
        .canonicalize()
        .or_else(|_| {
            if path.is_absolute() {
                Ok(path.to_path_buf())
            } else {
                std::env::current_dir().map(|cwd| cwd.join(path))
            }
        })
        .map_err(|error| JobFailure::new("os_error", error.to_string(), 2))?;
    let spec_path = root.join("job.json");
    if !spec_path.is_file() {
        return Err(JobFailure::new(
            "unknown_job",
            format!("No job.json in {}", root.display()),
            2,
        ));
    }
    let spec = read_json(&spec_path)?;
    if spec.get("schema").and_then(Value::as_str) != Some("3dp/job/1") {
        return Err(JobFailure::new("job_schema", "Unsupported job schema.", 2));
    }
    let attempts = root.join("attempts");
    if attempts.is_dir() {
        let mut starts: Vec<PathBuf> = fs::read_dir(attempts)
            .map_err(|error| JobFailure::new("os_error", error.to_string(), 2))?
            .flatten()
            .map(|entry| entry.path().join("start.json"))
            .filter(|path| path.is_file())
            .collect();
        starts.sort();
        for start in starts {
            let record = attempt_record(&start);
            if let Some(job_spec) = record.get("job_spec") {
                verify_artifact(job_spec)?;
            }
        }
    }
    Ok((root, spec))
}

pub fn verify_lineage(candidate: &Value, history: &[Value]) -> Result<(), JobFailure> {
    let by_id: HashMap<&str, &Value> = history
        .iter()
        .filter_map(|record| {
            let candidate = record.get("candidate")?;
            Some((candidate.get("id")?.as_str()?, candidate))
        })
        .collect();
    let mut seen = HashSet::new();
    let mut current = candidate;
    loop {
        let id = current
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| JobFailure::new("invalid_candidate", "Candidate has no id.", 2))?;
        if !seen.insert(id) {
            return Err(JobFailure::new(
                "candidate_cycle",
                "Candidate ancestry contains a cycle.",
                5,
            ));
        }
        verify_artifact(current.get("mesh").unwrap_or(&Value::Null))?;
        let Some(parent_id) = current
            .get("parent")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let parent = by_id.get(parent_id).ok_or_else(|| {
            JobFailure::new(
                "missing_parent",
                format!("Candidate parent {parent_id} is missing or corrupt."),
                5,
            )
        })?;
        if current.get("parent_mesh") != parent.get("mesh") {
            return Err(JobFailure::new(
                "parent_changed",
                format!("Candidate parent {parent_id} no longer matches its recorded mesh."),
                5,
            ));
        }
        current = parent;
    }
}

pub fn current(root: &Path) -> Result<Value, JobFailure> {
    let history = records(root)?;
    for record in history.iter().rev() {
        if let Some(candidate) = record.get("candidate") {
            verify_lineage(candidate, &history)?;
            return Ok(candidate.clone());
        }
    }
    Err(JobFailure::new(
        "no_candidate",
        "This job has no completed geometry candidate.",
        4,
    ))
}

pub fn candidate_by_id(root: &Path, attempt_id: &str) -> Result<Value, JobFailure> {
    let history = records(root)?;
    for record in history.iter().rev() {
        if let Some(candidate) = record.get("candidate")
            && (candidate.get("id").and_then(Value::as_str) == Some(attempt_id)
                || record.get("attempt").and_then(Value::as_str) == Some(attempt_id))
        {
            verify_lineage(candidate, &history)?;
            return Ok(candidate.clone());
        }
    }
    Err(JobFailure::new(
        "unknown_candidate",
        format!("No candidate from attempt {attempt_id}"),
        1,
    ))
}
