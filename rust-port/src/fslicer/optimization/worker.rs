//! Offline bounded worker boundary. Linux rlimits cap the complete call, including
//! audit, native geometry, FS09 physics, serialization and failures. There is no
//! unbounded fallback on hosts without this runner.
use super::{native, search::*, *};
use crate::{
    lowering, manufacturing, native_slice,
    planar::WorkBudget,
    sim_engine::{direct::DirectOptions, run::SimOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerOptions {
    root: PathBuf,
    thresholds: Option<PathBuf>,
    features: Option<Value>,
    loads: Option<Value>,
    ambient_c: Option<f64>,
    element_mm: f64,
    raster_mm: f64,
    max_elements: usize,
    max_lines: usize,
    dynamics: bool,
    allow_partial_parse: bool,
    thermal: String,
}
impl WorkerOptions {
    pub fn new(o: &SimOptions) -> Result<Self, OptimizationFailure> {
        if o.calibration.is_some() || o.printer_state.is_some() || o.region.is_some() {
            return Err(fail(
                "mutable_model_input",
                "Freeze whole-model initial state before worker submission.",
            ));
        }
        Ok(Self {
            root: o.root.clone(),
            thresholds: o.thresholds.clone(),
            features: o.features.clone(),
            loads: o.loads.clone(),
            ambient_c: o.ambient_c,
            element_mm: o.element_mm,
            raster_mm: o.raster_mm,
            max_elements: o.max_elements,
            max_lines: o.max_lines,
            dynamics: o.dynamics,
            allow_partial_parse: o.allow_partial_parse,
            thermal: o.thermal.clone(),
        })
    }
    pub(crate) fn thresholds_path(&self) -> PathBuf {
        self.thresholds
            .clone()
            .unwrap_or_else(|| self.root.join("profiles/thresholds-default.toml"))
    }
    fn options(self) -> SimOptions {
        SimOptions {
            root: self.root,
            thresholds: self.thresholds,
            features: self.features,
            loads: self.loads,
            ambient_c: self.ambient_c,
            element_mm: self.element_mm,
            raster_mm: self.raster_mm,
            max_elements: self.max_elements,
            max_lines: self.max_lines,
            dynamics: self.dynamics,
            allow_partial_parse: self.allow_partial_parse,
            thermal: self.thermal,
            ..SimOptions::default()
        }
    }
}
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Task<'a> {
    OpenNative {
        directory: &'a std::path::Path,
        sha256: &'a str,
        model: &'a Value,
        scope: &'a Value,
        limits: &'a crate::deposition::Limits,
        resources: &'a native_slice::ReaderResources,
        whole_memory_bytes: u64,
    },
    CapturedPropose {
        machine: &'a lowering::MachineProfile,
        import: &'a crate::deposition::ImportOptions,
        donor_sha256: &'a str,
        edits: &'a [donor::ProcessEdit],
        policy: &'a donor::EditPolicy,
    },
    CapturedEvaluate {
        machine: &'a lowering::MachineProfile,
        import: &'a crate::deposition::ImportOptions,
        proposal: &'a super::bound_donor::CapturedProposal,
        policy: &'a donor::EditPolicy,
        inputs: &'a FrozenInputs,
        options: WorkerOptions,
        motion: super::bound_donor::MotionInput,
        evaluation_ms: u64,
    },
    Generate {
        frozen: &'a manufacturing::FrozenPlan,
        policy: &'a native_slice::NativePolicy,
        machine: &'a lowering::MachineProfile,
        choice: &'a native::NativeProcessChoice,
        bounds: &'a donor::EditPolicy,
        resources: &'a manufacturing::ResourceBudget,
    },
    Evaluate {
        execution: &'a lowering::ExecutionPlan,
        output: &'a lowering::LoweredOutput,
        audit: &'a lowering::AuditReport,
        gates: &'a Value,
        policy_sha256: &'a str,
        inputs: &'a FrozenInputs,
        options: WorkerOptions,
        direct: &'a DirectOptions,
    },
    /// Products remain exact JSON in the parent, avoiding deserializing unrelated
    /// geometry copies just to simulate the independently audited final stream.
    EvaluateProduct {
        product: &'a Value,
        inputs: &'a FrozenInputs,
        options: WorkerOptions,
        direct: &'a DirectOptions,
    },
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OwnedTask {
    OpenNative {
        directory: PathBuf,
        sha256: String,
        model: Value,
        scope: Value,
        limits: crate::deposition::Limits,
        resources: native_slice::ReaderResources,
        whole_memory_bytes: u64,
    },
    CapturedPropose {
        machine: lowering::MachineProfile,
        import: crate::deposition::ImportOptions,
        donor_sha256: String,
        edits: Vec<donor::ProcessEdit>,
        policy: donor::EditPolicy,
    },
    CapturedEvaluate {
        machine: lowering::MachineProfile,
        import: crate::deposition::ImportOptions,
        proposal: super::bound_donor::CapturedProposal,
        policy: donor::EditPolicy,
        inputs: FrozenInputs,
        options: WorkerOptions,
        motion: super::bound_donor::MotionInput,
        evaluation_ms: u64,
    },
    Generate {
        frozen: manufacturing::FrozenPlan,
        policy: native_slice::NativePolicy,
        machine: lowering::MachineProfile,
        choice: native::NativeProcessChoice,
        bounds: donor::EditPolicy,
        resources: manufacturing::ResourceBudget,
    },
    Evaluate {
        execution: lowering::ExecutionPlan,
        output: lowering::LoweredOutput,
        audit: lowering::AuditReport,
        gates: Vec<native_slice::Gate>,
        policy_sha256: String,
        inputs: FrozenInputs,
        options: WorkerOptions,
        direct: DirectOptions,
    },
    EvaluateProduct {
        product: Value,
        inputs: FrozenInputs,
        options: WorkerOptions,
        direct: DirectOptions,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageIdentity {
    pub name: String,
    pub sha256: String,
    pub serialized_bytes: usize,
}
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Payload {
    NativeOpened {
        binding: native::NativeBinding,
    },
    CapturedProposed {
        proposal: super::bound_donor::CapturedProposal,
    },
    Help {
        usage: &'static str,
        input: &'static str,
        dispatch_authorized: bool,
    },
    Generated {
        candidate: native::NativeCandidate,
    },
    Evaluated {
        evaluation: Evaluation,
    },
}
#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    schema: String,
    contract_version: String,
    command: String,
    ok: bool,
    result: Option<T>,
    error: Option<OptimizationFailure>,
    stages: Vec<StageIdentity>,
    warnings: Vec<Value>,
    recovery: Vec<Value>,
    meta: Value,
}
fn implementation() -> String {
    crate::evidence::digest_bytes(
        concat!(
            include_str!("worker.rs"),
            include_str!("timing.rs"),
            include_str!("native.rs"),
            include_str!("flow.rs"),
            include_str!("native_search.rs"),
            include_str!("cli.rs"),
            include_str!("bound_donor.rs"),
            include_str!("donor.rs")
        )
        .as_bytes(),
    )
}
fn child_memory_ceiling() -> Result<u64, OptimizationFailure> {
    #[cfg(target_os = "linux")]
    {
        let mut value = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut value) } != 0 {
            return Err(fail(
                "worker_resource_failure",
                std::io::Error::last_os_error().to_string(),
            ));
        }
        if value.rlim_cur == libc::RLIM_INFINITY {
            return Err(fail(
                "worker_unbounded",
                "Native worker requires an inherited finite address-space ceiling.",
            ));
        }
        return Ok(value.rlim_cur as u64);
    }
    #[cfg(not(target_os = "linux"))]
    Err(fail(
        "worker_unavailable",
        "No bounded child resource implementation on this host.",
    ))
}
/// Check on both sides of parent serialization/decode/hash stages. Expiration is
/// an outcome, never permission to promote a result computed after its deadline.
pub(crate) fn checkpoint(
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<(), OptimizationFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(fail("cancelled", "Parent stage cancelled."));
    }
    if Instant::now() >= deadline {
        return Err(fail("timeout", "Parent stage reached its deadline."));
    }
    Ok(())
}
pub(crate) fn checked_size<T: Serialize>(
    value: &T,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<usize, OptimizationFailure> {
    struct Counter<'a> {
        bytes: usize,
        deadline: Instant,
        cancel: &'a AtomicBool,
    }
    impl Write for Counter<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            checkpoint(self.deadline, self.cancel).map_err(std::io::Error::other)?;
            self.bytes = self
                .bytes
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("serialization size overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    checkpoint(deadline, cancel)?;
    let mut writer = Counter {
        bytes: 0,
        deadline,
        cancel,
    };
    let result = serde_json::to_writer(&mut writer, value);
    checkpoint(deadline, cancel)?;
    result.map_err(|e| fail("serialization", e.to_string()))?;
    Ok(writer.bytes)
}
fn execute(
    task: OwnedTask,
    stages: &mut Vec<StageIdentity>,
    phases: &mut timing::ChildPhases,
) -> Result<Payload, OptimizationFailure> {
    match task {
        OwnedTask::OpenNative {
            directory,
            sha256,
            model,
            scope,
            limits,
            resources,
            whole_memory_bytes,
        } => {
            let child_memory = child_memory_ceiling()?;
            let package = phases.package_replay.measure(|| native_slice::read_package_with_resources_checked(
                &directory, &sha256, &limits, &resources,
                |declared| {
                    if whole_memory_bytes == 0 || child_memory > whole_memory_bytes {
                        return Err(native_slice::NativeFailure {
                            code: "invalid_budget".into(),
                            message: "Actual child allowance must fit the explicit whole adapter ceiling.".into(),
                            exit_code: 2,
                            hint: "Supply a positive whole ceiling that contains the bounded child.".into(),
                            attempt: None,
                        });
                    }
                    if whole_memory_bytes > declared.memory_bytes {
                        return Err(native_slice::NativeFailure {
                            code: "memory_budget".into(),
                            message: "Whole adapter or actual child ceiling exceeds original FS01 declaration; package replay was not started.".into(),
                            exit_code: 1,
                            hint: "Tighten caller ceilings to the unchanged original declaration.".into(),
                            attempt: None,
                        });
                    }
                    Ok(())
                },
            )).map_err(|e| fail(&e.code, e.message))?;
            Ok(Payload::NativeOpened {
                binding: phases.package_bind.measure(|| {
                    native::bind_reopened_package(
                        package, &sha256, model, scope, &limits, &resources,
                    )
                })?,
            })
        }
        OwnedTask::CapturedPropose {
            machine,
            import,
            donor_sha256,
            edits,
            policy,
        } => {
            let donor = super::bound_donor::CapturedDonor::new(machine, import)?;
            if donor.sha256() != donor_sha256 {
                return Err(fail(
                    "donor_binding_changed",
                    "Captured donor identity changed during child reimport.",
                ));
            }
            let proposal = donor.propose(&edits, &policy)?;
            Ok(Payload::CapturedProposed { proposal })
        }
        OwnedTask::CapturedEvaluate {
            machine,
            import,
            proposal,
            policy,
            inputs,
            options,
            motion,
            evaluation_ms,
        } => {
            let deadline = Instant::now()
                .checked_add(Duration::from_millis(evaluation_ms))
                .ok_or_else(|| fail("invalid_budget", "Captured worker deadline overflow."))?;
            let donor = super::bound_donor::CapturedDonor::new(machine, import)?;
            let evaluation = donor.evaluate(
                &proposal,
                &policy,
                &inputs,
                &options.options(),
                &motion.machine(),
                deadline,
            )?;
            Ok(Payload::Evaluated { evaluation })
        }
        OwnedTask::Generate {
            frozen,
            policy,
            machine,
            choice,
            bounds,
            mut resources,
        } => {
            if resources.memory_bytes > frozen.request().declaration().resources.memory_bytes {
                return Err(fail(
                    "invalid_budget",
                    "Child budget exceeds original FS01 declaration.",
                ));
            }
            // Use the actual inherited RLIMIT_AS, including admission clamps,
            // never the larger requested maximum. This leaves half for typed
            // input, serialization and library work outside WorkBudget.
            resources.memory_bytes = resources.memory_bytes.min(child_memory_ceiling()? / 2);
            let (serialized_bytes, sha256) = digest_serialized(&resources)?;
            stages.push(StageIdentity {
                name: "worker/admitted_resources".into(),
                sha256,
                serialized_bytes,
            });
            let mut budget = WorkBudget::new(&resources).map_err(|e| fail(&e.code, e.message))?;
            let candidate = native::generate_observed(
                &frozen,
                &policy,
                &machine,
                &choice,
                &bounds,
                &mut budget,
                |name, bytes| {
                    if stages.len() >= 64 || name.len() > 256 {
                        return Err(native_slice::NativeFailure {
                            code: "retention_budget".into(),
                            message: "Stage manifest bound exceeded.".into(),
                            exit_code: 1,
                            hint: "Inspect retained stage identities.".into(),
                            attempt: None,
                        });
                    }
                    stages.push(StageIdentity {
                        name: name.into(),
                        sha256: crate::evidence::digest_bytes(bytes),
                        serialized_bytes: bytes.len(),
                    });
                    Ok(())
                },
                phases,
            )?;
            Ok(Payload::Generated { candidate })
        }
        OwnedTask::Evaluate {
            execution,
            output,
            audit,
            gates,
            policy_sha256,
            inputs,
            options,
            direct,
        } => {
            let evaluation = native::evaluate_parts_observed(
                &execution,
                &output,
                &audit,
                &gates,
                &policy_sha256,
                &inputs,
                &options.options(),
                &direct,
                phases,
            )?;
            Ok(Payload::Evaluated { evaluation })
        }
        OwnedTask::EvaluateProduct {
            mut product,
            inputs,
            options,
            direct,
        } => {
            let target = product["target_sha256"]
                .as_str()
                .ok_or_else(|| fail("invalid_worker_input", "Missing original target."))?;
            if target != inputs.target_sha256() {
                return Err(fail(
                    "native_target_changed",
                    "Worker product target differs from frozen target.",
                ));
            }
            let policy = product["policy_sha256"]
                .as_str()
                .ok_or_else(|| fail("invalid_worker_input", "Missing frozen policy."))?
                .to_owned();
            let p = product
                .get_mut("product")
                .ok_or_else(|| fail("invalid_worker_input", "Missing actual native product."))?;
            fn take<T: serde::de::DeserializeOwned>(
                p: &mut Value,
                key: &str,
            ) -> Result<T, OptimizationFailure> {
                serde_json::from_value(
                    p.get_mut(key)
                        .ok_or_else(|| fail("invalid_worker_input", "Missing native stage."))?
                        .take(),
                )
                .map_err(|e| fail("invalid_worker_input", e.to_string()))
            }
            let execution = take(p, "execution")?;
            let output = take(p, "output")?;
            let audit = take(p, "audit")?;
            let gates: Vec<native_slice::Gate> = take(p, "gates")?;
            // Drop section/wall/fill trees before allocating any physics state.
            drop(product);
            let evaluation = native::evaluate_parts_observed(
                &execution,
                &output,
                &audit,
                &gates,
                &policy,
                &inputs,
                &options.options(),
                &direct,
                phases,
            )?;
            Ok(Payload::Evaluated { evaluation })
        }
    }
}
fn exit_code(error: &OptimizationFailure) -> i32 {
    match error.code.as_str() {
        "cancelled" => 130,
        "worker_unavailable" | "worker_unbounded" | "model_input_unavailable" | "io_error" => 3,
        "worker_resource_failure"
        | "worker_io"
        | "invalid_worker_output"
        | "serialization"
        | "engine_failed"
        | "simulation_failed"
        | "timeout" => 4,
        "worker_changed"
        | "native_package_changed"
        | "native_target_changed"
        | "native_flow_binding"
        | "native_flow_partition"
        | "evaluator_changed"
        | "donor_binding_changed"
        | "model_input_changed"
        | "stale_hash"
        | "package_path"
        | "package_binding"
        | "missing_member"
        | "not_native_intent"
        | "missing_source"
        | "implementation_changed"
        | "source_alias_changed"
        | "native_replay_mismatch"
        | "audit_mismatch" => 5,
        "missing_input" | "unsupported_package" => 2,
        code if code.starts_with("invalid_") => 2,
        _ => 1,
    }
}
/// The tiny dedicated binary calls this; never reaches printer transports.
/// The explicit internal stdin mode keeps help/invalid argv from waiting on stdin.
pub fn main_entry() -> i32 {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let args: Vec<_> = argv
        .iter()
        .filter(|s| s.as_str() != "--json")
        .map(String::as_str)
        .collect();
    let mut stages = Vec::new();
    let mut phases = timing::ChildPhases::default();
    let outcome = match args.as_slice() {
        ["--help"] | ["-h"] => Ok(Payload::Help {
            usage: "fslicer-worker --stdin-json [--json] | --help",
            input: "Internal hash-bound offline task on stdin. The conductor supplies finite OS resource limits. No printer transport.",
            dispatch_authorized: false,
        }),
        [] => Err(fail(
            "missing_input",
            "An internal worker requires --stdin-json; use --help for the contract.",
        )),
        ["--stdin-json"] => (|| {
            let ceiling = child_memory_ceiling()?;
            let mut reader = std::io::BufReader::new(std::io::stdin().lock()).take(ceiling);
            let task: OwnedTask = phases
                .task_decode
                .measure(|| serde_json::from_reader(&mut reader))
                .map_err(|e| fail("invalid_worker_input", e.to_string()))?;
            let start = Instant::now();
            let result = execute(task, &mut stages, &mut phases);
            phases.task_execute.record(start, result.is_err());
            result
        })(),
        _ => Err(fail(
            "invalid_arguments",
            "Expected only --help or --stdin-json, with optional --json.",
        )),
    };
    let mut code = outcome.as_ref().err().map_or(0, exit_code);
    let (mut result, mut error) = match outcome {
        Ok(p) => (Some(p), None),
        Err(e) => (None, Some(e)),
    };
    // Reuse the repository metadata implementation without converting a large
    // native result into a second Value tree merely to build its envelope.
    let epoch = std::env::var("SOURCE_DATE_EPOCH").ok();
    let metadata = |epoch: Option<&str>| {
        crate::envelope::envelope(crate::envelope::EnvelopeInput {
            command: Some("optimization-worker"),
            payload: Default::default(),
            exit_code: 0,
            error: None,
            warnings: vec![],
            recovery: vec![],
            argv: &argv,
            recovery_bin: "fslicer-worker",
            source_date_epoch: epoch,
        })
    };
    let mut base = match metadata(epoch.as_deref()) {
        Ok(value) => value,
        Err(message) => {
            code = 2;
            result = None;
            error = Some(fail("invalid_source_date_epoch", message));
            metadata(None).unwrap_or_else(|_| serde_json::json!({"meta":{"tool_version":crate::envelope::TOOL_VERSION,"deterministic":false},"warnings":[]}))
        }
    };
    let mut meta = base["meta"].take();
    meta["implementation_sha256"] = serde_json::json!(implementation());
    meta["native_phase_timing"] = serde_json::json!(phases);
    // SOURCE_DATE_EPOCH fixes timestamps, not measured wall time. Help/argv
    // paths have no observations and retain the repository's ordinary label.
    if phases.task_decode.calls.0 != 0 {
        meta["deterministic"] = serde_json::json!(false);
    }
    let out = Envelope {
        schema: "3dp/1".into(),
        contract_version: "1.1".into(),
        command: "optimization-worker".into(),
        ok: code == 0,
        result,
        error,
        stages,
        warnings: base["warnings"].as_array().cloned().unwrap_or_default(),
        recovery: if code == 0 {
            vec![]
        } else {
            vec![
                serde_json::json!({"argv":["fslicer-worker","--help"],"effect":"Inspect the offline worker contract; the conductor supplies bounded execution."}),
            ]
        },
        meta,
    };
    if serde_json::to_writer(std::io::stdout().lock(), &out).is_err() {
        return 4;
    }
    code
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runtime {
    /// Exact installed companion executable, hash frozen before the campaign.
    pub executable: PathBuf,
    pub sha256: String,
    pub scratch: PathBuf,
}
impl Runtime {
    pub fn bind(executable: PathBuf, scratch: PathBuf) -> Result<Self, OptimizationFailure> {
        let sha256 = crate::evidence::digest(&executable)
            .map_err(|e| fail("worker_unavailable", e.to_string()))?;
        Ok(Self {
            executable,
            sha256,
            scratch,
        })
    }
}
#[derive(Debug)]
pub enum Reply {
    Complete {
        payload: Value,
        stages: Vec<StageIdentity>,
    },
    Failed {
        error: OptimizationFailure,
        stages: Vec<StageIdentity>,
    },
    Timeout,
    Cancelled,
}
#[cfg(target_os = "linux")]
struct RunningChild(std::process::Child);
#[cfg(target_os = "linux")]
impl std::ops::Deref for RunningChild {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
#[cfg(target_os = "linux")]
impl std::ops::DerefMut for RunningChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
#[cfg(target_os = "linux")]
impl Drop for RunningChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
}
struct Files {
    directory: PathBuf,
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}
struct CheckedIo<'a, T> {
    inner: T,
    remaining: usize,
    deadline: Instant,
    cancel: &'a AtomicBool,
}
impl<T> CheckedIo<'_, T> {
    fn check(&self) -> std::io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::other("timeout"));
        }
        Ok(())
    }
}
impl<T: Write> Write for CheckedIo<'_, T> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.check()?;
        if b.len() > self.remaining {
            return Err(std::io::Error::other("worker wire limit"));
        }
        let n = self.inner.write(b)?;
        self.remaining -= n;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.check()?;
        self.inner.flush()
    }
}
impl<T: Read> Read for CheckedIo<'_, T> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.check()?;
        let n = b.len().min(self.remaining).min(8192);
        if n == 0 {
            return Ok(0);
        }
        let read = self.inner.read(&mut b[..n])?;
        self.remaining -= read;
        Ok(read)
    }
}
/// Exact worst-case increment to a nonempty existing worker meta object:
/// the fixed ChildPhases member, its comma/key, and true -> false (one byte).
/// Scope prose lives in the parent report, not in each reply. This applies to
/// successful AND failed envelopes, including failed input decoding.
pub(crate) fn observation_reply_bytes() -> Result<usize, OptimizationFailure> {
    add(
        super::serialized_size(&timing::ChildPhases::default(), 8192)?,
        ",\"native_phase_timing\":".len() + 1,
    )
}
/// Split the ORIGINAL per-file wire ceiling; never enlarge it for observations.
/// Returned content capacity excludes the fixed metadata. Existing x16/x32
/// decode charges and two-file retention charges cover the unchanged total.
/// Reserve at least one existing failed-summary slot even for a tiny request.
pub(crate) fn admit_wire(
    total_wire_bytes: usize,
    minimum_content_bytes: usize,
) -> Result<usize, OptimizationFailure> {
    let content = total_wire_bytes.checked_sub(observation_reply_bytes()?)
        .filter(|n| *n >= minimum_content_bytes.max(SUMMARY_RESERVE))
        .ok_or_else(|| fail("retention_budget",
            "Original worker wire ceiling cannot hold request/reply content, a failed summary and fixed observation metadata."))?;
    Ok(content)
}
pub fn run(
    runtime: &Runtime,
    task: &Task<'_>,
    memory_bytes: usize,
    wire_bytes: usize,
    deadline: Instant,
    cancel: &AtomicBool,
    started: Option<&AtomicBool>,
) -> Result<Reply, OptimizationFailure> {
    run_observed(
        runtime,
        task,
        memory_bytes,
        wire_bytes,
        deadline,
        cancel,
        started,
        &mut timing::WorkerObservation::default(),
    )
}
/// Timing is fixed-size observational output. It does not enter Task, Reply,
/// source/product hashes or selection. All early failures/stops are counted.
pub fn run_observed(
    runtime: &Runtime,
    task: &Task<'_>,
    memory_bytes: usize,
    wire_bytes: usize,
    deadline: Instant,
    cancel: &AtomicBool,
    started: Option<&AtomicBool>,
    observation: &mut timing::WorkerObservation,
) -> Result<Reply, OptimizationFailure> {
    let start = Instant::now();
    let mut sample = timing::WorkerObservation::default();
    let result = run_inner(
        runtime,
        task,
        memory_bytes,
        wire_bytes,
        deadline,
        cancel,
        started,
        &mut sample,
    );
    sample
        .total
        .record(start, !matches!(&result, Ok(Reply::Complete { .. })));
    match &result {
        Ok(Reply::Complete { .. }) => sample.completed.0 = 1,
        Ok(Reply::Failed { .. }) => sample.failed.0 = 1,
        Ok(Reply::Timeout) => sample.timeout.0 = 1,
        Ok(Reply::Cancelled) => sample.cancelled.0 = 1,
        Err(_) => sample.runner_errors.0 = 1,
    }
    observation.merge(sample);
    result
}
fn run_inner(
    runtime: &Runtime,
    task: &Task<'_>,
    memory_bytes: usize,
    wire_bytes: usize,
    deadline: Instant,
    cancel: &AtomicBool,
    started: Option<&AtomicBool>,
    observation: &mut timing::WorkerObservation,
) -> Result<Reply, OptimizationFailure> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (
            runtime,
            task,
            memory_bytes,
            wire_bytes,
            deadline,
            cancel,
            started,
            observation,
        );
        return Err(fail(
            "worker_unavailable",
            "Address-space bounded optimization worker is currently Linux-only; no unbounded fallback.",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        if cancel.load(Ordering::Relaxed) {
            return Ok(Reply::Cancelled);
        }
        if Instant::now() >= deadline {
            return Ok(Reply::Timeout);
        }
        if memory_bytes < 16 * 1024 * 1024 || wire_bytes == 0 {
            return Err(fail("memory_budget", "Worker reservation too small."));
        }
        // This also protects direct worker callers, before file creation/spawn.
        // Checked serialization below enforces content capacity for large tasks.
        let content_bytes = admit_wire(wire_bytes, 0)?;
        if crate::evidence::digest(&runtime.executable)
            .map_err(|e| fail("worker_unavailable", e.to_string()))?
            != runtime.sha256
        {
            return Err(fail("worker_changed", "Companion executable changed."));
        }
        if let Err(e) = checkpoint(deadline, cancel) {
            return Ok(if e.code == "cancelled" {
                Reply::Cancelled
            } else {
                Reply::Timeout
            });
        }
        let directory = runtime
            .scratch
            .join(format!("fs10-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).map_err(|e| fail("worker_io", e.to_string()))?;
        let files = Files { directory };
        let input_path = files.directory.join("request.json");
        let output_path = files.directory.join("reply.json");
        let input = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&input_path)
            .map_err(|e| fail("worker_io", e.to_string()))?;
        let mut writer = CheckedIo {
            inner: input,
            remaining: content_bytes,
            deadline,
            cancel,
        };
        if let Err(e) = observation
            .request_encode
            .measure(|| serde_json::to_writer(&mut writer, task))
        {
            if cancel.load(Ordering::Relaxed) {
                return Ok(Reply::Cancelled);
            }
            if Instant::now() >= deadline {
                return Ok(Reply::Timeout);
            }
            return Err(fail("retention_budget", e.to_string()));
        }
        if let Err(e) = checkpoint(deadline, cancel) {
            return Ok(if e.code == "cancelled" {
                Reply::Cancelled
            } else {
                Reply::Timeout
            });
        }
        writer
            .flush()
            .map_err(|e| fail("worker_io", e.to_string()))?;
        drop(writer);
        let input =
            std::fs::File::open(&input_path).map_err(|e| fail("worker_io", e.to_string()))?;
        let output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output_path)
            .map_err(|e| fail("worker_io", e.to_string()))?;
        let address = libc::rlim_t::try_from(memory_bytes)
            .map_err(|_| fail("invalid_budget", "Address limit overflow."))?;
        let fsize = libc::rlim_t::try_from(wire_bytes)
            .map_err(|_| fail("invalid_budget", "File limit overflow."))?;
        let cpu = deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .saturating_add(1) as libc::rlim_t;
        let mut command = std::process::Command::new(&runtime.executable);
        command
            .arg("--stdin-json")
            .stdin(input)
            .stdout(output)
            .stderr(std::process::Stdio::null());
        // Only async-signal-safe syscalls in the post-fork closure. No allocation,
        // locking, environment lookup or Rust panic path before exec.
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for (resource, limit) in [
                    (libc::RLIMIT_AS, address),
                    (libc::RLIMIT_CPU, cpu),
                    (libc::RLIMIT_FSIZE, fsize),
                    (libc::RLIMIT_CORE, 0),
                ] {
                    let value = libc::rlimit {
                        rlim_cur: limit,
                        rlim_max: limit,
                    };
                    if libc::setrlimit(resource, &value) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let lifecycle_start = Instant::now();
        let child_status = (|| -> Result<Option<std::process::ExitStatus>, OptimizationFailure> {
            let mut child = RunningChild(
                command
                    .spawn()
                    .map_err(|e| fail("worker_unavailable", e.to_string()))?,
            );
            observation.children_started.0 = 1;
            if let Some(flag) = started {
                flag.store(true, Ordering::Release);
            }
            let status = loop {
                if let Some(status) = child
                    .try_wait()
                    .map_err(|e| fail("worker_io", e.to_string()))?
                {
                    break status;
                }
                if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                    // Isolated process group only; never affects peer engines.
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    let _ = child.wait();
                    return Ok(None);
                }
                std::thread::sleep(
                    Duration::from_millis(10)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            };
            Ok(Some(status))
        })();
        observation.child_lifecycle.record(
            lifecycle_start,
            !matches!(&child_status, Ok(Some(status)) if status.success()),
        );
        let Some(status) = child_status? else {
            return Ok(if cancel.load(Ordering::Relaxed) {
                Reply::Cancelled
            } else {
                Reply::Timeout
            });
        };
        if crate::evidence::digest(&runtime.executable)
            .map_err(|e| fail("worker_unavailable", e.to_string()))?
            != runtime.sha256
        {
            return Err(fail(
                "worker_changed",
                "Companion executable changed during evaluation.",
            ));
        }
        if let Err(e) = checkpoint(deadline, cancel) {
            return Ok(if e.code == "cancelled" {
                Reply::Cancelled
            } else {
                Reply::Timeout
            });
        }
        let length = std::fs::metadata(&output_path)
            .map_err(|e| fail("worker_io", e.to_string()))?
            .len();
        if length > wire_bytes as u64 {
            return Err(fail("retention_budget", "Worker reply exceeded byte cap."));
        }
        if !status.success() && !matches!(status.code(), Some(1 | 2 | 3 | 4 | 5 | 130)) {
            return Ok(Reply::Failed {
                error: fail(
                    if matches!(status.signal(), Some(libc::SIGXCPU)) {
                        "timeout"
                    } else {
                        "worker_resource_failure"
                    },
                    format!(
                        "Bounded child exit {:?}, signal {:?}; retained result was not substituted.",
                        status.code(),
                        status.signal()
                    ),
                ),
                stages: vec![],
            });
        }
        let reader = CheckedIo {
            inner: std::fs::File::open(&output_path)
                .map_err(|e| fail("worker_io", e.to_string()))?,
            remaining: wire_bytes,
            deadline,
            cancel,
        };
        let mut envelope: Envelope<Value> = match observation
            .reply_decode
            .measure(|| serde_json::from_reader(std::io::BufReader::new(reader)))
        {
            Ok(value) => value,
            Err(error) => {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(Reply::Cancelled);
                }
                if Instant::now() >= deadline {
                    return Ok(Reply::Timeout);
                }
                return Err(fail("invalid_worker_output", error.to_string()));
            }
        };
        if let Err(e) = checkpoint(deadline, cancel) {
            return Ok(if e.code == "cancelled" {
                Reply::Cancelled
            } else {
                Reply::Timeout
            });
        }
        if envelope.schema != "3dp/1" || envelope.meta["implementation_sha256"] != implementation()
        {
            return Err(fail(
                "worker_changed",
                "Worker implementation/protocol differs from campaign.",
            ));
        }
        // Missing/invalid observation is missing evidence, never a new gate.
        // The bounded reader/Value allocation already covers this fixed object.
        if let Ok(phases) = serde_json::from_value::<timing::ChildPhases>(
            envelope.meta["native_phase_timing"].take(),
        ) {
            observation.child = phases;
            observation.child_profiles_received.0 = 1;
        }
        match (envelope.ok, envelope.result, envelope.error) {
            (true, Some(payload), None) => Ok(Reply::Complete {
                payload,
                stages: envelope.stages,
            }),
            (false, None, Some(error)) => Ok(Reply::Failed {
                error,
                stages: envelope.stages,
            }),
            _ => Err(fail(
                "invalid_worker_output",
                "Worker returned inconsistent envelope.",
            )),
        }
    }
}

