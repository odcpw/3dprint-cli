//! Content-addressed archive for exact slices, context, photos and observations.

use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{CaptureError, Result, io_error};

pub const PHOTO_STAGES: &[&str] = &[
    "on-bed",
    "before-removal",
    "after-removal",
    "after-finishing",
];
pub const PHOTO_VIEWS: &[&str] = &[
    "overview", "top", "bottom", "front", "back", "left", "right", "oblique", "detail", "scale",
];

pub fn stamp() -> Value {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    #[cfg(unix)]
    let monotonic_ns = {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe {
            libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        }
        (ts.tv_sec as i128) * 1_000_000_000 + ts.tv_nsec as i128
    };
    #[cfg(not(unix))]
    let monotonic_ns = 0_i128;
    json!({"utc": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false),
        "unix_ns": since.as_nanos(), "monotonic_ns": monotonic_ns, "deterministic": false})
}

pub fn identifier(prefix: &str) -> String {
    format!(
        "{}-{}-{}",
        prefix,
        Utc::now().format("%Y%m%dT%H%M%SZ"),
        &Uuid::new_v4().simple().to_string()[..8]
    )
}

pub fn safe_id(value: &str) -> Result<&str> {
    let good = value.len() <= 120
        && !value.is_empty()
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if good {
        Ok(value)
    } else {
        Err(CaptureError::new(
            "invalid_id",
            "Use a short identifier containing letters, digits, dots, hyphens or underscores.",
            2,
        ))
    }
}

pub fn read(path: &Path) -> Result<Value> {
    let file = File::open(path).map_err(io_error)?;
    serde_json::from_reader(file).map_err(|e| {
        CaptureError::new(
            "capture_json_invalid",
            format!("{}: {e}", path.display()),
            2,
        )
    })
}

pub fn write(path: &Path, data: &Value) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| CaptureError::new("capture_path_invalid", path.display().to_string(), 2))?;
    fs::create_dir_all(parent).map_err(io_error)?;
    let name = path
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("record");
    let temp = parent.join(format!(".{name}.{}.tmp", Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io_error)?;
        serde_json::to_writer_pretty(&mut file, data)
            .map_err(|e| CaptureError::new("capture_json_invalid", e.to_string(), 2))?;
        file.write_all(b"\n").map_err(io_error)?;
        file.flush().map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        fs::rename(&temp, path).map_err(io_error)
    })();
    let _ = fs::remove_file(temp);
    result
}

pub fn sha(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(io_error)?;
    let mut hash = Sha256::new();
    let mut bytes = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut bytes).map_err(io_error)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn reference(path: &Path, root: &Path) -> Result<Value> {
    let relative = path.strip_prefix(root).map_err(|_| {
        CaptureError::new("capture_path_invalid", "Artifact is outside archive.", 5)
    })?;
    Ok(
        json!({"path": relative.to_string_lossy().replace('\\', "/"),
        "sha256": sha(path)?, "bytes": fs::metadata(path).map_err(io_error)?.len()}),
    )
}

pub fn resolve_ref(record: &Value, root: &Path) -> Result<PathBuf> {
    let raw = record.get("path").and_then(Value::as_str).ok_or_else(|| {
        CaptureError::new(
            "capture_artifact_changed",
            "Missing capture artifact path.",
            5,
        )
    })?;
    let relative = Path::new(raw);
    if relative.is_absolute()
        || relative
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(CaptureError::new(
            "capture_artifact_changed",
            format!("Escaping capture artifact: {raw}"),
            5,
        ));
    }
    let path = root.join(relative);
    let canonical_root = root.canonicalize().map_err(io_error)?;
    let canonical_path = path.canonicalize().map_err(|_| {
        CaptureError::new(
            "capture_artifact_changed",
            format!("Missing capture artifact: {raw}"),
            5,
        )
    })?;
    let expected = record
        .get("sha256")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !canonical_path.starts_with(canonical_root)
        || !canonical_path.is_file()
        || sha(&canonical_path)? != expected
    {
        return Err(CaptureError::new(
            "capture_artifact_changed",
            format!("Missing, changed or escaping capture artifact: {raw}"),
            5,
        ));
    }
    Ok(canonical_path)
}

