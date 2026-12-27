//! Passive Moonraker recorder. All HTTP routes and RPC methods are allowlisted.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{Map, Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::journal::{Journal, JournalLines, paths};
use super::store::{Store, identifier, read, reference, stamp, write};
use super::{CaptureError, Result, io_error};

pub const GET_PATHS: &[&str] = &[
    "/server/info",
    "/printer/info",
    "/printer/objects/list",
    "/server/temperature_store",
    "/server/gcode_store",
    "/server/history/list",
    "/server/files/metadata",
    "/server/webcams/list",
    "/machine/system_info",
    "/machine/proc_stats",
];
pub const RPC_METHODS: &[&str] = &["printer.objects.subscribe", "printer.objects.query"];

#[derive(Clone)]
pub struct MoonrakerClient {
    origin: reqwest::Url,
    camera_origin: reqwest::Url,
    http: Client,
    camera_http: Client,
    api_key: Option<String>,
}

impl MoonrakerClient {
    pub fn new(options: &RecorderOptions) -> Result<Self> {
        options.validate()?;
        let origin = reqwest::Url::parse(&options.printer)
            .map_err(|e| CaptureError::new("invalid_printer_url", e.to_string(), 2))?;
        let camera_origin =
            reqwest::Url::parse(options.camera_origin.as_deref().unwrap_or(&options.printer))
                .map_err(|e| CaptureError::new("invalid_camera_origin", e.to_string(), 2))?;
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        let camera_http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        Ok(Self {
            origin,
            camera_origin,
            http,
            camera_http,
            api_key: options.api_key.clone(),
        })
    }

    pub fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Value> {
        if !GET_PATHS.contains(&path) {
            return Err(CaptureError::new(
                "capture_endpoint_denied",
                format!("Read endpoint not allowlisted: {path}"),
                2,
            ));
        }
        let mut url = self
            .origin
            .join(path)
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        if !params.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(params.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let requested = stamp();
        let mut request = self.http.get(url);
        if let Some(key) = &self.api_key {
            request = request.header("X-Api-Key", key);
        }
        let mut response = request
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(32 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.len() > 32 * 1024 * 1024 {
            return Err(CaptureError::new(
                "capture_response_too_large",
                "Moonraker response exceeded 32 MiB.",
                4,
            ));
        }
        let body: Value = serde_json::from_slice(&bytes)
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        if body.get("error").is_some() {
            return Err(CaptureError::new(
                "capture_http_failed",
                body["error"].to_string(),
                4,
            ));
        }
        Ok(
            json!({"result": body.get("result").unwrap_or(&body), "meta": {"requested": requested, "received": stamp()}}),
        )
    }

    pub fn optional(&self, path: &str, params: &[(&str, String)]) -> Value {
        self.get(path, params).unwrap_or_else(|error| json!({"unavailable": format!("{}: {}", error.code, error.message), "meta": stamp()}))
    }

    pub fn snapshot(
        &self,
        store: &Store,
        session_dir: &Path,
        label: &str,
        status: &Value,
    ) -> Result<(Value, Vec<String>)> {
        let endpoints = [
            "/server/info",
            "/printer/info",
            "/server/temperature_store",
            "/server/gcode_store",
            "/server/history/list",
            "/machine/system_info",
            "/machine/proc_stats",
            "/server/webcams/list",
        ];
        let mut replies = Map::new();
        for endpoint in endpoints {
            let params = if endpoint == "/server/history/list" {
                vec![("limit", "100".into())]
            } else {
                vec![]
            };
            replies.insert(endpoint.into(), self.optional(endpoint, &params));
        }
        let data = json!({"schema": "3dp/capture-snapshot/1", "label": label, "status": status,
            "endpoints": replies, "meta": stamp()});
        let path = session_dir
            .join("snapshots")
            .join(format!("{}.json", identifier(label)));
        write(&path, &data)?;
        let reference = reference(&path, &store.root)?;
        let mut cameras = Vec::new();
        for camera in data
            .pointer("/endpoints/~1server~1webcams~1list/result/webcams")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(raw) = camera.get("snapshot_url").and_then(Value::as_str) else {
                continue;
            };
            if camera.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            if let Ok(url) = self.camera_origin.join(raw)
                && url.host_str() == self.origin.host_str()
                && ["http", "https"].contains(&url.scheme())
            {
                cameras.push(url.to_string());
            }
        }
        Ok((reference, cameras))
    }

    pub fn archive_gcode(&self, store: &Store, filename: &str, stage: &str) -> Value {
        match self.download_gcode(store, filename, stage) {
            Ok(record) => record,
            Err(error) => {
                json!({"unavailable": {"stage": stage, "item": "gcode", "reason": error.message, "meta": stamp()}})
            }
        }
    }

    fn download_gcode(&self, store: &Store, filename: &str, stage: &str) -> Result<Value> {
        let path = Path::new(filename);
        if path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CaptureError::new(
                "capture_path_invalid",
                "Invalid printer G-code path.",
                2,
            ));
        }
        let params = [("filename", filename.to_string())];
        let before = self.optional("/server/files/metadata", &params);
        let mut url = self
            .origin
            .join("/server/files/gcodes/")
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        {
            let mut segments = url.path_segments_mut().map_err(|_| {
                CaptureError::new("capture_path_invalid", "Invalid printer G-code URL.", 2)
            })?;
            for component in filename.split('/') {
                if component.is_empty() || component == "." || component == ".." {
                    return Err(CaptureError::new(
                        "capture_path_invalid",
                        "Invalid printer G-code path.",
                        2,
                    ));
                }
                segments.push(component);
            }
        }
        let mut request = self.http.get(url).timeout(Duration::from_secs(300));
        if let Some(key) = &self.api_key {
            request = request.header("X-Api-Key", key);
        }
        let mut response = request
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|e| CaptureError::new("capture_http_failed", e.to_string(), 4))?;
        let temp = store
            .root
            .join("blobs")
            .join(format!(".download-{}", identifier("gcode")));
        let result = (|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(io_error)?;
            let mut total = 0_u64;
            let mut block = [0_u8; 64 * 1024];
            loop {
                let count = response.read(&mut block).map_err(io_error)?;
                if count == 0 {
                    break;
                }
                total += count as u64;
                if total > 2 * 1024 * 1024 * 1024 {
                    return Err(CaptureError::new(
                        "capture_input_budget",
                        "G-code exceeds the 2 GiB capture limit.",
                        4,
                    ));
                }
                file.write_all(&block[..count]).map_err(io_error)?;
            }
            file.flush().map_err(io_error)?;
            file.sync_all().map_err(io_error)?;
            let mut artifact = store.blob(&temp)?;
            artifact["original_name"] = json!(filename);
            let after = self.optional("/server/files/metadata", &params);
            Ok(
                json!({"stage": stage, "artifact": artifact, "metadata_before": before,
                "metadata_after": after, "meta": stamp()}),
            )
        })();
        let _ = fs::remove_file(temp);
        result
    }

    pub fn camera_frame(&self, store: &Store, directory: &Path, url: &str) -> Result<Value> {
        let url = reqwest::Url::parse(url)
            .map_err(|e| CaptureError::new("capture_camera_failed", e.to_string(), 4))?;
        if url.host_str() != self.origin.host_str() || !["http", "https"].contains(&url.scheme()) {
            return Err(CaptureError::new(
                "capture_camera_failed",
                "Camera URL is not on the printer host.",
                4,
            ));
        }
        let mut response = self
            .camera_http
            .get(url.clone())
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|e| CaptureError::new("capture_camera_failed", e.to_string(), 4))?;
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("")
            .starts_with("image/")
        {
            return Err(CaptureError::new(
                "capture_camera_failed",
                "Snapshot endpoint did not return an image.",
                4,
            ));
        }
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(CaptureError::new(
                "capture_camera_failed",
                "Camera snapshot exceeds 16 MiB.",
                4,
            ));
        }
        let temp = store
            .root
            .join("blobs")
            .join(format!(".camera-{}", identifier("image")));
        let result = (|| {
            fs::write(&temp, bytes).map_err(io_error)?;
            let artifact = store.blob(&temp)?;
            let path = directory
                .join("camera")
                .join(format!("{}.json", identifier("frame")));
            write(
                &path,
                &json!({"schema": "3dp/capture-frame/1", "source": url.to_string(), "original": artifact, "meta": stamp()}),
            )?;
            reference(&path, &store.root)
        })();
        let _ = fs::remove_file(temp);
        result
    }
}