#[cfg(test)]
mod captured_wire_tests {
    use super::*;
    #[test]
    fn actual_captured_proposal_roundtrips_complete_internally_tagged_worker_task() {
        use super::super::{
            bound_donor::{CapturedDonor, MotionInput},
            donor::{EditPolicy, ProcessEdit, Range},
        };
        use crate::deposition::{Dialect, ImportOptions, Limits};
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode");
        let machine = lowering::MachineProfile::captured_q2(
            &path,
            "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
            &Limits::default(),
        )
        .unwrap();
        let donor = CapturedDonor::new(
            machine,
            ImportOptions {
                dialect: Dialect::Qidi,
                ..ImportOptions::default()
            },
        )
        .unwrap();
        let policy = EditPolicy {
            feed_mm_s: Range {
                min: 1.,
                max: donor.machine().max_feed_mm_s(),
            },
            acceleration_mm_s2: Range {
                min: 1.,
                max: donor.machine().max_acceleration_mm_s2(),
            },
            fan_fraction: Range { min: 0., max: 1. },
            nozzle_c: Range { min: 0., max: 300. },
            dwell_s: Range { min: 0., max: 1. },
            max_commanded_flow_mm3_s: 50.,
            max_edits: 2,
            clearance: None,
        };
        let line = donor
            .original()
            .source_text
            .lines()
            .enumerate()
            .filter(|(_, l)| *l == "M106 S0")
            .nth(1)
            .unwrap()
            .0
            + 1;
        let proposal = donor
            .propose(
                &[ProcessEdit::Fan {
                    line,
                    fraction: 0.75,
                }],
                &policy,
            )
            .unwrap();
        assert_eq!(proposal.edited().plan.source_text.lines().count(), 6012);
        assert!(!proposal.effects().event_commands.is_empty());
        let inputs = FrozenInputs::new(
            donor.original().source_text.as_bytes(),
            serde_json::json!({}),
            serde_json::json!({}),
            None,
        )
        .unwrap();
        let options = WorkerOptions::new(&SimOptions::default()).unwrap();
        let motion = MotionInput::new(&crate::sim_engine::process::MotionMachine {
            square_corner_velocity_mm_s: 5.,
            default_accel_mm_s2: 1000.,
            max_accel_mm_s2: Some(2000.),
            max_velocity_mm_s: Some(50.),
            minimum_cruise_ratio: 0.,
            macro_seconds: Default::default(),
        })
        .unwrap();
        let task = Task::CapturedEvaluate {
            machine: donor.machine(),
            import: &donor.original().options,
            proposal: &proposal,
            policy: &policy,
            inputs: &inputs,
            options,
            motion,
            evaluation_ms: 30_000,
        };
        let bytes = serde_json::to_vec(&task).unwrap();
        let decoded: OwnedTask = serde_json::from_slice(&bytes).unwrap();
        let OwnedTask::CapturedEvaluate {
            machine,
            import,
            proposal: restored,
            policy,
            inputs,
            options,
            motion,
            evaluation_ms,
        } = decoded
        else {
            panic!("wrong task kind")
        };
        assert_eq!(
            restored.effects().event_commands,
            proposal.effects().event_commands
        );
        assert_eq!(restored.edited().plan.sha256, proposal.edited().plan.sha256);
        assert_eq!(
            restored.edited().plan.source_text,
            proposal.edited().plan.source_text
        );
        let restored_task = Task::CapturedEvaluate {
            machine: &machine,
            import: &import,
            proposal: &restored,
            policy: &policy,
            inputs: &inputs,
            options,
            motion,
            evaluation_ms,
        };
        assert_eq!(
            serde_json::to_vec(&restored_task).unwrap(),
            bytes,
            "Every source, action, key, policy, model and identity field must survive unchanged"
        );
        let text = String::from_utf8(bytes).unwrap();
        let first = *proposal.effects().event_commands.keys().next().unwrap();
        for key in [
            first.to_string(),
            format!("0{first}"),
            format!("+{first}"),
            "-1".into(),
            "1.0".into(),
            format!("{}0", usize::MAX),
        ] {
            let changed = text.replacen(
                "\"event_commands\":{",
                &format!("\"event_commands\":{{\"{key}\":\"injected duplicate or malformed key\","),
                1,
            );
            assert_ne!(changed, text);
            assert!(
                serde_json::from_str::<OwnedTask>(&changed).is_err(),
                "Refuse duplicate, noncanonical or overflowing index {key}"
            );
        }
    }
}

