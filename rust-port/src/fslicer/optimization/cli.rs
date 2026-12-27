//! File-oriented native search. No printing, selection, package-derived resource
//! enlargement, or caller-selected worker executable is reachable here.
use super::{OptimizationFailure, donor::EditPolicy, native, native_search, search::*, worker};
use crate::{
    deposition::Limits,
    evidence,
    native_slice::ReaderResources,
    sim_engine::{direct::DirectOptions, run::SimOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const POLICY_SCHEMA: &str = "3dp/native-optimization-policy/1";
/// Independent bootstrap ceiling, before any policy-supplied size is trusted.
pub const POLICY_MAX_BYTES: usize = 1024 * 1024;
const ADAPTER_FIXED: usize = 256 * 1024;

/// Machine-readable authoring help. Numerical values are explicit software
/// budget examples, not physical qualifications or auto-adopted defaults.
pub fn policy_contract() -> Value {
    let limits = Limits::default();
    json!({"schema":POLICY_SCHEMA,"maximum_policy_bytes":POLICY_MAX_BYTES,
        "bootstrap_ms":5000,"phases":"Replay, search and terminal publication each use their declared ceiling. Ctrl-C cancels heavy work; terminal report publication uses its reserved slot.",
        "input_paths":"Threshold paths are absolute or relative to the policy file, including ../ paths outside its directory; this is not a directory sandbox. Exact bytes must match the declared SHA-256 and are snapshotted. Other paths are command arguments.",
        "timeout_exit":{"code":4,"meaning":"Exit 4 covers engine failures and an exhausted replay or publication deadline. Inspect error.code. Search and evaluation expiry are retained in stop_reason and trial outcomes; a published campaign with no confirmed feasible result returns native_gates_pending (1)."},
        "scope":"Offline native software comparison. Unknown geometry, machine effects, calibration and timing remain gates. Original FS01 sources are still required for variants.",
        "example":{"schema":POLICY_SCHEMA,
            "choices":[{"deposition_feed_mm_s":20.0,"acceleration_mm_s2":500.0},{"deposition_feed_mm_s":40.0,"acceleration_mm_s2":500.0}],
            "bounds":{"feed_mm_s":{"min":10.0,"max":50.0},"acceleration_mm_s2":{"min":250.0,"max":2000.0},
                "fan_fraction":{"min":0.0,"max":1.0},"nozzle_c":{"min":0.0,"max":240.0},"dwell_s":{"min":0.0,"max":5.0},
                "max_commanded_flow_mm3_s":10.0,"max_edits":8,"clearance":null},
            "search":{"max_candidates":3,"screen_evaluations":2,"confirmation_evaluations":3,"max_retained_bytes":67108864,
                "max_elapsed_ms":180000,"per_evaluation_ms":20000,"max_tradeoffs":3},
            "memory_bytes":2147483648u64,"worker_memory_bytes":536870912,
            "reader":{"memory_bytes":2147483648u64,"wall_time_seconds":120},"limits":limits,
            "replay_timeout_ms":20000,"max_input_bytes":1048576,"max_report_bytes":68157440,"max_disk_bytes":268435456,"publication_ms":20000,
            "simulation":{"thresholds":{"path":"profiles/thresholds-default.toml","sha256":"REPLACE_WITH_EXACT_THRESHOLD_FILE_SHA256"},
                "features":null,"loads":null,"ambient_c":null,"element_mm":0.5,"raster_mm":0.1,"max_elements":100000,"max_lines":1000000,
                "dynamics":true,"thermal":"lumped"},
            "direct":{"duration_plan_sha256":null,"durations":{},"settings":{},"limits":limits}},
        "context_example":{"native_prediction_agreement":[
            {"pointer":"/timing/total_time_s","absolute":0.001,"relative":0.000001},
            {"pointer":"/volume_accounting/deposited_command_known_mm3","absolute":0.0001,"relative":0.000001},
            {"pointer":"/command_accounting/native_body_peak_commanded_flow_mm3_s","absolute":0.0001,"relative":0.000001}]},
        "flow_tolerance_scope":{"pointer":super::flow::AGREEMENT_POINTER,
            "application":"The same frozen absolute tolerance (mm3/s) and relative tolerance (dimensionless) apply to every matched native deposition command separately AND to the aggregate peak.",
            "example_scope":"The 1e-4 mm3/s absolute and 1e-6 relative example is scoped only to the long segments of the existing analytical 8 x 4 x 0.36 mm spacer software fixture; it is not a general geometry tolerance or physical calibration.",
            "serialization":"Short or curved segments can exceed this example or the unchanged process cap because emitted XYZ, E and F are rounded. Declare suitable scoped tolerances before search; no automatic widening or rounding allowance is inferred.",
            "process_cap_scope":super::flow::CAP_SCOPE},
        "tolerance_rule":"The entire frozen agreement list is validated before generation/evaluation. Missing required entries remain unknown. Declare scoped tolerances before search; per-command flow arithmetic does not qualify delivered flow, measured quality or a physical model."})
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub directory: PathBuf,
    pub sha256: String,
    pub policy: PathBuf,
    pub model: PathBuf,
    pub context: PathBuf,
    /// Must not exist. All snapshots, scratch and the complete report live here.
    pub output: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationPolicy {
    pub thresholds: evidence::Artifact,
    pub features: Option<Value>,
    pub loads: Option<Value>,
    pub ambient_c: Option<f64>,
    pub element_mm: f64,
    pub raster_mm: f64,
    pub max_elements: usize,
    pub max_lines: usize,
    pub dynamics: bool,
    pub thermal: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchPolicy {
    pub schema: String,
    pub choices: Vec<native::NativeProcessChoice>,
    pub bounds: EditPolicy,
    pub search: SearchBudget,
    /// Whole caller ceiling; adapter, decoder and every child are charged.
    pub memory_bytes: usize,
    pub worker_memory_bytes: usize,
    /// Independent admission ceiling for the original FS01 replay declaration.
    pub reader: ReaderResources,
    pub limits: Limits,
    /// Stricter OS wall ceiling for this replay, independent of its declaration.
    pub replay_timeout_ms: u64,
    pub max_input_bytes: usize,
    pub max_report_bytes: usize,
    pub max_disk_bytes: usize,
    /// Reserved terminal serialization, including after cancellation of search.
    pub publication_ms: u64,
    pub simulation: SimulationPolicy,
    pub direct: DirectOptions,
}
#[derive(Debug)]
pub struct RunOutcome {
    pub payload: Map<String, Value>,
    pub exit_code: i32,
    pub error: Option<OptimizationFailure>,
}
/// A failed publication leaves forensic bytes, never a complete campaign.
/// No evidence hash is issued for this unfinished file.
#[derive(Debug, Serialize)]
pub struct PartialReport {
    pub path: PathBuf,
    pub complete: bool,
    pub usable_as_evidence: bool,
}
#[derive(Debug)]
pub struct RunFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub output: Option<PathBuf>,
    pub partial_report: Option<PartialReport>,
}
type Result<T> = std::result::Result<T, RunFailure>;
fn failure(code: &str, message: impl Into<String>, exit_code: i32) -> RunFailure {
    RunFailure {
        code: code.into(),
        message: message.into(),
        exit_code,
        output: None,
        partial_report: None,
    }
}
impl From<OptimizationFailure> for RunFailure {
    fn from(e: OptimizationFailure) -> Self {
        let exit = match e.code.as_str() {
            "cancelled" => 130,
            "worker_unavailable" | "worker_unbounded" | "model_input_unavailable" | "io_error" => 3,
            "stale_hash"
            | "worker_changed"
            | "native_package_changed"
            | "native_target_changed"
            | "native_flow_binding"
            | "native_flow_partition"
            | "evaluator_changed"
            | "model_input_changed"
            | "package_binding"
            | "missing_member"
            | "artifact_changed"
            | "source_changed"
            | "package_path"
            | "not_native_intent"
            | "missing_source"
            | "implementation_changed"
            | "source_alias_changed"
            | "native_replay_mismatch"
            | "audit_mismatch" => 5,
            "worker_resource_failure"
            | "worker_io"
            | "invalid_worker_output"
            | "serialization"
            | "timeout"
            | "engine_failed" => 4,
            "missing_input" | "unsupported_package" => 2,
            code if code.starts_with("invalid_") => 2,
            _ => 1,
        };
        failure(&e.code, e.message, exit)
    }
}
fn io(e: std::io::Error) -> RunFailure {
    match e.kind() {
        std::io::ErrorKind::AlreadyExists => failure("output_exists", e.to_string(), 5),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput => {
            failure("missing_input", e.to_string(), 2)
        }
        _ => failure("io_unavailable", e.to_string(), 3),
    }
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or_else(|| failure("invalid_budget", "Byte count overflow.", 2))
}
fn mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b)
        .ok_or_else(|| failure("invalid_budget", "Byte count overflow.", 2))
}
fn end(ms: u64) -> Result<Instant> {
    Instant::now()
        .checked_add(Duration::from_millis(ms))
        .ok_or_else(|| failure("invalid_budget", "Deadline overflow.", 2))
}
fn check(deadline: Instant, cancel: &AtomicBool) -> Result<()> {
    worker::checkpoint(deadline, cancel).map_err(Into::into)
}
fn sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn regular_file(path: &Path) -> Result<File> {
    if !fs::metadata(path).map_err(io)?.is_file() {
        return Err(failure(
            "invalid_input",
            "An ordinary finite file is required.",
            2,
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A path swapped to a FIFO between metadata and open must not hang.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(io)?;
    if !file.metadata().map_err(io)?.is_file() {
        return Err(failure("invalid_input", "Input changed to a non-file.", 2));
    }
    Ok(file)
}
fn executable_digest(
    path: &Path,
    maximum: usize,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<String> {
    let mut file = regular_file(path).map_err(|e| failure("worker_unavailable", e.message, 3))?;
    if file.metadata().map_err(io)?.len() > maximum as u64 {
        return Err(failure(
            "worker_unavailable",
            "Companion executable exceeds its address-space allowance.",
            3,
        ));
    }
    let mut hash = Sha256::new();
    let mut total = 0usize;
    let mut buffer = [0; 8192];
    loop {
        check(deadline, cancel)?;
        let count = file.read(&mut buffer).map_err(io)?;
        if count == 0 {
            break;
        }
        total = add(total, count)?;
        if total > maximum {
            return Err(failure(
                "worker_changed",
                "Companion grew beyond its admitted byte bound.",
                5,
            ));
        }
        hash.update(&buffer[..count]);
    }
    check(deadline, cancel)?;
    Ok(evidence::hex_lower(&hash.finalize()))
}
fn read(path: &Path, maximum: usize, deadline: Instant, cancel: &AtomicBool) -> Result<Vec<u8>> {
    check(deadline, cancel)?;
    let mut input = regular_file(path)?;
    let metadata = input.metadata().map_err(io)?;
    if !metadata.is_file() {
        return Err(failure(
            "invalid_input",
            "An ordinary finite file is required.",
            2,
        ));
    }
    if metadata.len() > maximum as u64 {
        return Err(failure(
            "resource_budget",
            format!("{} exceeds its input byte ceiling.", path.display()),
            1,
        ));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(maximum.min(metadata.len() as usize).saturating_add(1))
        .map_err(|e| failure("resource_budget", e.to_string(), 1))?;
    let mut chunk = [0; 8192];
    loop {
        check(deadline, cancel)?;
        let n = input.read(&mut chunk).map_err(io)?;
        if n == 0 {
            break;
        }
        if add(bytes.len(), n)? > maximum {
            return Err(failure(
                "resource_budget",
                "Input grew beyond its byte ceiling.",
                1,
            ));
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    check(deadline, cancel)?;
    Ok(bytes)
}
fn decode<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<T> {
    check(deadline, cancel)?;
    let value =
        serde_json::from_slice(bytes).map_err(|e| failure("invalid_input", e.to_string(), 2))?;
    check(deadline, cancel)?;
    Ok(value)
}
impl SearchPolicy {
    fn validate(&self) -> Result<usize> {
        validate_budget(&self.search, add(self.choices.len(), 1)?)?;
        self.bounds.validate()?;
        let s = &self.simulation;
        if self.schema != POLICY_SCHEMA
            || self.max_input_bytes == 0
            || self.publication_ms == 0
            || self.replay_timeout_ms == 0
            || self.reader.memory_bytes == 0
            || self.reader.memory_bytes > self.memory_bytes as u64
            || self.reader.wall_time_seconds == 0
            || self.replay_timeout_ms
                > self
                    .reader
                    .wall_time_seconds
                    .checked_mul(1000)
                    .ok_or_else(|| failure("invalid_budget", "Reader duration overflow.", 2))?
            || self.worker_memory_bytes < 64 * 1024 * 1024
            || self.worker_memory_bytes > self.memory_bytes
            || self.max_report_bytes == 0
            || self.direct.limits != self.limits
            || !sha(&s.thresholds.sha256)
            || !s.element_mm.is_finite()
            || s.element_mm <= 0.
            || !s.raster_mm.is_finite()
            || s.raster_mm <= 0.
            || s.max_elements == 0
            || s.max_lines == 0
            || s.ambient_c.is_some_and(|v| !v.is_finite())
            || !matches!(s.thermal.as_str(), "field" | "lumped")
        {
            return Err(failure(
                "invalid_policy",
                "Require explicit finite simulation, equal direct/reader limits, positive caller ceilings and bounded phases.",
                2,
            ));
        }
        // Includes retained input Values, policy, raw snapshot buffers, options
        // copies and serialization work; not just serialized report retention.
        let input = add(POLICY_MAX_BYTES, mul(self.max_input_bytes, 3)?)?;
        let reserved = add(mul(input, 32)?, ADAPTER_FIXED)?;
        if add(reserved, self.worker_memory_bytes)? >= self.memory_bytes {
            return Err(failure(
                "memory_budget",
                "Inputs and a bounded child do not fit whole adapter memory.",
                1,
            ));
        }
        if add(
            input,
            mul(self.search.max_retained_bytes, 2)?.max(self.max_report_bytes),
        )? > self.max_disk_bytes
        {
            return Err(failure(
                "disk_budget",
                "Input snapshots plus request/reply staging or final report do not fit declared disk.",
                1,
            ));
        }
        end(self.replay_timeout_ms)?;
        end(self.publication_ms)?;
        Ok(reserved)
    }
}
#[derive(Serialize)]
struct InputFile {
    role: &'static str,
    source: PathBuf,
    snapshot: evidence::Artifact,
    bytes: usize,
}
fn snapshot(
    directory: &Path,
    role: &'static str,
    source: &Path,
    bytes: &[u8],
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<InputFile> {
    check(deadline, cancel)?;
    let path = directory.join(role);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(io)?;
    for chunk in bytes.chunks(8192) {
        check(deadline, cancel)?;
        file.write_all(chunk).map_err(io)?;
    }
    file.sync_all().map_err(io)?;
    Ok(InputFile {
        role,
        source: source.to_path_buf(),
        snapshot: evidence::Artifact {
            path,
            sha256: evidence::digest_bytes(bytes),
        },
        bytes: bytes.len(),
    })
}
#[derive(Serialize)]
struct ReportMeta<'a> {
    phase_timing_scope: &'static str,
    package_open: &'a super::timing::WorkerObservation,
}
#[derive(Serialize)]
struct Report<'a> {
    schema: &'static str,
    inputs: &'a [InputFile],
    policy: &'a SearchPolicy,
    worker: &'a worker::Runtime,
    adapter_reserved_bytes: usize,
    reader_peak_reserved_bytes: usize,
    search: &'a native_search::NativeSearchReport,
    meta: ReportMeta<'a>,
}
struct ReportWriter {
    file: BufWriter<File>,
    hash: Sha256,
    bytes: usize,
    maximum: usize,
    deadline: Instant,
}
impl Write for ReportWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::other("publication deadline"));
        }
        let n = self
            .bytes
            .checked_add(b.len())
            .filter(|n| *n <= self.maximum)
            .ok_or_else(|| std::io::Error::other("report byte ceiling"))?;
        self.file.write_all(b)?;
        self.hash.update(b);
        self.bytes = n;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::other("publication deadline"));
        }
        self.file.flush()
    }
}
fn publish(directory: &Path, report: &Report<'_>) -> Result<(evidence::Artifact, usize)> {
    publish_document(
        directory,
        report,
        report.policy.max_report_bytes,
        end(report.policy.publication_ms)?,
    )
}
fn publish_document(
    directory: &Path,
    report: &impl Serialize,
    maximum: usize,
    deadline: Instant,
) -> Result<(evidence::Artifact, usize)> {
    let temporary = directory.join("report.partial.json");
    let destination = directory.join("report.json");
    let mut writer = ReportWriter {
        file: BufWriter::with_capacity(
            16 * 1024,
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(io)?,
        ),
        hash: Sha256::new(),
        bytes: 0,
        maximum,
        deadline,
    };
    // Stream borrowed typed products, never clone the full report into a Value
    // or a second Vec. Terminal evidence gets its pre-reserved publication slot
    // after cancellation; no more generation/evaluation may start.
    let result = (|| {
        serde_json::to_writer(&mut writer, report)
            .map_err(|e| failure("report_publication", e.to_string(), 4))?;
        writer
            .flush()
            .map_err(|e| failure("report_publication", e.to_string(), 4))?;
        writer.file.get_ref().sync_all().map_err(io)?;
        if Instant::now() >= deadline {
            return Err(failure(
                "report_publication",
                "Publication deadline exhausted before final publication.",
                4,
            ));
        }
        let bytes = writer.bytes;
        let sha256 = evidence::hex_lower(&writer.hash.finalize());
        drop(writer.file);
        evidence::publish_no_replace(&temporary, &destination).map_err(io)?;
        Ok((
            evidence::Artifact {
                path: destination,
                sha256,
            },
            bytes,
        ))
    })();
    result.map_err(|mut e: RunFailure| {
        e.partial_report = Some(PartialReport {
            path: temporary,
            complete: false,
            usable_as_evidence: false,
        });
        e
    })
}
fn summary(report: &native_search::NativeSearchReport) -> Value {
    let (mut complete, mut failed, mut timeout, mut cancelled, mut summarized) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut unknown, mut hard_failed) = (0usize, 0usize);
    let mut samples = Vec::new();
    let mut failure_samples = Vec::new();
    for (trial_index, trial) in report.trials.iter().enumerate() {
        match &trial.outcome {
            EvaluationOutcome::Complete { result } => {
                complete += 1;
                unknown += result.unknown.len();
                for (gate_index, gate) in result.hard.iter().enumerate() {
                    if gate.state == GateState::Unknown {
                        unknown += 1;
                    }
                    if gate.state == GateState::Fail {
                        hard_failed += 1;
                    }
                    if gate.state != GateState::Pass && samples.len() < 8 {
                        samples.push(json!({"candidate":trial.candidate,"trial":trial_index,"gate":gate_index,
                            "state":gate.state,"name":gate.name.chars().take(160).collect::<String>()}));
                    }
                }
            }
            EvaluationOutcome::Failed { error } => {
                failed += 1;
                if failure_samples.len() < 8 {
                    failure_samples.push(json!({"candidate":trial.candidate,"trial":trial_index,
                        "code":error.code.chars().take(160).collect::<String>(),
                        "message":error.message.chars().take(240).collect::<String>()}));
                }
            }
            EvaluationOutcome::Timeout { .. } => timeout += 1,
            EvaluationOutcome::Cancelled => cancelled += 1,
            EvaluationOutcome::Summarized { .. } => summarized += 1,
        }
    }
    let feasible = report
        .candidates
        .iter()
        .filter(|r| r.confirmed_feasible)
        .count();
    let tradeoffs: Vec<_> = report
        .tradeoffs
        .iter()
        .copied()
        .filter(|&i| report.candidates[i].confirmed_feasible)
        .take(8)
        .collect();
    json!({"proposed":report.proposed_denominator,"generated":report.generation_denominator,
        "evaluated":report.evaluation_denominator,"rejected":report.candidates.iter().filter(|r| r.rejection.is_some()).count(),
        "outcomes":{"complete":complete,"failed":failed,"timeout":timeout,"cancelled":cancelled,"summarized":summarized},
        "confirmed_feasible":feasible,"unconfirmed_candidates":report.candidates.len()-feasible,
        "baseline":{"ordinal":0,"confirmed_feasible":report.candidates[0].confirmed_feasible},
        "tradeoffs":tradeoffs,"tradeoffs_shown_limit":8,
        "tradeoffs_total":report.tradeoffs.iter().filter(|&&i| report.candidates[i].confirmed_feasible).count(),
        "unknown_occurrences_in_completed_trials":unknown,"hard_failure_occurrences_in_completed_trials":hard_failed,
        "gate_samples":samples,"failure_samples":failure_samples,
        "stop_reason":report.stop_reason})
}