#[derive(Clone, Debug)]
pub struct RecorderOptions {
    pub root: PathBuf,
    pub printer: String,
    pub camera_origin: Option<String>,
    pub cooldown_s: f64,
    pub camera_interval_s: f64,
    pub min_free_bytes: u64,
    pub reconnect_s: f64,
    pub anchor_s: f64,
    pub motion_trace: bool,
    pub api_key: Option<String>,
}

impl RecorderOptions {
    pub fn validate(&self) -> Result<()> {
        let printer = reqwest::Url::parse(&self.printer).map_err(|_| {
            CaptureError::new(
                "invalid_printer_url",
                "Use a plain http(s)://host:port Moonraker origin.",
                2,
            )
        })?;
        if !["http", "https"].contains(&printer.scheme())
            || printer.host_str().is_none()
            || !printer.username().is_empty()
            || printer.password().is_some()
            || printer.query().is_some()
            || printer.fragment().is_some()
            || !["", "/"].contains(&printer.path())
        {
            return Err(CaptureError::new(
                "invalid_printer_url",
                "Use a plain http(s)://host:port Moonraker origin.",
                2,
            ));
        }
        if self.cooldown_s < 0.0
            || self.camera_interval_s < 0.0
            || (self.camera_interval_s > 0.0 && self.camera_interval_s < 1.0)
            || self.anchor_s < 1.0
            || !self.cooldown_s.is_finite()
            || !self.camera_interval_s.is_finite()
            || !self.anchor_s.is_finite()
        {
            return Err(CaptureError::new(
                "invalid_interval",
                "Intervals must be nonnegative; camera and clock intervals at least one second.",
                2,
            ));
        }
        if let Some(camera) = &self.camera_origin {
            let camera = reqwest::Url::parse(camera).map_err(|_| {
                CaptureError::new(
                    "invalid_camera_origin",
                    "Camera origin must be a plain http(s) origin on the printer host.",
                    2,
                )
            })?;
            if !["http", "https"].contains(&camera.scheme())
                || camera.host_str() != printer.host_str()
                || !camera.username().is_empty()
                || camera.password().is_some()
                || camera.query().is_some()
                || camera.fragment().is_some()
                || !["", "/"].contains(&camera.path())
            {
                return Err(CaptureError::new(
                    "invalid_camera_origin",
                    "Camera origin must be a plain http(s) origin on the printer host.",
                    2,
                ));
            }
        }
        Ok(())
    }
}

pub struct Recorder {
    pub store: Store,
    pub options: RecorderOptions,
    pub session_id: String,
    pub session_dir: PathBuf,
    pub seq: u64,
    pub state: Map<String, Value>,
    pub run: Option<Value>,
    pub connected: bool,
    pub background_errors: Vec<Value>,
    pub camera_urls: Vec<String>,
    pub latest_snapshot: Option<Value>,
    pub latest_frames: Vec<Value>,
    pub last_eventtime: Option<f64>,
    pub last_receive: Option<Instant>,
    pub active_pointer: PathBuf,
    pub journal: Journal,
    pub run_journal: Option<Journal>,
    cool_until: Option<Instant>,
    last_disk_check: Instant,
    last_status_save: Instant,
}