#[cfg(test)]
mod flow_exit_tests {
    use super::*;
    #[test]
    fn failed_reply_observation_fits_only_within_original_fixed_wire_reservation() {
        let mut envelope = Envelope::<Value> {
            schema: "3dp/1".into(),
            contract_version: "1.1".into(),
            command: "optimization-worker".into(),
            ok: false,
            result: None,
            error: Some(fail("native_process_bound", "x".repeat(SUMMARY_RESERVE))),
            stages: vec![],
            warnings: vec![],
            recovery: vec![
                serde_json::json!({"argv":["fslicer-worker","--help"],"effect":"Inspect the offline worker contract."}),
            ],
            meta: serde_json::json!({"deterministic":true,"implementation_sha256":"0".repeat(64)}),
        };
        let content = super::super::serialized_size(&envelope, 8192).unwrap();
        let observation = observation_reply_bytes().unwrap();
        let original_limit = content + observation;
        assert_eq!(admit_wire(original_limit, content).unwrap(), content);
        assert_eq!(
            admit_wire(original_limit - 1, content).unwrap_err().code,
            "retention_budget"
        );
        // A tiny request must still reserve a failed-summary slot plus metadata.
        assert_eq!(
            admit_wire(SUMMARY_RESERVE + observation, 0).unwrap(),
            SUMMARY_RESERVE
        );
        assert_eq!(
            admit_wire(SUMMARY_RESERVE + observation - 1, 0)
                .unwrap_err()
                .code,
            "retention_budget"
        );
        let mut phases = timing::ChildPhases::default();
        for elapsed in [0, u64::MAX] {
            phases.task_execute.elapsed_ns.0 = elapsed;
            envelope.meta["native_phase_timing"] = serde_json::json!(phases);
            envelope.meta["deterministic"] = serde_json::json!(false);
            assert_eq!(
                super::super::serialized_size(&envelope, original_limit).unwrap(),
                original_limit
            );
            assert_eq!(
                super::super::serialized_size(&envelope, original_limit - 1)
                    .unwrap_err()
                    .code,
                "retention_budget"
            );
        }
    }
    #[test]
    fn flow_artifact_conflicts_keep_worker_exit_five_but_unknown_is_a_gate() {
        for (code, expected) in [
            ("native_flow_binding", 5),
            ("native_flow_partition", 5),
            ("unknown_native_command_flow", 1),
            ("resource_budget", 1),
        ] {
            assert_eq!(
                exit_code(&fail(code, "located byte/origin context")),
                expected
            );
        }
    }
}