pub fn json_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    if !dir.exists() {
        return Ok(found);
    }
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        if path.is_file() && path.extension().is_some_and(|x| x == "json") {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(root.as_ref()).map_err(io_error)?;
        let root = root.as_ref().canonicalize().map_err(io_error)?;
        for part in ["blobs", "inputs", "runs", "sessions"] {
            fs::create_dir_all(root.join(part)).map_err(io_error)?;
        }
        Ok(Self { root })
    }

    pub fn blob(&self, source: &Path) -> Result<Value> {
        if !source.is_file() {
            return Err(CaptureError::new(
                "missing_file",
                format!("No input file at {}.", source.display()),
                2,
            ));
        }
        let before = fs::metadata(source).map_err(io_error)?;
        let temp = self
            .root
            .join("blobs")
            .join(format!(".{}.tmp", Uuid::new_v4().simple()));
        let result = (|| {
            let mut src = File::open(source).map_err(io_error)?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(io_error)?;
            std::io::copy(&mut src, &mut dst).map_err(io_error)?;
            dst.flush().map_err(io_error)?;
            dst.sync_all().map_err(io_error)?;
            let after = fs::metadata(source).map_err(io_error)?;
            if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
                return Err(CaptureError::new(
                    "input_changed",
                    format!("Input changed during capture: {}", source.display()),
                    5,
                ));
            }
            let digest = sha(&temp)?;
            let target = self.root.join("blobs").join(&digest);
            if target.exists() {
                if sha(&target)? != digest {
                    return Err(CaptureError::new(
                        "capture_artifact_changed",
                        format!("Corrupted archive blob {}", target.display()),
                        5,
                    ));
                }
            } else {
                fs::rename(&temp, &target).map_err(io_error)?;
            }
            let mut record = reference(&target, &self.root)?;
            record["original_name"] =
                json!(source.file_name().and_then(|x| x.to_str()).unwrap_or(""));
            Ok(record)
        })();
        let _ = fs::remove_file(temp);
        result
    }

    pub fn prepare(
        &self,
        source: &Path,
        context: &Path,
        assets: &[PathBuf],
        prediction: Option<&Path>,
    ) -> Result<Value> {
        self.prepare_checked(source, context, assets, prediction, |_| Ok(()))
    }

    /// Validate the actual assembled archive record before it becomes visible
    /// to matchers. A rejection leaves content-addressed blobs, never an input
    /// record that would require racy deletion after publication.
    pub(crate) fn prepare_checked(
        &self,
        source: &Path,
        context: &Path,
        assets: &[PathBuf],
        prediction: Option<&Path>,
        validate: impl FnOnce(&Value) -> Result<()>,
    ) -> Result<Value> {
        let data = read(context)?;
        self.validate_context(&data, true)?;
        let source = if source.is_dir() {
            let mut gcode = fs::read_dir(source)
                .map_err(io_error)?
                .filter_map(|x| x.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "gcode"))
                .collect::<Vec<_>>();
            if gcode.len() != 1 {
                return Err(CaptureError::new(
                    "ambiguous_source",
                    "The slice directory must hold exactly one G-code.",
                    2,
                ));
            }
            gcode.remove(0)
        } else {
            source.to_path_buf()
        };
        let source_ref = self.blob(&source)?;
        let mut gathered = VecDeque::from([context.to_path_buf()]);
        gathered.extend(assets.iter().cloned());
        if let Some(p) = prediction {
            gathered.push_back(p.to_path_buf());
        }
        for name in [
            "slice-record.json",
            "summary.json",
            "run.json",
            "selection.json",
        ] {
            let path = source.parent().unwrap_or(Path::new(".")).join(name);
            if path.is_file() {
                gathered.push_back(path);
            }
        }
        let mut seen = BTreeSet::new();
        let mut archive = Vec::new();
        let mut unavailable = Vec::new();
        let context = context.canonicalize().map_err(io_error)?;
        let source = source.canonicalize().map_err(io_error)?;
        while let Some(raw) = gathered.pop_front() {
            let path = raw.canonicalize().map_err(io_error)?;
            if !seen.insert(path.clone()) || path == source {
                continue;
            }
            if seen.len() > 512 {
                return Err(CaptureError::new(
                    "input_budget",
                    "More than 512 input artifacts; provide a smaller explicit package.",
                    2,
                ));
            }
            let mut item = self.blob(&path)?;
            if path != context {
                item["origin"] = json!(path.to_string_lossy());
                archive.push(item);
            }
            if path.extension().is_some_and(|x| x == "json") {
                let json = read(&path)?;
                collect_refs(&json, &path, &mut gathered, &mut unavailable)?;
            }
        }
        let pred = if let Some(path) = prediction {
            let report = read(path)?;
            if report.get("prediction_kind").and_then(Value::as_str) == Some("retrospective_replay")
            {
                return Err(CaptureError::new(
                    "retrospective_prediction",
                    "A replay cannot be registered as a before-print prediction.",
                    1,
                ));
            }
            if report.pointer("/gcode/sha256") != source_ref.get("sha256") {
                return Err(CaptureError::new(
                    "prediction_mismatch",
                    "The prediction does not describe this exact G-code.",
                    5,
                ));
            }
            super::study_bridge::study_context(data.clone(), &report)?;
            Some(self.blob(path)?)
        } else {
            None
        };
        let record = json!({"schema": "3dp/capture-input/1", "id": identifier("input"), "gcode": source_ref,
            "context": data, "context_file": self.blob(&context)?, "assets": archive,
            "unavailable_referenced_assets": unavailable, "prediction_before_print": pred, "meta": stamp()});
        let path = self.root.join("inputs").join(format!(
            "{}.json",
            record["id"].as_str().unwrap_or_default()
        ));
        validate(&record)?;
        write(&path, &record)?;
        let mut result = record;
        result["record"] = reference(&path, &self.root)?;
        Ok(result)
    }

    fn validate_context(&self, data: &Value, distinct: bool) -> Result<()> {
        if data.get("schema").and_then(Value::as_str) != Some("3dp/capture-context/1")
            || data
                .get("project")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err(CaptureError::new(
                "invalid_context",
                "Context needs schema 3dp/capture-context/1 and project.",
                2,
            ));
        }
        let specimens = data
            .get("specimens")
            .and_then(Value::as_array)
            .filter(|x| !x.is_empty())
            .ok_or_else(|| {
                CaptureError::new(
                    "invalid_context",
                    "List the physical specimens in context.specimens.",
                    2,
                )
            })?;
        let mut ids = BTreeSet::new();
        for specimen in specimens {
            let id = specimen.get("id").and_then(Value::as_str).ok_or_else(|| {
                CaptureError::new(
                    "invalid_context",
                    "Each specimen must be an object with an id.",
                    2,
                )
            })?;
            safe_id(id)?;
            if distinct && !ids.insert(id) {
                return Err(CaptureError::new(
                    "invalid_context",
                    "Specimen IDs must be distinct within the plate.",
                    2,
                ));
            }
        }
        Ok(())
    }

    pub fn match_gcode(&self, digest: &str) -> Result<Vec<Value>> {
        let mut found = Vec::new();
        for path in json_paths(&self.root.join("inputs"))? {
            let data = read(&path)?;
            if data.pointer("/gcode/sha256").and_then(Value::as_str) == Some(digest) {
                found.push(reference(&path, &self.root)?);
            }
        }
        Ok(found)
    }

    pub fn run_path(&self, run: &str) -> Result<PathBuf> {
        let path = self.root.join("runs").join(safe_id(run)?);
        if !path.join("run.json").is_file() {
            return Err(CaptureError::new(
                "missing_run",
                format!("No captured run {run}."),
                2,
            ));
        }
        Ok(path)
    }

    pub fn input_refs(&self, run: &str) -> Result<Vec<Value>> {
        let base = self.run_path(run)?;
        let selection = base.join("input-selection.json");
        if selection.is_file() {
            return Ok(vec![read(&selection)?["input"].clone()]);
        }
        Ok(read(&base.join("run.json"))?
            .get("input_matches")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub fn context(&self, run: &str) -> Result<Option<Value>> {
        let base = self.run_path(run)?;
        let label = base.join("context.json");
        if label.is_file() {
            let record = read(&label)?;
            return Ok(Some(read(&resolve_ref(&record["original"], &self.root)?)?));
        }
        let matches = self.input_refs(run)?;
        if matches.len() == 1 {
            let prepared = read(&resolve_ref(&matches[0], &self.root)?)?;
            return Ok(Some(prepared["context"].clone()));
        }
        Ok(None)
    }

    pub fn local_context(&self, run: &str) -> Result<Value> {
        let mut context = self.context(run)?.unwrap_or_else(|| json!({}));
        fn visit(value: &mut Value, root: &Path) -> Result<()> {
            match value {
                Value::Object(fields) => {
                    if let (Some(_), Some(digest)) = (
                        fields.get("path").and_then(Value::as_str),
                        fields.get("sha256").and_then(Value::as_str),
                    ) {
                        let blob = root.join("blobs").join(digest);
                        if blob.is_file() {
                            if sha(&blob)? != digest {
                                return Err(CaptureError::new(
                                    "capture_artifact_changed",
                                    "Context asset has changed.",
                                    5,
                                ));
                            }
                            fields.insert("path".into(), json!(blob.to_string_lossy()));
                        }
                    }
                    for child in fields.values_mut() {
                        visit(child, root)?;
                    }
                }
                Value::Array(items) => {
                    for child in items {
                        visit(child, root)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        visit(&mut context, &self.root)?;
        Ok(context)
    }

    pub fn check_specimen(&self, run: &str, specimen: &str) -> Result<()> {
        safe_id(specimen)?;
        if let Some(context) = self.context(run)? {
            let matches = context
                .get("specimens")
                .and_then(Value::as_array)
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|x| x.get("id").and_then(Value::as_str) == Some(specimen))
                });
            if !matches {
                return Err(CaptureError::new(
                    "specimen_mismatch",
                    "Specimen is not declared in the run context.",
                    5,
                ));
            }
        }
        Ok(())
    }

    pub fn attach(
        &self,
        run: &str,
        specimen: &str,
        stage: &str,
        view: &str,
        files: &[PathBuf],
        note: &str,
    ) -> Result<Vec<Value>> {
        let base = self.run_path(run)?;
        self.check_specimen(run, specimen)?;
        if !PHOTO_STAGES.contains(&stage) || !PHOTO_VIEWS.contains(&view) {
            return Err(CaptureError::new(
                "invalid_photo_label",
                "Choose a documented photo stage and view.",
                2,
            ));
        }
        if files.is_empty() {
            return Err(CaptureError::new(
                "missing_input",
                "Provide original photo files.",
                2,
            ));
        }
        let mut records = Vec::new();
        for file in files {
            let record = json!({"schema": "3dp/capture-photo/1", "id": identifier("photo"),
                "run": run, "specimen": specimen, "stage": stage, "view": view, "note": note,
                "original": self.blob(file)?, "meta": stamp()});
            let target = base.join("photos").join(format!(
                "{}.json",
                record["id"].as_str().unwrap_or_default()
            ));
            write(&target, &record)?;
            records.push(record);
        }
        Ok(records)
    }

    pub fn observe(&self, run: &str, specimen: &str, source: &Path) -> Result<Value> {
        let base = self.run_path(run)?;
        self.check_specimen(run, specimen)?;
        let data = read(source)?;
        let rows = data
            .get("observations")
            .and_then(Value::as_array)
            .filter(|_| {
                data.get("schema").and_then(Value::as_str) == Some("3dp/print-observation/1")
            })
            .ok_or_else(|| {
                CaptureError::new(
                    "invalid_observation",
                    "Use schema 3dp/print-observation/1 with observations[].",
                    2,
                )
            })?;
        let mut photo_records = Vec::new();
        for row in rows {
            if !row.is_object() {
                return Err(CaptureError::new(
                    "invalid_observation",
                    "Observation entries must be objects.",
                    2,
                ));
            }
            if ["feature", "kind", "method"].iter().any(|key| {
                row.get(key)
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
            }) {
                return Err(CaptureError::new(
                    "invalid_observation",
                    "Each observation needs feature, kind and method.",
                    2,
                ));
            }
            if let Some(value) = row.get("value") {
                if value.as_f64().is_none_or(|v| !v.is_finite()) {
                    return Err(CaptureError::new(
                        "invalid_observation",
                        "Measured values must be finite numbers.",
                        2,
                    ));
                }
                if row.get("uncertainty").is_some_and(|x| {
                    !x.is_null() && x.as_f64().is_none_or(|v| !v.is_finite() || v < 0.0)
                }) {
                    return Err(CaptureError::new(
                        "invalid_observation",
                        "Uncertainty must be nonnegative, or null when unknown.",
                        2,
                    ));
                }
                if row
                    .get("unit")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    return Err(CaptureError::new(
                        "invalid_observation",
                        "Measured values need a unit.",
                        2,
                    ));
                }
            }
            if let Some(photos) = row.get("photos").and_then(Value::as_array) {
                for photo in photos {
                    let photo = photo.as_str().ok_or_else(|| {
                        CaptureError::new("invalid_id", "Photo IDs must be strings.", 2)
                    })?;
                    let path = base
                        .join("photos")
                        .join(format!("{}.json", safe_id(photo)?));
                    if !path.is_file() {
                        return Err(CaptureError::new(
                            "photo_mismatch",
                            "Observation photo must belong to the same run and specimen.",
                            5,
                        ));
                    }
                    let doc = read(&path)?;
                    if doc.get("specimen").and_then(Value::as_str) != Some(specimen) {
                        return Err(CaptureError::new(
                            "photo_mismatch",
                            "Observation photo must belong to the same run and specimen.",
                            5,
                        ));
                    }
                    resolve_ref(&doc["original"], &self.root)?;
                    photo_records.push(reference(&path, &self.root)?);
                }
            }
        }
        let record = json!({"schema": "3dp/capture-observation/1", "id": identifier("observation"),
            "run": run, "specimen": specimen, "source": self.blob(source)?, "data": data,
            "photo_records": photo_records, "meta": stamp()});
        write(
            &base.join("observations").join(format!(
                "{}.json",
                record["id"].as_str().unwrap_or_default()
            )),
            &record,
        )?;
        Ok(record)
    }

    pub fn label(&self, run: &str, source: &Path) -> Result<Value> {
        let base = self.run_path(run)?;
        let target = base.join("context.json");
        if target.exists() {
            return Err(CaptureError::new(
                "context_exists",
                "This run already has a context record; preserve it and add an observation correction.",
                5,
            ));
        }
        let data = read(source)?;
        self.validate_context(&data, true)?;
        let record = json!({"schema": "3dp/capture-label/1", "run": run, "retrospective": true,
            "original": self.blob(source)?, "meta": stamp()});
        write(&target, &record)?;
        Ok(record)
    }

    pub fn bind(&self, run: &str, input_id: &str) -> Result<Value> {
        let base = self.run_path(run)?;
        let target = base.join("input-selection.json");
        if target.exists() {
            return Err(CaptureError::new(
                "input_already_selected",
                "This run already has an explicit input selection.",
                5,
            ));
        }
        let record = read(&base.join("run.json"))?;
        let path = self
            .root
            .join("inputs")
            .join(format!("{}.json", safe_id(input_id)?));
        let prepared = read(&path)?;
        if prepared.pointer("/gcode/sha256") != record.pointer("/gcode/sha256") {
            return Err(CaptureError::new(
                "input_mismatch",
                "Selected input and captured G-code hashes differ.",
                5,
            ));
        }
        if prepared.pointer("/meta/unix_ns").and_then(Value::as_u64)
            > record
                .pointer("/meta/first_seen/unix_ns")
                .and_then(Value::as_u64)
        {
            return Err(CaptureError::new(
                "retrospective_input",
                "This input was registered after the run was first seen.",
                1,
            ));
        }
        let ids: BTreeSet<&str> = prepared
            .pointer("/context/specimens")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|x| x.get("id").and_then(Value::as_str))
            .collect();
        for dir in ["photos", "observations"] {
            for entry in json_paths(&base.join(dir))? {
                let specimen = read(&entry)?
                    .get("specimen")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !ids.contains(specimen.as_str()) {
                    return Err(CaptureError::new(
                        "specimen_mismatch",
                        "Existing evidence has a specimen absent from this input.",
                        5,
                    ));
                }
            }
        }
        let output = json!({"schema": "3dp/capture-input-selection/1", "run": run, "input": reference(&path, &self.root)?,
            "explicit_after_run_selection": true, "meta": stamp()});
        write(&target, &output)?;
        Ok(output)
    }

    pub fn dataset(&self) -> Result<Value> {
        let mut rows = Vec::new();
        let runs = self.root.join("runs");
        for entry in fs::read_dir(runs).map_err(io_error)? {
            let base = entry.map_err(io_error)?.path();
            let path = base.join("run.json");
            if !path.is_file() {
                continue;
            }
            let run = read(&path)?;
            if run.get("state").and_then(Value::as_str) != Some("captured") {
                continue;
            }
            let id = run.get("id").and_then(Value::as_str).unwrap_or_default();
            let context = self.context(id)?.unwrap_or_else(|| json!({}));
            let group = context
                .get("validation_group")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .or_else(|| {
                    context
                        .get("project")
                        .and_then(Value::as_str)
                        .filter(|x| !x.is_empty())
                })
                .or_else(|| run.pointer("/gcode/sha256").and_then(Value::as_str))
                .unwrap_or(id);
            let digest = Sha256::digest(group.as_bytes());
            let holdout = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 5 == 0;
            for observation in json_paths(&base.join("observations"))? {
                let doc = read(&observation)?;
                rows.push(json!({"run": id, "specimen": doc["specimen"], "outcome": run.get("outcome"),
                    "validation_group": group, "split": if holdout { "validation" } else { "fit" },
                    "run_record": reference(&path, &self.root)?, "observation": reference(&observation, &self.root)?,
                    "gcode": run.get("gcode"), "input_matches": run.get("input_matches"),
                    "selected_inputs": self.input_refs(id)?, "capture_quality": run.get("quality"), "data": doc["data"]}));
            }
        }
        rows.sort_by(|a, b| {
            (a["run"].as_str(), a["observation"]["path"].as_str())
                .cmp(&(b["run"].as_str(), b["observation"]["path"].as_str()))
        });
        Ok(
            json!({"schema": "3dp/capture-dataset/1", "rows": rows, "meta": stamp(),
            "policy": "Only completed captures. Stable split by design family/project, never by photo. Small datasets may have no validation groups. Missing uncertainty, identity or capture coverage must be resolved before fitting; no parameter is automatically promoted."}),
        )
    }

    pub fn verify_run(&self, run: &str) -> Result<Value> {
        let base = self.run_path(run)?;
        let mut checked = 0_u64;
        fn visit(value: &Value, root: &Path, checked: &mut u64) -> Result<()> {
            match value {
                Value::Object(map) => {
                    if map.contains_key("path") && map.contains_key("sha256") {
                        resolve_ref(value, root)?;
                        *checked += 1;
                    }
                    for child in map.values() {
                        visit(child, root, checked)?;
                    }
                }
                Value::Array(items) => {
                    for child in items {
                        visit(child, root, checked)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        let mut paths = vec![base.join("run.json")];
        for name in ["context.json", "input-selection.json"] {
            let p = base.join(name);
            if p.is_file() {
                paths.push(p);
            }
        }
        for name in ["camera", "photos", "observations"] {
            paths.extend(json_paths(&base.join(name))?);
        }
        for path in paths {
            visit(&read(&path)?, &self.root, &mut checked)?;
        }
        for item in self.input_refs(run)? {
            visit(
                &read(&resolve_ref(&item, &self.root)?)?,
                &self.root,
                &mut checked,
            )?;
        }
        let run_record = read(&base.join("run.json"))?;
        if let Some(frames) = run_record
            .get("camera_before_print")
            .and_then(Value::as_array)
        {
            for item in frames {
                visit(
                    &read(&resolve_ref(item, &self.root)?)?,
                    &self.root,
                    &mut checked,
                )?;
            }
        }
        Ok(json!({"run": run, "artifacts_checked": checked, "state": run_record.get("state")}))
    }

    pub fn status(&self) -> Result<Value> {
        let health_path = self.root.join("health.json");
        let health = if health_path.is_file() {
            read(&health_path)?
        } else {
            Value::Null
        };
        let mut paths = Vec::new();
        for entry in fs::read_dir(self.root.join("runs")).map_err(io_error)? {
            let path = entry.map_err(io_error)?.path().join("run.json");
            if path.is_file() {
                paths.push(path);
            }
        }
        paths.sort();
        let mut runs = Vec::new();
        for path in paths.iter().rev().take(20).rev() {
            let record = read(path)?;
            let mut row = serde_json::Map::new();
            for key in ["id", "filename", "state", "outcome", "quality", "storage"] {
                row.insert(
                    key.to_string(),
                    record.get(key).cloned().unwrap_or(Value::Null),
                );
            }
            runs.push(Value::Object(row));
        }
        Ok(json!({"health": health, "runs": runs}))
    }
}

fn collect_refs(
    value: &Value,
    source: &Path,
    gathered: &mut VecDeque<PathBuf>,
    unavailable: &mut Vec<Value>,
) -> Result<()> {
    match value {
        Value::Object(map) => {
            if let (Some(path), Some(expected)) = (
                map.get("path").and_then(Value::as_str),
                map.get("sha256").and_then(Value::as_str),
            ) {
                let raw = Path::new(path);
                let target = if raw.is_absolute() {
                    raw.to_path_buf()
                } else {
                    source.parent().unwrap_or(Path::new(".")).join(raw)
                };
                if target.is_file() {
                    if sha(&target)? != expected {
                        return Err(CaptureError::new(
                            "input_changed",
                            format!("Artifact differs from its record: {}", target.display()),
                            5,
                        ));
                    }
                    gathered.push_back(target);
                } else {
                    unavailable.push(
                        json!({"path": target.to_string_lossy(), "expected_sha256": expected}),
                    );
                }
            }
            for child in map.values() {
                collect_refs(child, source, gathered, unavailable)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_refs(child, source, gathered, unavailable)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "Retained failed capture publication test: {}",
                    self.0.display()
                );
            } else {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
    }

    #[test]
    fn checked_preparation_rejection_never_publishes_or_disturbs_prior_records() {
        let temp =
            Temp(std::env::temp_dir().join(format!("fs15-prepublication-{}", Uuid::new_v4())));
        fs::create_dir(&temp.0).unwrap();
        let store = Store::new(temp.0.join("archive")).unwrap();
        // A separate reader observes exactly the same public archive directory.
        let matcher = Store::new(&store.root).unwrap();
        let context = temp.0.join("context.json");
        write(
            &context,
            &json!({"schema":"3dp/capture-context/1",
            "project":"software-publication-test","specimens":[{"id":"part-1"}]}),
        )
        .unwrap();
        let original = temp.0.join("prior.gcode");
        fs::write(&original, b"G1 X1 F600\n").unwrap();
        let prior = store.prepare(&original, &context, &[], None).unwrap();
        let prior_sha = prior["gcode"]["sha256"].as_str().unwrap();
        let prior_path = resolve_ref(&prior["record"], &store.root).unwrap();
        let prior_bytes = fs::read(&prior_path).unwrap();
        let prior_matches = matcher.match_gcode(prior_sha).unwrap();
        assert_eq!(prior_matches, vec![prior["record"].clone()]);

        let rejected = temp.0.join("candidate.gcode");
        fs::write(&rejected, b"G1 X2 F600\n").unwrap();
        let rejected_sha = sha(&rejected).unwrap();
        let asset = temp.0.join("source.txt");
        fs::write(&asset, b"retained source bytes, software evidence only").unwrap();
        let asset_sha = sha(&asset).unwrap();
        let marker = String::from("owned-once");
        let mut validated_id = None;
        let error = store
            .prepare_checked(&rejected, &context, &[asset], None, |record| {
                // Moving this captured value verifies that the hook admits FnOnce.
                let owned_once = marker;
                assert_eq!(owned_once, "owned-once");
                assert_eq!(record["schema"], "3dp/capture-input/1");
                assert_eq!(record["gcode"]["sha256"], rejected_sha);
                assert_eq!(record["context"], read(&context).unwrap());
                assert!(record.get("record").is_none()); // no publication reference yet
                let archived = record["assets"].as_array().unwrap();
                assert_eq!(archived.len(), 1);
                assert_eq!(archived[0]["sha256"], asset_sha);
                assert_eq!(
                    fs::read(resolve_ref(&archived[0], &store.root).unwrap()).unwrap(),
                    b"retained source bytes, software evidence only"
                );
                let id = record["id"].as_str().unwrap().to_owned();
                assert!(
                    !store
                        .root
                        .join("inputs")
                        .join(format!("{id}.json"))
                        .exists()
                );
                assert!(matcher.match_gcode(&rejected_sha).unwrap().is_empty());
                assert_eq!(matcher.match_gcode(prior_sha).unwrap(), prior_matches);
                validated_id = Some(id);
                Err(CaptureError::new(
                    "forced_prepublication_failure",
                    "Retained-inventory validation refused",
                    5,
                ))
            })
            .unwrap_err();
        assert_eq!(error.code, "forced_prepublication_failure");
        assert_eq!(error.exit, 5);
        let rejected_id = validated_id.expect("callback ran on actual assembled record");
        assert!(
            !store
                .root
                .join("inputs")
                .join(format!("{rejected_id}.json"))
                .exists()
        );
        assert!(matcher.match_gcode(&rejected_sha).unwrap().is_empty());
        assert_eq!(matcher.match_gcode(prior_sha).unwrap(), prior_matches);
        assert_eq!(fs::read(prior_path).unwrap(), prior_bytes);
        assert_eq!(json_paths(&store.root.join("inputs")).unwrap().len(), 1);
        // Blob retention is intentional and harmless: only inputs are matchable.
        assert!(store.root.join("blobs").join(&rejected_sha).is_file());
        assert!(store.root.join("blobs").join(&asset_sha).is_file());

        // The unchanged public entry still publishes normally after rejection.
        let accepted = store.prepare(&rejected, &context, &[], None).unwrap();
        assert_ne!(accepted["id"], rejected_id);
        assert_eq!(
            matcher.match_gcode(&rejected_sha).unwrap(),
            vec![accepted["record"].clone()]
        );
        assert_eq!(matcher.match_gcode(prior_sha).unwrap(), prior_matches);
        assert_eq!(json_paths(&store.root.join("inputs")).unwrap().len(), 2);
    }
}