impl Recorder {
    pub fn new(options: RecorderOptions) -> Result<Self> {
        options.validate()?;
        let store = Store::new(&options.root)?;
        let session_id = identifier("session");
        let session_dir = store.root.join("sessions").join(&session_id);
        let journal = Journal::new(session_dir.join("telemetry"))?;
        let active_pointer = store.root.join("active-run.json");
        let mut run = None;
        let mut run_journal = None;
        if active_pointer.is_file() {
            let prior = read(&active_pointer)?;
            let id = prior.get("id").and_then(Value::as_str).unwrap_or("");
            let mut restored = read(&store.run_path(id)?.join("run.json"))?;
            restored["quality"]["complete_telemetry"] = json!(false);
            if let Some(gaps) = restored["quality"]["gaps"].as_array_mut() {
                gaps.push(json!({"reason": "recorder_restart", "meta": stamp()}));
            }
            run_journal = Some(Journal::new(store.run_path(id)?.join("telemetry"))?);
            run = Some(restored);
        }
        let start = Instant::now() - Duration::from_secs(10);
        let mut recorder = Self {
            store,
            options,
            session_id,
            session_dir,
            seq: 0,
            state: Map::new(),
            run,
            connected: false,
            background_errors: Vec::new(),
            camera_urls: Vec::new(),
            latest_snapshot: None,
            latest_frames: Vec::new(),
            last_eventtime: None,
            last_receive: None,
            active_pointer,
            journal,
            run_journal,
            cool_until: None,
            last_disk_check: start,
            last_status_save: start,
        };
        recorder.record("session_start", json!({"printer": recorder.options.printer,
            "motion_trace": recorder.options.motion_trace, "telemetry_encoding": "gzip-jsonl-members/1",
            "telemetry_copies": 1, "camera_origin": recorder.options.camera_origin.as_deref().unwrap_or(&recorder.options.printer),
            "camera_interval_s": recorder.options.camera_interval_s, "cooldown_s": recorder.options.cooldown_s,
            "implementation": [{"name": "threedp-rs", "version": env!("CARGO_PKG_VERSION")}]}), None)?;
        Ok(recorder)
    }

    fn check_disk(&mut self) -> Result<()> {
        if self.last_disk_check.elapsed() < Duration::from_secs(1) {
            return Ok(());
        }
        self.last_disk_check = Instant::now();
        let free = free_bytes(&self.store.root)?;
        if free < self.options.min_free_bytes {
            return Err(CaptureError::new(
                "capture_disk_full",
                "Capture stopped before exhausting disk space; originals were retained.",
                3,
            ));
        }
        Ok(())
    }

    pub fn record(
        &mut self,
        kind: &str,
        payload: Value,
        printer_eventtime: Option<f64>,
    ) -> Result<Value> {
        self.check_disk()?;
        self.seq += 1;
        let mut meta = stamp();
        if let Some(clock) = printer_eventtime {
            meta["printer_eventtime_s"] = json!(clock);
        }
        let row = json!({"schema": "3dp/capture-event/1", "session": self.session_id,
            "seq": self.seq, "kind": kind, "payload": payload, "meta": meta});
        // One event, one durable owner. Session/seq connects the two streams.
        if let Some(journal) = self.run_journal.as_mut() {
            journal.append(&row)?;
        } else {
            self.journal.append(&row)?;
        }
        Ok(row)
    }

    pub fn save_run(&self) -> Result<()> {
        if let Some(run) = &self.run {
            let id = run.get("id").and_then(Value::as_str).unwrap_or("");
            write(&self.store.root.join("runs").join(id).join("run.json"), run)?;
        }
        Ok(())
    }

    pub fn health(&self, status: &str, detail: Option<&str>) -> Result<()> {
        let mut objects: Vec<_> = self.state.keys().cloned().collect();
        objects.sort();
        let data = json!({"schema": "3dp/capture-health/1", "status": status, "printer": self.options.printer,
            "session": self.session_id, "active_run": self.run.as_ref().and_then(|r| r.get("id")),
            "events": self.seq, "objects": objects, "detail": detail, "telemetry_encoding": "gzip-jsonl-members/1",
            "telemetry_copies": 1, "background_failures": self.background_errors.iter().rev().take(10).cloned().collect::<Vec<_>>(),
            "free_bytes": free_bytes(&self.store.root)?, "meta": stamp()});
        write(&self.store.root.join("health.json"), &data)
    }

    pub fn start_run(&mut self, stats: &Value, initial: bool) -> Result<String> {
        let id = identifier("run");
        let base = self.store.root.join("runs").join(&id);
        fs::create_dir(&base).map_err(io_error)?;
        let late = initial
            || stats
                .get("print_duration")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                > 2.0;
        let run = json!({"schema": "3dp/capture-run/1", "id": id, "filename": stats.get("filename").and_then(Value::as_str).unwrap_or(""),
            "state": "recording", "outcome": null, "gcode": null, "input_matches": [],
            "snapshots": self.latest_snapshot.iter().cloned().collect::<Vec<_>>(),
            "camera_before_print": self.latest_frames,
            "quality": {"joined_late": late, "complete_telemetry": !late, "gaps": [],
                "physical_acceptance": "unreviewed", "gcode_changed": false,
                "motion_is_commanded_not_measured": true},
            "first_print_stats": stats, "last_print_stats": stats,
            "meta": {"first_seen": stamp()}});
        self.run = Some(run);
        self.run_journal = Some(Journal::new(base.join("telemetry"))?);
        fs::write(
            base.join("PHOTO-GUIDE.md"),
            format!("Run: {id}\n\n{}", photo_guide()),
        )
        .map_err(io_error)?;
        write(&self.active_pointer, &json!({"id": id}))?;
        self.record(
            "run_start",
            json!({"run": id, "initial_state": self.state}),
            None,
        )?;
        self.save_run()?;
        Ok(id)
    }

    pub fn finish_run(&mut self, outcome: Option<&str>) -> Result<Option<Value>> {
        if self.run.is_none() {
            return Ok(None);
        }
        if let Some(value) = outcome {
            self.run.as_mut().unwrap()["outcome"] = json!(value);
        }
        let id = self.run.as_ref().unwrap()["id"].clone();
        let outcome = self.run.as_ref().unwrap()["outcome"].clone();
        self.record("capture_end", json!({"run": id, "outcome": outcome}), None)?;
        if let Some(journal) = self.run_journal.as_mut() {
            journal.close()?;
        }
        self.run_journal = None;
        let mut run = self.run.take().unwrap();
        run["state"] = json!("finalizing");
        write(
            &self
                .store
                .root
                .join("runs")
                .join(run["id"].as_str().unwrap_or(""))
                .join("run.json"),
            &run,
        )?;
        self.cool_until = None;
        let _ = fs::remove_file(&self.active_pointer);
        Ok(Some(run))
    }