pub fn run(options: &RunOptions, cancel: &AtomicBool) -> Result<RunOutcome> {
    let bootstrap = end(5_000)?;
    check(bootstrap, cancel)?;
    if !sha(&options.sha256) {
        return Err(failure(
            "invalid_sha256",
            "Require the exact lowercase FS08 manifest SHA-256.",
            2,
        ));
    }
    let manifest = fs::metadata(options.directory.join("native-package.json")).map_err(io)?;
    if !manifest.is_file() {
        return Err(failure(
            "invalid_package",
            "FS08 package manifest must be an ordinary file.",
            2,
        ));
    }
    let raw_policy = read(&options.policy, POLICY_MAX_BYTES, bootstrap, cancel)?;
    let policy: SearchPolicy = decode(&raw_policy, bootstrap, cancel)?;
    let reserved = policy.validate()?;
    let deadline = end(policy.replay_timeout_ms)?;
    let raw_model = read(&options.model, policy.max_input_bytes, deadline, cancel)?;
    let raw_context = read(&options.context, policy.max_input_bytes, deadline, cancel)?;
    let model: Value = decode(&raw_model, deadline, cancel)?;
    let context: Value = decode(&raw_context, deadline, cancel)?;
    if !model.is_object() || !context.is_object() {
        return Err(failure(
            "invalid_input",
            "Model and context must be explicit JSON objects.",
            2,
        ));
    }
    let threshold_path = if policy.simulation.thresholds.path.is_absolute() {
        policy.simulation.thresholds.path.clone()
    } else {
        options
            .policy
            .parent()
            .unwrap_or(Path::new("."))
            .join(&policy.simulation.thresholds.path)
    };
    let raw_thresholds = read(&threshold_path, policy.max_input_bytes, deadline, cancel)?;
    if evidence::digest_bytes(&raw_thresholds) != policy.simulation.thresholds.sha256 {
        return Err(failure(
            "stale_hash",
            "Frozen simulation thresholds changed.",
            5,
        ));
    }
    // Resolve only the packaged sibling, not PATH, an environment override or a
    // path embedded in policy. Missing packaging is an environment failure.
    let executable = std::env::current_exe()
        .map_err(io)?
        .with_file_name(if cfg!(windows) {
            "fslicer-worker.exe"
        } else {
            "fslicer-worker"
        });
    let worker_hash = executable_digest(&executable, policy.worker_memory_bytes, deadline, cancel)?;
    check(deadline, cancel)?;
    fs::create_dir(&options.output).map_err(io)?;
    let result = (|| {
        let output = options.output.canonicalize().map_err(io)?;
        let input_dir = output.join("inputs");
        let scratch = output.join("work");
        fs::create_dir(&input_dir).map_err(io)?;
        fs::create_dir(&scratch).map_err(io)?;
        let inputs = vec![
            snapshot(
                &input_dir,
                "policy.json",
                &options.policy,
                &raw_policy,
                deadline,
                cancel,
            )?,
            snapshot(
                &input_dir,
                "model.json",
                &options.model,
                &raw_model,
                deadline,
                cancel,
            )?,
            snapshot(
                &input_dir,
                "context.json",
                &options.context,
                &raw_context,
                deadline,
                cancel,
            )?,
            snapshot(
                &input_dir,
                "thresholds.toml",
                &threshold_path,
                &raw_thresholds,
                deadline,
                cancel,
            )?,
        ];
        drop((raw_policy, raw_model, raw_context, raw_thresholds));
        // Validate the exact decoded/snapshotted context before costly replay.
        // Reuse the FrozenInputs path's list validator without inventing target
        // identity or relaxing the later byte/context binding checks.
        check(deadline, cancel)?;
        drop(native::prediction_tolerances_from_scope(&context)?);
        check(deadline, cancel)?;
        let runtime = worker::Runtime {
            executable,
            sha256: worker_hash,
            scratch,
        };
        let free = policy.memory_bytes - reserved;
        let wire = ((free - policy.worker_memory_bytes) / 32).min(policy.search.max_retained_bytes);
        let reader_peak = add(reserved, add(policy.worker_memory_bytes, mul(wire, 32)?)?)?;
        let task = worker::Task::OpenNative {
            directory: &options.directory,
            sha256: &options.sha256,
            model: &model,
            scope: &context,
            limits: &policy.limits,
            resources: &policy.reader,
            whole_memory_bytes: u64::try_from(policy.memory_bytes)
                .map_err(|_| failure("invalid_budget", "Memory ceiling exceeds u64.", 2))?,
        };
        worker::admit_wire(wire, worker::checked_size(&task, deadline, cancel)?)
            .map_err(|e| failure("memory_budget", e.message, 1))?;
        let mut package_open = super::timing::WorkerObservation::default();
        let reply = worker::run_observed(
            &runtime,
            &task,
            policy.worker_memory_bytes,
            wire,
            deadline,
            cancel,
            None,
            &mut package_open,
        )?;
        let mut payload = match reply {
            worker::Reply::Complete { payload, .. } => payload,
            worker::Reply::Failed { error, .. } => return Err(error.into()),
            worker::Reply::Cancelled => {
                return Err(failure(
                    "cancelled",
                    "Cancelled during bounded package replay.",
                    130,
                ));
            }
            worker::Reply::Timeout => {
                return Err(failure("timeout", "Bounded package replay timed out.", 4));
            }
        };
        check(deadline, cancel)?;
        if payload["kind"] != "native_opened" {
            return Err(failure(
                "invalid_worker_output",
                "Expected actual FS08 replay.",
                4,
            ));
        }
        let binding = native::NativeBinding::from_worker(payload["binding"].take())?;
        drop(payload);
        check(deadline, cancel)?;
        if binding.package_sha256 != options.sha256
            || binding.inputs.model != model
            || binding.inputs.scope != context
            || binding.reader_resources != policy.reader
        {
            return Err(failure(
                "native_package_changed",
                "Reopened binding differs from immutable CLI inputs.",
                5,
            ));
        }
        drop((model, context));
        let crate::deposition::ScheduleSource::Native { intent } =
            &binding.execution.schedule.source
        else {
            return Err(failure("invalid_package", "Native source required.", 2));
        };
        if policy.memory_bytes as u64 > intent.manufacturing.resources().memory_bytes {
            return Err(failure(
                "memory_budget",
                "Whole adapter ceiling exceeds original FS01 declaration.",
                1,
            ));
        }
        let s = &policy.simulation;
        let simulation = SimOptions {
            root: crate::repository::root()
                .map_err(|e| failure("model_input_unavailable", e.message, 3))?,
            thresholds: Some(inputs[3].snapshot.path.clone()),
            features: s.features.clone(),
            loads: s.loads.clone(),
            ambient_c: s.ambient_c,
            element_mm: s.element_mm,
            raster_mm: s.raster_mm,
            max_elements: s.max_elements,
            max_lines: s.max_lines,
            dynamics: s.dynamics,
            thermal: s.thermal.clone(),
            allow_partial_parse: false,
            ..SimOptions::default()
        };
        let request = native_search::NativeSearchRequest {
            choices: policy.choices.clone(),
            bounds: policy.bounds.clone(),
            budget: policy.search.clone(),
            memory_bytes: free,
            generation_memory_bytes: policy.worker_memory_bytes,
            worker: runtime.clone(),
        };
        // Reserve the entire wrapper BEFORE search. Output cannot discover late
        // that the policy/identity metadata crowded out a valid completed result.
        let meta = ReportMeta {
            phase_timing_scope: super::timing::SCOPE,
            package_open: &package_open,
        };
        let wrapper = super::serialized_size(
            &(
                "3dp/native-optimization-run/1",
                &inputs,
                &policy,
                &runtime,
                reserved,
                reader_peak,
                &meta,
            ),
            policy.max_report_bytes,
        )?;
        if add(add(wrapper, 1024)?, policy.search.max_retained_bytes)? > policy.max_report_bytes {
            return Err(failure(
                "retention_budget",
                "Complete search plus wrapper exceeds report ceiling.",
                1,
            ));
        }
        check(deadline, cancel)?;
        let report = native_search::search(binding, &request, &simulation, &policy.direct, cancel)?;
        let counts = summary(&report);
        let interrupted = cancel.load(Ordering::Relaxed) || report.stop_reason == "cancelled";
        let feasible = report.candidates.iter().any(|r| r.confirmed_feasible);
        let document = Report {
            schema: "3dp/native-optimization-run/1",
            inputs: &inputs,
            policy: &policy,
            worker: &runtime,
            adapter_reserved_bytes: reserved,
            reader_peak_reserved_bytes: reader_peak,
            search: &report,
            meta,
        };
        let (artifact, bytes) = publish(&output, &document)?;
        let interrupted = interrupted || cancel.load(Ordering::Relaxed);
        let exit_code = if interrupted {
            130
        } else if feasible {
            0
        } else {
            1
        };
        let error = if interrupted {
            Some(super::fail(
                "cancelled",
                "Search interrupted; all retained attempts and completed evidence were published.",
            ))
        } else if !feasible {
            Some(super::fail(
                "native_gates_pending",
                "Campaign evidence retained; no candidate has confirmed feasibility. Inspect full gates and failed trials.",
            ))
        } else {
            None
        };
        let payload = json!({"route":"fslicer","campaign_completed":!interrupted,"report":artifact,"report_bytes":bytes,
            "package_sha256":report.baseline.package_sha256,"target_sha256":report.baseline.inputs.target_sha256(),
            "search_sha256":report.search_sha256,"counts":counts,"memory_bytes":policy.memory_bytes,
            "peak_reserved_bytes":reader_peak.max(add(reserved, report.memory.peak_reserved_bytes)?),
            "worker_sha256":runtime.sha256,"selection_eligible":false,"dispatch_authorized":false,"physical_superiority_claimed":false,
            "scope":"Offline native software comparison. Full source, model, gates, unknowns and all attempts are in the immutable report; no printer action or selection. The report.json artifact SHA is per-run because it binds observational wall time. Search, decision and product identities exclude these observations."});
        super::serialized_size(&payload, 64 * 1024)?;
        Ok(RunOutcome {
            payload: payload.as_object().unwrap().clone(),
            exit_code,
            error,
        })
    })();
    result.map_err(|mut e: RunFailure| {
        e.output = Some(options.output.clone());
        e
    })
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp {
        fn new(label: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "fslicer-cli-publication-{label}-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn flow_artifact_conflicts_keep_exit_five_but_unknown_flow_is_a_gate() {
        for (code, expected) in [
            ("native_flow_binding", 5),
            ("native_flow_partition", 5),
            ("unknown_native_command_flow", 1),
            ("resource_budget", 1),
        ] {
            let result = RunFailure::from(super::super::fail(
                code,
                "located actual byte/origin context",
            ));
            assert_eq!(result.exit_code, expected);
            assert_eq!(result.code, code);
            assert_eq!(result.message, "located actual byte/origin context");
        }
    }
    #[test]
    fn capped_and_expired_publications_disclose_unusable_partial_bytes() {
        let report = json!({"schema":"publication-test/1","evidence":"x".repeat(512)});
        for (label, maximum, deadline) in [
            ("cap", 32, Instant::now() + Duration::from_secs(10)),
            (
                "deadline",
                1024,
                Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
            ),
        ] {
            let temp = Temp::new(label);
            let failure = publish_document(&temp.0, &report, maximum, deadline).unwrap_err();
            assert_eq!(failure.code, "report_publication");
            assert_eq!(failure.exit_code, 4);
            let disclosure = serde_json::to_value(failure.partial_report.unwrap()).unwrap();
            let partial = temp.0.join("report.partial.json");
            assert_eq!(
                disclosure,
                json!({"path":partial,"complete":false,"usable_as_evidence":false})
            );
            assert!(partial.is_file());
            assert!(fs::metadata(&partial).unwrap().len() <= maximum as u64);
            assert!(!temp.0.join("report.json").exists());
        }
    }
    #[test]
    fn complete_publication_binds_actual_bytes_and_conflict_keeps_original() {
        let temp = Temp::new("complete");
        let report = json!({"schema":"publication-test/1","denominators":[4,3,5]});
        let (artifact, bytes) = publish_document(
            &temp.0,
            &report,
            4096,
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap();
        let actual = fs::read(&artifact.path).unwrap();
        assert_eq!(bytes, actual.len());
        assert_eq!(artifact.sha256, evidence::digest_bytes(&actual));
        assert_eq!(serde_json::from_slice::<Value>(&actual).unwrap(), report);
        assert!(!temp.0.join("report.partial.json").exists());
        let failure = publish_document(
            &temp.0,
            &json!({"different":true}),
            4096,
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap_err();
        assert_eq!(failure.exit_code, 5);
        assert!(!failure.partial_report.unwrap().usable_as_evidence);
        assert_eq!(fs::read(&artifact.path).unwrap(), actual);
        assert!(temp.0.join("report.partial.json").is_file());
    }
}