    pub fn finalize_journals(&self, run: &mut Value) -> Result<()> {
        let id = run.get("id").and_then(Value::as_str).unwrap_or("");
        let base = self.store.root.join("runs").join(id);
        let mut refs = Vec::new();
        let mut partial = Vec::new();
        let mut size = 0_u64;
        for path in paths(&base.join("telemetry"))? {
            refs.push(reference(&path, &self.store.root)?);
            size += fs::metadata(&path).map_err(io_error)?.len();
            let mut line_number = 0;
            for result in JournalLines::open(&path)? {
                match result {
                    Ok(line) => {
                        line_number += 1;
                        if serde_json::from_slice::<Value>(&line).is_err() {
                            partial.push(json!({"file": path.file_name().unwrap_or_default().to_string_lossy(), "line": line_number}));
                        }
                    }
                    Err(error) => partial.push(
                        json!({"file": path.file_name().unwrap_or_default().to_string_lossy(),
                        "after_line": line_number, "reason": error.message}),
                    ),
                }
            }
        }
        run["telemetry"] = json!(refs);
        run["quality"]["invalid_journal_lines"] = json!(partial);
        if !partial.is_empty() {
            run["quality"]["complete_telemetry"] = json!(false);
        }
        let frames = super::store::json_paths(&base.join("camera"))?;
        let mut camera_bytes = 0_u64;
        for path in &frames {
            camera_bytes += read(path)?["original"]["bytes"].as_u64().unwrap_or(0);
        }
        run["storage"] = json!({"telemetry_bytes": size, "camera_frames": frames.len(), "camera_original_bytes": camera_bytes});
        run["state"] = json!("captured");
        run["meta"]["capture_ended"] = stamp();
        write(&base.join("run.json"), run)
    }

    pub fn status_update(
        &mut self,
        delta: Value,
        eventtime: Option<f64>,
        initial: bool,
        query: bool,
    ) -> Result<Vec<Value>> {
        let kind = if initial {
            "status_snapshot"
        } else if query {
            "status_query"
        } else {
            "status_delta"
        };
        self.record(kind, delta.clone(), eventtime)?;
        if query
            && eventtime
                .zip(self.last_eventtime)
                .is_some_and(|(new, old)| new < old)
        {
            return Ok(Vec::new());
        }
        if eventtime
            .zip(self.last_eventtime)
            .is_some_and(|(new, old)| new < old)
        {
            self.record(
                "printer_clock_reset",
                json!({"previous": self.last_eventtime}),
                eventtime,
            )?;
            if let Some(run) = self.run.as_mut() {
                run["quality"]["complete_telemetry"] = json!(false);
                if let Some(gaps) = run["quality"]["gaps"].as_array_mut() {
                    gaps.push(json!({"reason": "printer_clock_reset", "meta": stamp()}));
                }
            }
        }
        if let Some(clock) = eventtime {
            self.last_eventtime = Some(clock);
        }
        let old_state = self
            .state
            .get("print_stats")
            .and_then(|v| v.get("state"))
            .cloned();
        if let Some(objects) = delta.as_object() {
            for (name, fields) in objects {
                if let Some(fields) = fields.as_object() {
                    let entry = self.state.entry(name.clone()).or_insert_with(|| json!({}));
                    if let Some(current) = entry.as_object_mut() {
                        for (key, value) in fields {
                            current.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
        }
        if ["shutdown", "error"].contains(
            &delta
                .pointer("/webhooks/state")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ) {
            self.record(
                "printer_reported_fault",
                delta["webhooks"].clone(),
                eventtime,
            )?;
        }
        let stats = self
            .state
            .get("print_stats")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let state = stats.get("state").and_then(Value::as_str).unwrap_or("");
        let mut finished = Vec::new();
        if ["printing", "paused"].contains(&state) {
            let restarted = self.run.as_ref().is_some_and(|run| {
                run.get("filename") != stats.get("filename")
                    || run.get("state").and_then(Value::as_str) == Some("cooldown")
                    || stats
                        .get("total_duration")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0)
                        + 2.0
                        < run
                            .pointer("/last_print_stats/total_duration")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
            });
            if restarted {
                if let Some(run) = self.run.as_mut()
                    && run["state"] != "cooldown"
                {
                    run["quality"]["complete_telemetry"] = json!(false);
                }
                if let Some(run) = self.finish_run(Some("interrupted_or_replaced"))? {
                    finished.push(run);
                }
            }
            if self.run.is_none() {
                self.start_run(&stats, initial)?;
            }
        } else if self.run.as_ref().is_some_and(|r| r["state"] != "cooldown")
            && ["complete", "error", "cancelled", "standby"].contains(&state)
        {
            if let Some(run) = self.run.as_mut() {
                run["outcome"] = json!(if state == "standby" {
                    "unknown_reset"
                } else {
                    state
                });
                run["state"] = json!("cooldown");
                run["meta"]["printer_finished_seen"] = stamp();
            }
            self.cool_until =
                Some(Instant::now() + Duration::from_secs_f64(self.options.cooldown_s));
            let id = self.run.as_ref().unwrap()["id"].clone();
            self.record(
                "printer_end",
                json!({"run": id, "print_stats": stats}),
                eventtime,
            )?;
        }
        if let Some(run) = self.run.as_mut() {
            run["last_print_stats"] = stats;
        }
        if self.run.is_some()
            && (self.last_status_save.elapsed() > Duration::from_secs(5)
                || old_state
                    != self
                        .state
                        .get("print_stats")
                        .and_then(|v| v.get("state"))
                        .cloned())
        {
            self.save_run()?;
            self.last_status_save = Instant::now();
        }
        Ok(finished)
    }

    pub fn housekeeping(&mut self) -> Result<Option<Value>> {
        self.check_disk()?;
        self.journal.sync()?;
        if let Some(journal) = self.run_journal.as_mut() {
            journal.sync()?;
        }
        let finished = if self.cool_until.is_some_and(|until| Instant::now() >= until) {
            self.finish_run(None)?
        } else {
            None
        };
        self.health(
            if self.run.is_some() {
                "recording"
            } else {
                "ready"
            },
            None,
        )?;
        Ok(finished)
    }
}

enum WorkerResult {
    Assets {
        id: String,
        stage: String,
        snapshot: Result<(Value, Vec<String>)>,
        history: Value,
        gcode: Value,
    },
    Connected {
        snapshot: Result<(Value, Vec<String>)>,
    },
    Camera {
        refs: Vec<Value>,
        failures: Vec<String>,
    },
    Motion(Value),
    MotionUnavailable(String),
}

struct WatchRuntime {
    recorder: Recorder,
    client: MoonrakerClient,
    sender: mpsc::SyncSender<WorkerResult>,
    receiver: mpsc::Receiver<WorkerResult>,
    workers: Vec<thread::JoinHandle<()>>,
    outstanding: HashMap<String, usize>,
    pending: HashMap<String, Value>,
    camera_busy: bool,
    last_idle_camera: Instant,
    motion_stop: Arc<AtomicBool>,
}

impl WatchRuntime {
    fn new(recorder: Recorder) -> Result<Self> {
        let client = MoonrakerClient::new(&recorder.options)?;
        let (sender, receiver) = mpsc::sync_channel(10_000);
        Ok(Self {
            recorder,
            client,
            sender,
            receiver,
            workers: Vec::new(),
            outstanding: HashMap::new(),
            pending: HashMap::new(),
            camera_busy: false,
            last_idle_camera: Instant::now() - Duration::from_secs(301),
            motion_stop: Arc::new(AtomicBool::new(false)),
        })
    }

    fn spawn_motion(&mut self) {
        if !self.recorder.options.motion_trace {
            return;
        }
        let printer = self.recorder.options.printer.clone();
        let api_key = self.recorder.options.api_key.clone();
        let sender = self.sender.clone();
        let stop = Arc::clone(&self.motion_stop);
        self.workers.push(thread::spawn(move || {
            let result = (|| -> Result<()> {
                let mut url = reqwest::Url::parse(&printer)
                    .map_err(|e| CaptureError::new("invalid_printer_url", e.to_string(), 2))?;
                url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
                    .map_err(|_| {
                        CaptureError::new("invalid_printer_url", "Cannot form motion-trace URL.", 2)
                    })?;
                url.set_path("/klippysocket");
                let mut request = url.as_str().into_client_request().map_err(socket_error)?;
                if let Some(key) = api_key {
                    request.headers_mut().insert(
                        "X-Api-Key",
                        key.parse().map_err(|_| {
                            CaptureError::new(
                                "invalid_api_key",
                                "Invalid Moonraker API key header.",
                                2,
                            )
                        })?,
                    );
                }
                let (mut socket, _) = tungstenite::connect(request).map_err(socket_error)?;
                set_socket_timeout(&mut socket, Duration::from_secs(1))?;
                for (index, name) in ["toolhead", "extruder"].iter().enumerate() {
                    socket
                        .send(Message::Text(
                            json!({"id": index + 1, "method": "motion_report/dump_trapq",
                        "params": {"name": name, "response_template": {"trace": name}}})
                            .to_string()
                            .into(),
                        ))
                        .map_err(socket_error)?;
                }
                while !stop.load(Ordering::Relaxed) {
                    if let Some(body) = read_message(&mut socket)? {
                        match sender.try_send(WorkerResult::Motion(body)) {
                            Ok(()) => {}
                            Err(mpsc::TrySendError::Full(_)) => {
                                let _ = sender.send(WorkerResult::MotionUnavailable(
                                    "Motion trace exceeded the bounded 10,000-event queue.".into(),
                                ));
                                break;
                            }
                            Err(mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                }
                let _ = socket.close(None);
                Ok(())
            })();
            if let Err(error) = result {
                let _ = sender.send(WorkerResult::MotionUnavailable(error.message));
            }
        }));
    }

    fn spawn_connected_snapshot(&mut self) {
        let client = self.client.clone();
        let root = self.recorder.store.root.clone();
        let session = self.recorder.session_dir.clone();
        let status = Value::Object(self.recorder.state.clone());
        let sender = self.sender.clone();
        self.workers.push(thread::spawn(move || {
            let snapshot = Store::new(root)
                .and_then(|store| client.snapshot(&store, &session, "connected", &status));
            let _ = sender.send(WorkerResult::Connected { snapshot });
        }));
    }

    fn spawn_assets(&mut self, run: &Value, stage: &str) {
        let id = run["id"].as_str().unwrap_or("").to_string();
        let filename = run["filename"].as_str().unwrap_or("").to_string();
        *self.outstanding.entry(id.clone()).or_default() += 1;
        let client = self.client.clone();
        let root = self.recorder.store.root.clone();
        let session = self.recorder.session_dir.clone();
        let status = Value::Object(self.recorder.state.clone());
        let sender = self.sender.clone();
        let stage = stage.to_string();
        self.workers.push(thread::spawn(move || {
            let (snapshot, gcode) = match Store::new(root) {
                Ok(store) => (client.snapshot(&store, &session, &stage, &status), client.archive_gcode(&store, &filename, &stage)),
                Err(error) => (Err(error.clone()), json!({"unavailable": {"stage": stage, "item": "gcode", "reason": error.message, "meta": stamp()}})),
            };
            let limit = if stage == "start" { "10" } else { "100" };
            let history = client.optional("/server/history/list", &[("limit", limit.into())]);
            let _ = sender.send(WorkerResult::Assets { id, stage, snapshot, history, gcode });
        }));
    }

    fn spawn_camera(&mut self) {
        if self.camera_busy || self.recorder.camera_urls.is_empty() {
            return;
        }
        let active = self
            .recorder
            .run
            .as_ref()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if active.is_none() && self.last_idle_camera.elapsed() < Duration::from_secs(300) {
            return;
        }
        self.camera_busy = true;
        let urls = self.recorder.camera_urls.clone();
        let client = self.client.clone();
        let root = self.recorder.store.root.clone();
        let session = self.recorder.session_dir.clone();
        let sender = self.sender.clone();
        self.workers.push(thread::spawn(move || {
            let mut refs = Vec::new();
            let mut failures = Vec::new();
            if let Ok(store) = Store::new(root) {
                let directory = active.map_or(session, |id| store.root.join("runs").join(id));
                for url in urls {
                    match client.camera_frame(&store, &directory, &url) {
                        Ok(artifact) => refs.push(artifact),
                        Err(error) => failures.push(error.message),
                    }
                }
            } else {
                failures.push("Cannot open capture archive.".into());
            }
            let _ = sender.send(WorkerResult::Camera { refs, failures });
        }));
    }

    fn collect_workers(&mut self) -> Result<()> {
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                WorkerResult::Connected { snapshot } => match snapshot {
                    Ok((artifact, urls)) => {
                        self.recorder.latest_snapshot = Some(artifact);
                        self.recorder.camera_urls = urls;
                    }
                    Err(error) => self.recorder.background_errors.push(
                        json!({"type": error.code, "message": error.message, "meta": stamp()}),
                    ),
                },
                WorkerResult::Assets {
                    id,
                    stage,
                    snapshot,
                    history,
                    gcode,
                } => {
                    if self
                        .recorder
                        .run
                        .as_ref()
                        .and_then(|r| r.get("id"))
                        .and_then(Value::as_str)
                        == Some(id.as_str())
                    {
                        if let Some(run) = self.recorder.run.as_mut() {
                            apply_assets(
                                &self.recorder.store,
                                run,
                                &stage,
                                snapshot,
                                history,
                                gcode,
                            )?;
                        }
                        self.recorder.save_run()?;
                    } else if let Some(run) = self.pending.get_mut(&id) {
                        apply_assets(&self.recorder.store, run, &stage, snapshot, history, gcode)?;
                        write(
                            &self
                                .recorder
                                .store
                                .root
                                .join("runs")
                                .join(&id)
                                .join("run.json"),
                            run,
                        )?;
                    }
                    if let Some(count) = self.outstanding.get_mut(&id) {
                        *count = count.saturating_sub(1);
                    }
                    self.try_finalize(&id)?;
                }
                WorkerResult::Camera { refs, failures } => {
                    self.camera_busy = false;
                    if !refs.is_empty() {
                        self.recorder.latest_frames = refs;
                    }
                    self.last_idle_camera = Instant::now();
                    for message in failures {
                        self.recorder.record(
                            "camera_unavailable",
                            json!({"message": message}),
                            None,
                        )?;
                    }
                }
                WorkerResult::Motion(body) => {
                    self.recorder.record("commanded_motion_trace", body, None)?;
                }
                WorkerResult::MotionUnavailable(reason) => {
                    self.recorder.record(
                        "motion_trace_unavailable",
                        json!({"reason": reason}),
                        None,
                    )?;
                }
            }
        }
        let mut index = 0;
        while index < self.workers.len() {
            if self.workers[index].is_finished() {
                let job = self.workers.swap_remove(index);
                if job.join().is_err() {
                    self.recorder.background_errors.push(json!({"type": "worker_panic", "message": "Capture background worker failed.", "meta": stamp()}));
                }
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    fn on_finished(&mut self, run: Value) -> Result<()> {
        let id = run["id"].as_str().unwrap_or("").to_string();
        self.spawn_assets(&run, "end");
        self.pending.insert(id.clone(), run);
        self.try_finalize(&id)
    }

    fn try_finalize(&mut self, id: &str) -> Result<()> {
        if self.outstanding.get(id).copied().unwrap_or(0) > 0 {
            return Ok(());
        }
        self.outstanding.remove(id);
        if let Some(mut run) = self.pending.remove(id) {
            self.recorder.finalize_journals(&mut run)?;
        }
        Ok(())
    }

    fn update_status(
        &mut self,
        delta: Value,
        clock: Option<f64>,
        initial: bool,
        query: bool,
    ) -> Result<()> {
        let before = self
            .recorder
            .run
            .as_ref()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let finished = self.recorder.status_update(delta, clock, initial, query)?;
        for run in finished {
            self.on_finished(run)?;
        }
        let after = self
            .recorder
            .run
            .as_ref()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if after != before
            && let Some(run) = self.recorder.run.clone()
        {
            self.spawn_assets(&run, "start");
        }
        Ok(())
    }

    fn connection(&mut self, stop: &AtomicBool) -> Result<()> {
        let discovery = self.client.get("/printer/objects/list", &[])?;
        let objects = discovery
            .pointer("/result/objects")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let inventory: Map<String, Value> = objects
            .iter()
            .filter_map(Value::as_str)
            .map(|name| (name.to_string(), Value::Null))
            .collect();
        self.recorder.record("object_inventory", discovery, None)?;
        let mut url = reqwest::Url::parse(&self.recorder.options.printer)
            .map_err(|e| CaptureError::new("invalid_printer_url", e.to_string(), 2))?;
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| {
                CaptureError::new("invalid_printer_url", "Cannot form websocket URL.", 2)
            })?;
        url.set_path("/websocket");
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| CaptureError::new("capture_socket_failed", e.to_string(), 4))?;
        if let Some(key) = &self.recorder.options.api_key {
            request.headers_mut().insert(
                "X-Api-Key",
                key.parse().map_err(|_| {
                    CaptureError::new("invalid_api_key", "Invalid Moonraker API key header.", 2)
                })?,
            );
        }
        let (mut socket, _) = tungstenite::connect(request).map_err(socket_error)?;
        set_socket_timeout(&mut socket, Duration::from_secs(1))?;
        let subscribe = json!({"jsonrpc": "2.0", "id": 1, "method": "printer.objects.subscribe", "params": {"objects": inventory}});
        socket
            .send(Message::Text(subscribe.to_string().into()))
            .map_err(socket_error)?;
        let mut pending_notifications = Vec::new();
        let started = Instant::now();
        let initial = loop {
            if started.elapsed() > Duration::from_secs(15) {
                return Err(CaptureError::new(
                    "capture_socket_failed",
                    "Timed out waiting for subscription.",
                    4,
                ));
            }
            match read_message(&mut socket)? {
                Some(body) if body.get("id").and_then(Value::as_i64) == Some(1) => {
                    if body.get("error").is_some() {
                        return Err(CaptureError::new(
                            "capture_socket_failed",
                            body["error"].to_string(),
                            4,
                        ));
                    }
                    break body.get("result").cloned().unwrap_or_else(|| json!({}));
                }
                Some(body) => pending_notifications.push(body),
                None => continue,
            }
        };
        self.recorder.state.clear();
        self.update_status(
            initial.get("status").cloned().unwrap_or_else(|| json!({})),
            initial.get("eventtime").and_then(Value::as_f64),
            true,
            false,
        )?;
        self.recorder.connected = true;
        self.recorder
            .record("connected", json!({"objects": objects}), None)?;
        self.spawn_connected_snapshot();
        for body in pending_notifications {
            self.notification(body)?;
        }
        let mut last_housekeeping = Instant::now() - Duration::from_secs(3);
        let mut last_anchor = Instant::now();
        let mut last_camera = Instant::now();
        let mut rpc_id = 1_i64;
        let mut anchor_request: Option<(i64, Value)> = None;
        while !stop.load(Ordering::Relaxed) {
            self.collect_workers()?;
            if last_housekeeping.elapsed() >= Duration::from_secs(2) {
                if let Some(run) = self.recorder.housekeeping()? {
                    self.on_finished(run)?;
                }
                last_housekeeping = Instant::now();
            }
            if last_anchor.elapsed() >= Duration::from_secs_f64(self.recorder.options.anchor_s)
                && anchor_request.is_none()
            {
                rpc_id += 1;
                let before = stamp();
                socket
                    .send(Message::Text(
                        json!({"jsonrpc": "2.0", "id": rpc_id, "method": "printer.objects.query",
                    "params": {"objects": inventory}})
                        .to_string()
                        .into(),
                    ))
                    .map_err(socket_error)?;
                anchor_request = Some((rpc_id, before));
                last_anchor = Instant::now();
            }
            if self.recorder.options.camera_interval_s > 0.0
                && last_camera.elapsed()
                    >= Duration::from_secs_f64(self.recorder.options.camera_interval_s)
            {
                self.spawn_camera();
                last_camera = Instant::now();
            }
            if let Some(body) = read_message(&mut socket)? {
                self.recorder.last_receive = Some(Instant::now());
                if anchor_request
                    .as_ref()
                    .is_some_and(|(id, _)| body.get("id").and_then(Value::as_i64) == Some(*id))
                {
                    let (_, requested) = anchor_request.take().unwrap();
                    if body.get("error").is_some() {
                        return Err(CaptureError::new(
                            "capture_socket_failed",
                            body["error"].to_string(),
                            4,
                        ));
                    }
                    let result = body.get("result").cloned().unwrap_or_else(|| json!({}));
                    self.recorder.record("clock_anchor", json!({"method": "printer.objects.query", "requested": requested,
                        "received": stamp(), "uncertainty": "request/response interval; not an exact one-way latency"}), result.get("eventtime").and_then(Value::as_f64))?;
                    self.update_status(
                        result.get("status").cloned().unwrap_or_else(|| json!({})),
                        result.get("eventtime").and_then(Value::as_f64),
                        false,
                        true,
                    )?;
                } else {
                    self.notification(body)?;
                }
            }
        }
        self.recorder.connected = false;
        let _ = socket.close(None);
        Ok(())
    }

    fn notification(&mut self, body: Value) -> Result<()> {
        if body.get("method").and_then(Value::as_str) == Some("notify_status_update") {
            if let Some(params) = body.get("params").and_then(Value::as_array)
                && let Some(delta) = params.first()
            {
                self.update_status(
                    delta.clone(),
                    params.get(1).and_then(Value::as_f64),
                    false,
                    false,
                )?;
            }
        } else {
            let method = body
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            self.recorder.record("moonraker_notification", body, None)?;
            if ["notify_klippy_shutdown", "notify_klippy_disconnected"].contains(&method.as_str()) {
                return Err(CaptureError::new(
                    "capture_socket_failed",
                    method.to_string(),
                    4,
                ));
            }
        }
        Ok(())
    }

    fn shutdown(mut self, failure: Option<&str>) -> Result<Value> {
        self.motion_stop.store(true, Ordering::Relaxed);
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        self.collect_workers()?;
        if self.recorder.run.is_some() {
            self.recorder.save_run()?;
        }
        if failure.is_none() {
            self.recorder
                .record("session_end", json!({"reason": "stopped"}), None)?;
        }
        self.recorder.health(
            if failure.is_some() {
                "failed"
            } else {
                "stopped"
            },
            failure,
        )?;
        if let Some(journal) = self.recorder.run_journal.as_mut() {
            journal.close()?;
        }
        self.recorder.journal.close()?;
        Ok(
            json!({"root": self.recorder.store.root.to_string_lossy(), "session": self.recorder.session_id, "events": self.recorder.seq}),
        )
    }
}

fn apply_assets(
    store: &Store,
    run: &mut Value,
    stage: &str,
    snapshot: Result<(Value, Vec<String>)>,
    history: Value,
    gcode: Value,
) -> Result<()> {
    match snapshot {
        Ok((artifact, _)) => {
            if let Some(items) = run["snapshots"].as_array_mut() { items.push(artifact); }
        }
        Err(error) => run["quality"]["unavailable"].as_array_mut().map(|items| items.push(json!({"stage": stage, "item": "snapshot", "reason": error.message, "meta": stamp()}))).unwrap_or_else(|| { run["quality"]["unavailable"] = json!([{"stage": stage, "item": "snapshot", "reason": error.message, "meta": stamp()}]); }),
    }
    run[if stage == "start" {
        "history_start"
    } else {
        "history_end"
    }] = history.clone();
    if stage == "start" {
        let filename = run.get("filename").and_then(Value::as_str).unwrap_or("");
        let job = history
            .pointer("/result/jobs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|job| {
                job.get("filename").and_then(Value::as_str) == Some(filename)
                    && job.get("status").and_then(Value::as_str) == Some("in_progress")
            });
        run["history_job_id"] = job
            .and_then(|x| x.get("job_id"))
            .cloned()
            .unwrap_or(Value::Null);
    }
    if let Some(unavailable) = gcode.get("unavailable") {
        if let Some(items) = run["quality"]["unavailable"].as_array_mut() {
            items.push(unavailable.clone());
        } else {
            run["quality"]["unavailable"] = json!([unavailable]);
        }
    } else {
        if let Some(items) = run["gcode_captures"].as_array_mut() {
            items.push(gcode.clone());
        } else {
            run["gcode_captures"] = json!([gcode.clone()]);
        }
        let artifact = &gcode["artifact"];
        if run.get("gcode").is_none_or(Value::is_null) {
            run["gcode"] = artifact.clone();
            let matches = store.match_gcode(artifact["sha256"].as_str().unwrap_or(""))?;
            run["quality"]["context_match"] = json!(if matches.len() == 1 {
                "unique"
            } else {
                "missing_or_ambiguous"
            });
            run["input_matches"] = json!(matches);
        } else if run.pointer("/gcode/sha256") != artifact.get("sha256") {
            run["quality"]["gcode_changed"] = json!(true);
        }
        if gcode.pointer("/metadata_before/result/modified")
            != gcode.pointer("/metadata_after/result/modified")
        {
            run["quality"]["gcode_changed"] = json!(true);
        }
    }
    Ok(())
}

fn set_socket_timeout(
    socket: &mut WebSocket<MaybeTlsStream<std::net::TcpStream>>,
    timeout: Duration,
) -> Result<()> {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => {
            stream.set_read_timeout(Some(timeout)).map_err(io_error)?
        }
        MaybeTlsStream::Rustls(stream) => stream
            .sock
            .set_read_timeout(Some(timeout))
            .map_err(io_error)?,
        _ => {
            return Err(CaptureError::new(
                "capture_socket_failed",
                "Unsupported WebSocket TLS backend.",
                3,
            ));
        }
    }
    Ok(())
}

fn socket_error(error: tungstenite::Error) -> CaptureError {
    CaptureError::new("capture_socket_failed", error.to_string(), 4)
}

fn read_message(
    socket: &mut WebSocket<MaybeTlsStream<std::net::TcpStream>>,
) -> Result<Option<Value>> {
    match socket.read() {
        Ok(Message::Text(text)) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| CaptureError::new("capture_socket_failed", e.to_string(), 4)),
        Ok(Message::Close(_)) => Err(CaptureError::new(
            "capture_socket_failed",
            "Moonraker websocket closed.",
            4,
        )),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(error))
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(socket_error(error)),
    }
}

/// Run until SIGINT/SIGTERM, retaining the active run for restart recovery.
pub fn watch(options: RecorderOptions) -> Result<Value> {
    let stop = Arc::new(AtomicBool::new(false));
    let triggered = Arc::clone(&stop);
    ctrlc::set_handler(move || triggered.store(true, Ordering::Relaxed))
        .map_err(|e| CaptureError::new("capture_signal_failed", e.to_string(), 4))?;
    watch_with_stop(options, stop)
}

/// The same recorder loop with an injected stop signal for a controlled
/// boundary test or a service supervisor.
pub fn watch_with_stop(options: RecorderOptions, stop: Arc<AtomicBool>) -> Result<Value> {
    use fs2::FileExt;
    let store = Store::new(&options.root)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(store.root.join(".recorder.lock"))
        .map_err(io_error)?;
    lock.try_lock_exclusive().map_err(|_| {
        CaptureError::new(
            "capture_locked",
            "A recorder already owns this capture directory.",
            5,
        )
    })?;
    let recorder = Recorder::new(options)?;
    let mut runtime = WatchRuntime::new(recorder)?;
    runtime.spawn_motion();
    let mut retry = runtime.recorder.options.reconnect_s.max(1.0);
    let mut failure = None;
    while !stop.load(Ordering::Relaxed) {
        match runtime.connection(&stop) {
            Ok(()) => break,
            Err(error) if error.code == "capture_disk_full" => {
                failure = Some(error);
                break;
            }
            Err(error) => {
                let detail = format!("{}: {}", error.code, error.message);
                runtime
                    .recorder
                    .record("disconnected", json!({"message": detail}), None)?;
                if let Some(run) = runtime.recorder.run.as_mut() {
                    run["quality"]["complete_telemetry"] = json!(false);
                    if let Some(gaps) = run["quality"]["gaps"].as_array_mut() {
                        gaps.push(json!({"kind": "recording_connection", "reason": detail, "meta": stamp()}));
                    }
                }
                runtime.recorder.save_run()?;
                runtime.recorder.connected = false;
                runtime
                    .recorder
                    .health("waiting_for_printer", Some(&detail))?;
                let until = Instant::now() + Duration::from_secs_f64(retry);
                while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                    runtime.collect_workers()?;
                    thread::sleep(Duration::from_millis(100));
                }
                retry = (retry * 2.0).clamp(1.0, 60.0);
            }
        }
    }
    let result = runtime.shutdown(failure.as_ref().map(|e| e.message.as_str()));
    drop(lock);
    if let Some(error) = failure {
        return Err(error);
    }
    result
}

fn photo_guide() -> &'static str {
    "the operator adds photographs in the print conversation. Preserve original bytes and source identity.\n\
     On bed: an overview before moving anything. Before support removal: top, sides, oblique and accessible underside.\n\
     After support removal and finishing: separate stages. Include a ruler in the same plane for dimensions.\n"
}

#[cfg(unix)]
fn free_bytes(path: &Path) -> Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| CaptureError::new("capture_path_invalid", "NUL in archive path.", 2))?;
    let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut info) } != 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(info.f_bavail.saturating_mul(info.f_frsize))
}

#[cfg(windows)]
fn free_bytes(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0_u64;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(available)
}
