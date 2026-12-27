//! The declared headless-Blender adapter.
//!
//! This is the one path by which FModeller hands geometry to Blender. It runs only the pinned
//! scripts in `SCRIPTS` (plus their pinned helper), hashes the exact bytes it is about to run,
//! copies those bytes into a per-attempt directory under the document and executes the copy.
//! Geometry crosses in both directions as raw little-endian arrays (f64 positions, u32
//! triangles, u32 parent vertex/face IDs, u8 pins); nothing passes through a lossy importer.
//!
//! Two modes:
//! - `window`: a selected region (plus an optional halo) goes out as a submesh with every
//!   vertex touched by a face outside the selection pinned. The returned patch must reproduce
//!   the pinned vertices bit-exactly (or within a declared snap tolerance, reported) and the
//!   window's directed boundary edges exactly. Every face outside the window is re-emitted from
//!   the parent row, so it is byte-identical by construction; `install_local` verifies it.
//! - `whole`: one whole object goes out; the result is mapped back by exact position. A face is
//!   retained only when its three corner positions are bit-equal to a parent face in the same
//!   cyclic order. Every protected face must be retained.
//!
//! Nothing here judges validity: the transaction re-runs the mandatory FM04 checks on the
//! installed candidate (and FM09 thickness when requested) before anything is published. The
//! backend identity is `{kind: "blender_adapter", native: false}` in every record: an adapter
//! result never counts as a native success.
use super::super::cut_candidate::{
    Counts, CutCandidateSummary, CutMembershipMap, Kind, LocalOutput, install_local, placement,
    refused_by,
};
use super::super::measure::thickness::{SampleHandle, ScreenMode, ThicknessOptions, screen_thickness};
use super::super::measure::{self, MeasureLimits};
use super::super::mesh::{IDENTITY, Mesh, ModelAsset, ModelError, ModelRecovery, ModelResult};
use super::super::operations::{
    FaceOrigin, GeneratedRole, SplitCornerTrace, Work, asset_resident_bytes,
};
use super::super::select::FaceSet;
use super::super::spatial::{FaceRef, SpatialIndex, SpatialLimits};
use super::patch_verify::{self, PatchRequirement};
use crate::machine::MachineContext;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const BACKEND_KIND: &str = "blender_adapter";
pub const REQUEST_SCHEMA: &str = "3dp/model-blender-adapter-request/1";
pub const RESULT_SCHEMA: &str = "3dp/model-blender-adapter-result/1";
pub const ATTEMPT_SCHEMA: &str = "3dp/model-blender-attempt/1";
pub const OUTCOME_SCHEMA: &str = "3dp/model-blender-outcome/1";
pub const EFFECT_SCHEMA: &str = "3dp/model-blender-adapter-effect/1";
/// Budget defaults and request bounds are data, read from this repository file.
pub const PROFILE: &str = "profiles/fmodeller/blender-adapter.toml";
const PROFILE_SCHEMA: &str = "3dp/fmodeller-blender-adapter/1";
const SCRIPT_DIR: &str = "kernel/blender";
/// Attempt directories live beside the document's immutable records.
pub const ATTEMPTS_DIR: &str = "adapter-attempts";
const NONE: u32 = u32::MAX;
const HASH_ENTRY_BYTES: u64 = 64;

pub(crate) const BLENDER: Kind = Kind {
    code: "blender_adapter_refused",
    field: "blender",
    noun: "Blender adapter",
};

// ------------------------------------------------------------------ pinned scripts

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterMode {
    Window,
    Whole,
}

impl AdapterMode {
    fn name(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Whole => "whole",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PinnedFile {
    pub name: &'static str,
    pub sha256: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct PinnedScript {
    pub file: PinnedFile,
    pub modes: &'static [AdapterMode],
    pub purpose: &'static str,
    /// A test script exists only to drive refusal paths; it is never an editing operation.
    pub test_only: bool,
}

/// Imported by every script; verified and copied with each of them.
pub const HELPER: PinnedFile = PinnedFile {
    name: "adapter_io",
    sha256: "4bff6a186171477ae92af11dc8e78a357f87da9806c42625871a535b840a8d96",
};

/// The only scripts the adapter will run. Changing a script's bytes without changing its pin
/// here makes every run refuse with exit 5.
pub const SCRIPTS: [PinnedScript; 6] = [
    PinnedScript {
        file: PinnedFile {
            name: "adapter_region_smooth",
            sha256: "b7055c1a7ff3677061b119cfb8cb9272bbc61b5bee7bac60636d0295c68fcd1c",
        },
        modes: &[AdapterMode::Window],
        purpose: "bmesh.ops.smooth_vert on unpinned window vertices with an iteration count and a per-vertex displacement clamp",
        test_only: false,
    },
    PinnedScript {
        file: PinnedFile {
            name: "adapter_identity",
            sha256: "9455eb7970641edc276c70a8512e8e9f05a23ac6e58849c9f9479db09deae8b0",
        },
        modes: &[AdapterMode::Window, AdapterMode::Whole],
        purpose: "Round trip through a Blender mesh and bmesh with no edit; proves exact correspondence",
        test_only: false,
    },
    PinnedScript {
        file: PinnedFile {
            name: "adapter_join_fillet",
            sha256: "1d8ce7a23335c4f41628318b9828f5cc79fc9eb435515a9fe449b2b4d87cecad",
        },
        modes: &[AdapterMode::Window],
        purpose: "Rolling-ball fillet of radius_mm where a sculpture meets the flat base top plane_z_mm: refines interior band edges near the join, moves corner-wedge vertices onto the spine balls; used by the blend operation",
        test_only: false,
    },
    PinnedScript {
        file: PinnedFile {
            name: "adapter_test_defect",
            sha256: "b6a5123868e5d29d7a68cbc23458dd8aed72dffe9264aa9092c6b4a185a7547f",
        },
        modes: &[AdapterMode::Window, AdapterMode::Whole],
        purpose: "TEST ONLY: returns an open boundary, a self-intersection or a late result so native re-verification and resource bounds can be shown to refuse",
        test_only: true,
    },
    PinnedScript {
        file: PinnedFile {
            name: "adapter_repair_patch",
            sha256: "b90ecb76e64491fe19789209eaeee5e63250b0c3f7cfd2075a9db3861ae4289a",
        },
        modes: &[AdapterMode::Window],
        purpose: "Delete the selected window faces, cap each seam loop, refine to the seam edge length and relax the new vertices with the seam pinned (membrane patch); used by model repair",
        test_only: false,
    },
    PinnedScript {
        file: PinnedFile {
            name: "adapter_text_relief",
            sha256: "015e4e818fafcb592e2d3c85e8d9a864b9c63c48e43f97ece354ec5149ad93bd",
        },
        modes: &[AdapterMode::Whole],
        purpose: "Extrude the native text footprint (attachment footprint.json) between t_min_mm and t_max_mm of the text frame into a closed solid, union or subtract it with the Exact Boolean, triangulate, and measure each glyph with Blender's FreeType reader of the attached font; used by the text edit",
        test_only: false,
    },
];

pub fn script_path(root: &Path, name: &str) -> PathBuf {
    root.join(SCRIPT_DIR).join(format!("{name}.py"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::evidence::hex_lower(&Sha256::digest(bytes))
}

/// Compact capability record: every pinned script, its hash and that it is non-native.
pub fn contract() -> Value {
    json!({
        "backend":{"kind":BACKEND_KIND,"native":false},
        "operation":{"kind":"blender","parameters":["script","mode","args","budget","halo_rings","snap_tolerance_mm","thickness","patch"]},
        "patch":"Window mode only. {max_edge_length_mm, max_deviation_mm, close_open_edges}: the selected faces may be replaced by new faces; every window (component of the selected faces) must receive a connected patch, every new edge must be at most max_edge_length_mm, and the two-sided vertex/centroid distance between patch and removed faces at most max_deviation_mm, all measured natively. close_open_edges lets the patch close window edges that no outside face uses; seam edges stay exact. The face_role exchange array marks selected (1) and halo (2) faces.",
        "helper":{"name":HELPER.name,"sha256":HELPER.sha256,"path":format!("{SCRIPT_DIR}/{}.py",HELPER.name)},
        "scripts":SCRIPTS.iter().map(|s| json!({"name":s.file.name,"sha256":s.file.sha256,
            "path":format!("{SCRIPT_DIR}/{}.py",s.file.name),"modes":s.modes.iter().map(|m| m.name()).collect::<Vec<_>>(),
            "purpose":s.purpose,"test_only":s.test_only,"native":false})).collect::<Vec<_>>(),
        "budget_profile":PROFILE,
        "invocation":"<engines.blender from the machine profile> --factory-startup -b -t THREADS --python-exit-code 1 --python ATTEMPT/scripts/SCRIPT.py -- ATTEMPT/request.json, in a transient systemd user unit with MemoryMax, MemorySwapMax=0, RuntimeMaxSec and TasksMax from the budget",
        "exchange":"Raw little-endian arrays in ATTEMPT/in and ATTEMPT/out: positions f64 xyz, triangles u32, vertex_ids u32, vertex_pinned u8 (input), face_ids u32; 0xFFFFFFFF means no parent ID",
        "window":"Selection on one object (identity or similarity transform; Blender sees world millimetres) plus halo_rings of unprotected context faces. Vertices touched by any face outside the selection are pinned. The result must reproduce pinned vertices bit-exactly (or within snap_tolerance_mm, reported) and the window's directed boundary edges; halo faces must come back unchanged; faces outside the window are re-emitted from the parent. A protected face in the selection refuses before Blender runs.",
        "whole":"The selection must be every face of one object (identity or similarity transform). Faces are retained only when their corner positions are bit-equal to a parent face in the same cyclic order; every protected face must be retained. Other faces are changed (script kept a parent face ID) or generated.",
        "verification":"The transaction requires all eight FM04 world checks with all_objects intersections on the installed result; thickness (FM09) runs on changed faces when requested. A refusal publishes nothing and is recorded in the attempt's outcome.json.",
        "exit_codes":{"2":"invalid request, unknown script, protected face in window","3":"Blender absent from the machine profile, systemd-run or the budget profile unavailable","4":"Blender exited non-zero, timed out, was OOM-killed or wrote invalid output","5":"pinned script bytes differ from their pin","1":"result refused by native re-verification"},
        "lineage":"method blender_adapter; changed and generated faces are class generated/adapter with no ancestor, so a feature containing them becomes unresolved rather than silently carried",
        "does_not_establish":"The adapter is plumbing. A re-verified result is not repair, boolean or relief capability, and it is not printability."
    })
}

// ------------------------------------------------------------------ request parameters

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterBudget {
    pub memory_mib: u64,
    pub runtime_s: u64,
    pub tasks: u32,
    pub threads: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThicknessRequirement {
    pub min_thickness_mm: f64,
    pub max_distance_mm: f64,
    pub agreement_tolerance_mm: f64,
    /// Changed faces sampled at their centroids, evenly spaced; at most 256.
    pub max_samples: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlenderParams {
    pub script: String,
    pub mode: AdapterMode,
    #[serde(default)]
    pub args: Map<String, Value>,
    /// Absent fields of the profile default are not merged: give all four or none.
    #[serde(default)]
    pub budget: Option<AdapterBudget>,
    #[serde(default)]
    pub halo_rings: u32,
    #[serde(default)]
    pub snap_tolerance_mm: Option<f64>,
    #[serde(default)]
    pub thickness: Option<ThicknessRequirement>,
    /// Gates for a script that replaces the selected faces with a new patch (window mode).
    #[serde(default)]
    pub patch: Option<PatchRequirement>,
    /// Extra input files written to ATTEMPT/in/NAME and named in request.json `attachments`
    /// (hashed and recorded like every other input). Set only by native operations built on
    /// the adapter (for example text's font and footprint); a request cannot supply them.
    #[serde(skip)]
    pub attachments: Vec<Attachment>,
}

/// One extra adapter input file.
#[derive(Clone, Debug, Default)]
pub struct Attachment {
    /// File name under ATTEMPT/in: ASCII letters, digits, '.', '-' and '_'.
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileLimits {
    max_memory_mib: u64,
    max_runtime_s: u64,
    max_tasks: u32,
    max_threads: u32,
    max_halo_rings: u32,
    max_result_json_bytes: u64,
    stderr_tail_bytes: u64,
    probe_memory_mib: u64,
    probe_runtime_s: u64,
    kill_grace_s: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    schema: String,
    budget: AdapterBudget,
    limits: ProfileLimits,
}

// ------------------------------------------------------------------ errors

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut error = ModelError::new(code, message, exit);
    error.field = Some(field.into());
    error.hint = "Nothing was published and the head is unchanged. The attempt directory named in the message (when one was created) keeps the inputs, logs and reason.".into();
    error
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    fail("blender_adapter_invalid", field, message, 2)
}

fn environment(field: &str, message: impl Into<String>, hint: impl Into<String>) -> ModelError {
    let mut error = fail("environment_unavailable", field, message, 3);
    error.hint = hint.into();
    error.recovery.push(ModelRecovery {
        argv: vec!["3dp".into(), "doctor".into(), "--json".into()],
        effect: "Read-only report of which engines and profiles this machine resolves.".into(),
    });
    error
}

fn io_error(field: &str, path: &Path, error: std::io::Error) -> ModelError {
    fail(
        "blender_adapter_io",
        field,
        format!("{}: {error}", path.display()),
        3,
    )
}

fn budget_error(field: &str) -> ModelError {
    fail(
        "edit_budget_exceeded",
        field,
        format!("Blender adapter work exceeds {field}"),
        2,
    )
}

fn load_profile(root: &Path) -> ModelResult<Profile> {
    let path = root.join(PROFILE);
    let text = fs::read_to_string(&path).map_err(|e| {
        environment(
            "profile",
            format!("Blender adapter budget profile {} is unreadable: {e}", path.display()),
            format!("Restore {PROFILE} from the repository."),
        )
    })?;
    let profile: Profile = toml::from_str(&text).map_err(|e| {
        environment(
            "profile",
            format!("Blender adapter budget profile {} is invalid: {e}", path.display()),
            format!("Fix {PROFILE}; its shape is documented in docs/fmodeller/BLENDER-ADAPTER.md."),
        )
    })?;
    if profile.schema != PROFILE_SCHEMA {
        return Err(environment(
            "profile",
            format!("{} declares schema {:?}, not {PROFILE_SCHEMA}", path.display(), profile.schema),
            format!("Set schema = \"{PROFILE_SCHEMA}\" in {PROFILE}."),
        ));
    }
    Ok(profile)
}

fn validate_budget(budget: &AdapterBudget, limits: &ProfileLimits) -> ModelResult<()> {
    if budget.memory_mib == 0 || budget.memory_mib > limits.max_memory_mib {
        return Err(invalid(
            "budget.memory_mib",
            format!("memory_mib must be 1..={}", limits.max_memory_mib),
        ));
    }
    if budget.runtime_s == 0 || budget.runtime_s > limits.max_runtime_s {
        return Err(invalid(
            "budget.runtime_s",
            format!("runtime_s must be 1..={}", limits.max_runtime_s),
        ));
    }
    if budget.tasks == 0 || budget.tasks > limits.max_tasks {
        return Err(invalid("budget.tasks", format!("tasks must be 1..={}", limits.max_tasks)));
    }
    if budget.threads == 0 || budget.threads > limits.max_threads {
        return Err(invalid(
            "budget.threads",
            format!("threads must be 1..={}", limits.max_threads),
        ));
    }
    Ok(())
}

fn pinned_script(name: &str) -> ModelResult<&'static PinnedScript> {
    SCRIPTS.iter().find(|s| s.file.name == name).ok_or_else(|| {
        invalid(
            "script",
            format!(
                "{name:?} is not a pinned adapter script; pinned: {}",
                SCRIPTS.iter().map(|s| s.file.name).collect::<Vec<_>>().join(", ")
            ),
        )
    })
}

/// Read the file, hash its bytes and refuse (exit 5) unless they match the pin.
fn verified_bytes(root: &Path, pin: &PinnedFile) -> ModelResult<Vec<u8>> {
    let path = script_path(root, pin.name);
    let bytes = fs::read(&path).map_err(|e| {
        environment(
            "script",
            format!("Pinned adapter script {} is unreadable: {e}", path.display()),
            "Restore the kernel/blender scripts from the repository.",
        )
    })?;
    let actual = sha256_hex(&bytes);
    if actual != pin.sha256 {
        let relative = format!("{SCRIPT_DIR}/{}.py", pin.name);
        let mut error = fail(
            "blender_adapter_script_changed",
            "script",
            format!(
                "{} has sha256 {actual}, but the adapter pins {}; Blender was not started.",
                path.display(),
                pin.sha256
            ),
            5,
        );
        error.hint = format!(
            "Restore the pinned bytes of {relative} (git checkout -- {relative}), or deliberately re-pin it in rust-port/src/modeller/adapters/blender.rs with a reviewed change."
        );
        error.recovery = vec![
            ModelRecovery {
                argv: vec![
                    "git".into(),
                    "-C".into(),
                    root.display().to_string(),
                    "diff".into(),
                    "--".into(),
                    relative.clone(),
                ],
                effect: format!("Read-only: show how {relative} differs from the committed bytes."),
            },
            ModelRecovery {
                argv: vec!["sha256sum".into(), path.display().to_string()],
                effect: format!("Read-only: hash the file on disk to compare with pin {}.", pin.sha256),
            },
        ];
        return Err(error);
    }
    Ok(bytes)
}

// ------------------------------------------------------------------ bounded runner

#[derive(Clone, Debug, Serialize)]
pub struct EngineRun {
    pub argv: Vec<String>,
    pub unit: String,
    pub exit_code: i32,
    /// systemd's "Finished with result" value: success, exit-code, oom-kill, timeout, ...
    pub result: Option<String>,
    pub watchdog_killed: bool,
    pub wall_ms: u64,
    /// systemd's "Memory peak" for the unit's cgroup.
    pub peak_memory_bytes: Option<u64>,
    pub limits: AdapterBudget,
    pub stdout: String,
    pub stderr: String,
}

impl EngineRun {
    fn succeeded(&self) -> bool {
        self.exit_code == 0
            && !self.watchdog_killed
            && self.result.as_deref().is_none_or(|r| r == "success")
    }
    fn failure_kind(&self) -> &'static str {
        match self.result.as_deref() {
            Some("oom-kill") => "out_of_memory",
            Some("timeout") => "timeout",
            _ if self.watchdog_killed => "timeout",
            _ => "exit_code",
        }
    }
}

fn parse_size(token: &str) -> Option<u64> {
    let token = token.trim();
    let split = token.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (number, suffix) = token.split_at(split);
    let value: f64 = number.parse().ok()?;
    let scale = match suffix.chars().next()? {
        'B' => 1.0,
        'K' => 1024.0,
        'M' => 1024.0 * 1024.0,
        'G' => 1024.0 * 1024.0 * 1024.0,
        'T' => 1024.0_f64.powi(4),
        _ => return None,
    };
    Some((value * scale).round() as u64)
}

fn tail(path: &Path, bytes: u64) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = length.saturating_sub(bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    let _ = file.take(bytes).read_to_end(&mut buffer);
    String::from_utf8_lossy(&buffer).into_owned()
}

fn systemd_run() -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join("systemd-run"))
            .find(|p| p.is_file())
    })
}

/// A transient systemd user service bounded by the budget. The existing conductor runner
/// (`engine::run_engine`) fixes TasksMax and merges the streams; this one takes TasksMax from
/// the request's budget and keeps stdout and stderr apart.
fn run_bounded(
    argv: &[String],
    directory: &Path,
    name: &str,
    budget: &AdapterBudget,
    grace_s: u64,
) -> ModelResult<EngineRun> {
    if !cfg!(target_os = "linux") {
        return Err(environment(
            "runtime",
            "The Blender adapter's bounded runner uses systemd-run and is available on Linux only.",
            "Run the adapter on a Linux host with a systemd user session.",
        ));
    }
    let runner = systemd_run().ok_or_else(|| {
        environment(
            "runtime",
            "systemd-run is not on PATH; the adapter never runs Blender unbounded.",
            "Install systemd or run on a host with a systemd user session.",
        )
    })?;
    let unit = format!("3dp-fm-blender-{}", uuid::Uuid::new_v4().simple());
    let stdout_path = directory.join(format!("{name}.stdout.log"));
    let stderr_path = directory.join(format!("{name}.stderr.log"));
    let open = |path: &Path| {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| io_error("attempt", path, e))
    };
    let stdout = open(&stdout_path)?;
    let stderr = open(&stderr_path)?;
    let mut command = std::process::Command::new(&runner);
    command
        .args([
            "--user".to_string(),
            "--wait".into(),
            "--pipe".into(),
            "--collect".into(),
            format!("--working-directory={}", directory.display()),
            "--unit".into(),
            unit.clone(),
            "-p".into(),
            format!("MemoryMax={}M", budget.memory_mib),
            "-p".into(),
            "MemorySwapMax=0".into(),
            "-p".into(),
            format!("RuntimeMaxSec={}", budget.runtime_s),
            "-p".into(),
            "LimitCORE=0".into(),
            "-p".into(),
            format!("TasksMax={}", budget.tasks),
            "--".into(),
            "env".into(),
            "-u".into(),
            "PYTHONPATH".into(),
            "-u".into(),
            "PYTHONHOME".into(),
            "PYTHONNOUSERSITE=1".into(),
            "LIBGL_ALWAYS_SOFTWARE=1".into(),
        ])
        .args(argv)
        .current_dir(directory)
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|e| io_error("runtime", &runner, e))?;
    let deadline = started + Duration::from_secs(budget.runtime_s.saturating_add(grace_s));
    let (exit_code, watchdog_killed) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status.code().unwrap_or(-1), false),
            Ok(None) => {}
            Err(e) => return Err(io_error("runtime", &runner, e)),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", &unit])
                .output();
            break (124, true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let text = tail(&stderr_path, 64 * 1024);
    let mut result = None;
    let mut peak = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Finished with result:") {
            result = Some(rest.trim().to_string());
        }
        if let Some(rest) = line.strip_prefix("Memory peak:") {
            peak = parse_size(rest.split_whitespace().next().unwrap_or(""));
        }
    }
    Ok(EngineRun {
        argv: argv.to_vec(),
        unit,
        exit_code,
        result,
        watchdog_killed,
        wall_ms,
        peak_memory_bytes: peak,
        limits: budget.clone(),
        stdout: format!("{name}.stdout.log"),
        stderr: format!("{name}.stderr.log"),
    })
}

// ------------------------------------------------------------------ records

#[derive(Clone, Debug, Serialize)]
pub struct FileRecord {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Backend {
    pub kind: &'static str,
    pub native: bool,
    pub executable: String,
    pub blender_version: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScriptIdentity {
    pub name: String,
    pub path: String,
    pub sha256: String,
    pub test_only: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ExchangeCounts {
    pub selected_faces: u64,
    pub halo_faces: u64,
    pub window_faces: u64,
    pub vertices: u64,
    pub pinned_vertices: u64,
    pub output_vertices: u64,
    pub output_faces: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MappingReport {
    pub retained_faces: u64,
    pub changed_faces: u64,
    pub generated_faces: u64,
    pub removed_parent_faces: u64,
    pub unchanged_outside_faces: u64,
    pub exact_vertices: u64,
    pub moved_vertices: u64,
    pub appended_vertices: u64,
    pub position_fallback_vertices: u64,
    pub unreferenced_parent_vertices: u64,
    pub max_vertex_displacement_mm: f64,
    pub snapped_vertices: u64,
    pub max_snap_mm: f64,
    pub boundary_edges: u64,
    /// Open window edges (used by no outside face) that the result closed; only with a patch
    /// requirement that sets close_open_edges.
    pub open_edges_closed: u64,
    pub protected_faces_retained: u64,
    pub corner_attributes_carried: u64,
    pub corner_attributes_defaulted: u64,
    pub stale_authored_normals: u64,
    pub exact_fraction_of_parent_faces: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct AdapterReport {
    pub schema: &'static str,
    pub backend: Backend,
    pub script: ScriptIdentity,
    pub helper: ScriptIdentity,
    pub mode: &'static str,
    pub args: Value,
    pub budget: AdapterBudget,
    pub request_sha256: String,
    pub attempt: String,
    pub attempt_record_sha256: String,
    pub inputs: Vec<FileRecord>,
    pub outputs: Vec<FileRecord>,
    pub engine: Value,
    pub exchange: ExchangeCounts,
    pub mapping: MappingReport,
    pub script_report: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thickness: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<Value>,
    pub native_verification: &'static str,
}

/// Installed candidate, shaped like the cut/repair/construct candidates so the transaction's
/// lineage, feature carry, FM04 recheck and publication are shared.
pub struct BlenderCandidate {
    pub asset: ModelAsset,
    pub mapping: CutMembershipMap,
    pub faces: Vec<FaceOrigin>,
    pub split_corners: Vec<SplitCornerTrace>,
    pub summary: CutCandidateSummary,
    pub report: AdapterReport,
}

/// Where the transaction is, so a refusal after the adapter returned lands in the attempt.
pub struct AttemptHandle {
    pub directory: PathBuf,
}

pub struct AdapterContext<'a> {
    pub document: &'a Path,
    pub request_id: &'a str,
    pub operation_id: &'a str,
    /// Remaining edit time; Blender's runtime is clamped to it.
    pub remaining_ms: u64,
}

fn write_new(path: &Path, bytes: &[u8]) -> ModelResult<FileRecord> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_error("attempt", path, e))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| io_error("attempt", path, e))?;
    Ok(FileRecord {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        sha256: sha256_hex(bytes),
        bytes: bytes.len() as u64,
    })
}

fn write_json_new(path: &Path, value: &Value) -> ModelResult<String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| fail("blender_adapter_io", "attempt", e.to_string(), 3))?;
    Ok(write_new(path, &bytes)?.sha256)
}

/// Record the final outcome of an attempt once; later calls for the same attempt are ignored.
pub fn record_outcome(handle: &AttemptHandle, outcome: Value) {
    let path = handle.directory.join("outcome.json");
    if path.exists() {
        return;
    }
    let _ = write_json_new(
        &path,
        &json!({"schema":OUTCOME_SCHEMA,"backend":{"kind":BACKEND_KIND,"native":false},"outcome":outcome}),
    );
}

fn engine_failure(
    attempt: &Path,
    record: &mut Value,
    run: &EngineRun,
    stderr_tail: u64,
    what: &str,
) -> ModelError {
    let kind = run.failure_kind();
    let tail_text = tail(&attempt.join(&run.stderr), stderr_tail);
    record["status"] = json!("engine_failed");
    record["failure"] = json!({"stage":what,"kind":kind,"exit_code":run.exit_code,"result":run.result,
        "watchdog_killed":run.watchdog_killed,"stderr_tail":tail_text});
    let _ = write_json_new(&attempt.join("attempt.json"), record);
    let mut error = fail(
        "blender_adapter_engine_failed",
        "blender",
        format!(
            "Blender {what} failed ({kind}: exit {}, systemd result {}); nothing was published. Attempt: {}",
            run.exit_code,
            run.result.as_deref().unwrap_or("unreported"),
            attempt.display()
        ),
        4,
    );
    error.hint = format!(
        "Read {} for the engine's stderr. Raise budget.memory_mib/runtime_s only if the work genuinely needs it, then retry with a new request_id.",
        attempt.join(&run.stderr).display()
    );
    error
}

// ------------------------------------------------------------------ helpers

fn bits(p: [f64; 3]) -> [u64; 3] {
    [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()]
}
fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}
fn le_bytes_f64(values: impl Iterator<Item = f64>, capacity: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(capacity * 8);
    for v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}
fn le_bytes_u32(values: impl Iterator<Item = u32>, capacity: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(capacity * 4);
    for v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

struct Output {
    positions: Vec<[f64; 3]>,
    triangles: Vec<[u32; 3]>,
    vertex_ids: Vec<u32>,
    face_ids: Vec<u32>,
    records: Vec<FileRecord>,
    exchange: Value,
    report: Value,
}

fn output_invalid(attempt: &Path, message: impl Into<String>) -> ModelError {
    fail(
        "blender_adapter_output_invalid",
        "blender.output",
        format!(
            "{}; the script's output was not accepted. Attempt: {}",
            message.into(),
            attempt.display()
        ),
        4,
    )
}

fn read_output(attempt: &Path, limits: &ProfileLimits, work: &mut Work) -> ModelResult<Output> {
    let out = attempt.join("out");
    let result_path = out.join("result.json");
    let size = fs::metadata(&result_path)
        .map_err(|_| output_invalid(attempt, "out/result.json is missing"))?
        .len();
    if size > limits.max_result_json_bytes {
        return Err(output_invalid(attempt, "out/result.json exceeds its size bound"));
    }
    let bytes = fs::read(&result_path).map_err(|e| io_error("blender.output", &result_path, e))?;
    let mut records = vec![FileRecord {
        name: "result.json".into(),
        sha256: sha256_hex(&bytes),
        bytes: bytes.len() as u64,
    }];
    let result: Value = serde_json::from_slice(&bytes)
        .map_err(|e| output_invalid(attempt, format!("out/result.json is not JSON: {e}")))?;
    if result["schema"] != RESULT_SCHEMA {
        return Err(output_invalid(attempt, "out/result.json has the wrong schema"));
    }
    let count = |key: &str| {
        result[key]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or_else(|| output_invalid(attempt, format!("result.{key} is not a count")))
    };
    let (n, m) = (count("vertex_count")?, count("face_count")?);
    let mut read = |key: &str, stride: usize, items: usize| -> ModelResult<Vec<u8>> {
        let name = result["files"][key]
            .as_str()
            .filter(|s| !s.contains('/') && !s.contains('\\') && !s.starts_with('.'))
            .ok_or_else(|| output_invalid(attempt, format!("result.files.{key} is not a plain file name")))?;
        let path = out.join(name);
        let expected = items
            .checked_mul(stride)
            .ok_or_else(|| budget_error("max_bytes"))?;
        let actual = fs::metadata(&path)
            .map_err(|_| output_invalid(attempt, format!("out/{name} is missing")))?
            .len();
        if actual != expected as u64 {
            return Err(output_invalid(
                attempt,
                format!("out/{name} has {actual} bytes, expected {expected}"),
            ));
        }
        work.admit(expected as u64)?;
        let data = fs::read(&path).map_err(|e| io_error("blender.output", &path, e))?;
        records.push(FileRecord {
            name: name.to_string(),
            sha256: sha256_hex(&data),
            bytes: data.len() as u64,
        });
        Ok(data)
    };
    let raw_positions = read("positions", 24, n)?;
    let raw_triangles = read("triangles", 12, m)?;
    let raw_vertex_ids = read("vertex_ids", 4, n)?;
    let raw_face_ids = read("face_ids", 4, m)?;
    work.step((n + m) as u64)?;
    let f64s = |b: &[u8]| -> Vec<f64> {
        b.chunks_exact(8)
            .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
            .collect()
    };
    let u32s = |b: &[u8]| -> Vec<u32> {
        b.chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    };
    let flat = f64s(&raw_positions);
    let positions: Vec<[f64; 3]> = flat.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
    if positions.iter().flatten().any(|v| !v.is_finite()) {
        return Err(output_invalid(attempt, "a result position is not finite"));
    }
    let flat = u32s(&raw_triangles);
    let triangles: Vec<[u32; 3]> = flat.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
    if triangles.iter().flatten().any(|&i| i as usize >= n) {
        return Err(output_invalid(attempt, "a result triangle index is out of range"));
    }
    Ok(Output {
        positions,
        triangles,
        vertex_ids: u32s(&raw_vertex_ids),
        face_ids: u32s(&raw_face_ids),
        records,
        exchange: result["exchange"].clone(),
        report: result["report"].clone(),
    })
}

// ------------------------------------------------------------------ prepare

/// Extract, run, re-import and stitch one adapter operation into an installed candidate.
/// `attempt` receives the attempt directory as soon as one exists.
#[allow(clippy::too_many_arguments)]
pub fn prepare(
    context: &AdapterContext<'_>,
    parent: &ModelAsset,
    selected: &FaceSet,
    protected: &FaceSet,
    params: &BlenderParams,
    work: &mut Work,
    attempt: &mut Option<AttemptHandle>,
) -> ModelResult<BlenderCandidate> {
    work.check()?;
    // Request validation that needs no repository state.
    let pin = pinned_script(&params.script)?;
    if !pin.modes.contains(&params.mode) {
        return Err(invalid(
            "mode",
            format!("{} does not run in {} mode", pin.file.name, params.mode.name()),
        ));
    }
    if params.mode == AdapterMode::Whole && (params.halo_rings != 0 || params.snap_tolerance_mm.is_some()) {
        return Err(invalid(
            "mode",
            "halo_rings and snap_tolerance_mm apply to window mode only",
        ));
    }
    if let Some(patch) = &params.patch {
        if params.mode != AdapterMode::Window {
            return Err(invalid("patch", "patch gates apply to window mode only"));
        }
        patch.validate().map_err(|m| invalid("patch", m))?;
    }
    if params
        .snap_tolerance_mm
        .is_some_and(|t| !t.is_finite() || t < 0.0)
    {
        return Err(invalid("snap_tolerance_mm", "must be finite and nonnegative"));
    }
    if let Some(t) = &params.thickness {
        if !(t.min_thickness_mm.is_finite()
            && t.min_thickness_mm > 0.0
            && t.max_distance_mm.is_finite()
            && t.max_distance_mm > t.min_thickness_mm
            && t.agreement_tolerance_mm.is_finite()
            && t.agreement_tolerance_mm > 0.0
            && (1..=256).contains(&t.max_samples))
        {
            return Err(invalid(
                "thickness",
                "min_thickness_mm > 0, max_distance_mm > min, agreement_tolerance_mm > 0 and max_samples 1..=256 are required",
            ));
        }
    }
    for (i, a) in params.attachments.iter().enumerate() {
        let reserved = ["positions.f64", "triangles.u32", "vertex_ids.u32", "vertex_pinned.u8", "face_ids.u32", "face_role.u8"];
        if a.name.is_empty()
            || a.name.len() > 64
            || a.name.starts_with('.')
            || !a.name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
            || reserved.contains(&a.name.as_str())
            || params.attachments[..i].iter().any(|b| b.name == a.name)
        {
            return Err(invalid("attachments", format!("attachment name {:?} is invalid or repeated", a.name)));
        }
    }
    let args_bytes = serde_json::to_vec(&params.args).map_err(|e| invalid("args", e.to_string()))?;
    if args_bytes.len() > 64 * 1024 {
        return Err(invalid("args", "script arguments exceed 64 KiB"));
    }

    // Selection shape and protection: refused before any file is written or Blender runs.
    let parent_bytes = asset_resident_bytes(parent)?;
    work.admit(parent_bytes)?;
    work.admit(selected.allocated_bytes())?;
    work.admit(protected.allocated_bytes())?;
    let (Some(&first), Some(&last)) = (selected.faces().first(), selected.faces().last()) else {
        return Err(invalid("selection", "The adapter needs a nonempty selection"));
    };
    if first.object != last.object {
        return Err(invalid(
            "selection",
            "An adapter operation changes exactly one object; split the request per object",
        ));
    }
    let (object_index, mesh_index) = (first.object, first.mesh);
    let object = parent
        .objects
        .get(object_index)
        .ok_or_else(|| invalid("selection", "Selected object is absent"))?;
    if object.mesh != mesh_index {
        return Err(invalid("selection", "Selected faces name a different mesh than the object"));
    }
    // Blender sees world millimetres. A similarity transform (uniform positive scale, rotation,
    // translation; e.g. a GLB unit/height normalization) maps both ways; positions that come
    // back bit-equal to what was sent are restored to their exact mesh-local values.
    let to_world = object.transform;
    let scale = if to_world == IDENTITY {
        1.0
    } else {
        similarity_scale(&to_world).ok_or_else(|| {
            invalid(
                "selection",
                "The adapter needs the selected object's transform to be a similarity (uniform positive scale, rotation, translation); bake other transforms with place/transform first",
            )
        })?
    };
    let pm = &parent.meshes[mesh_index];
    let (nv, nf) = (pm.positions.len(), pm.triangles.len());
    if nv >= NONE as usize || nf >= NONE as usize {
        return Err(invalid("selection", "Mesh exceeds the u32 exchange encoding"));
    }
    // 0 outside, 1 selected, 2 halo.
    let mut in_window = work.vec::<u8>(nf)?;
    in_window.resize(nf, 0);
    let mut is_protected = work.vec::<bool>(nf)?;
    is_protected.resize(nf, false);
    for &face in protected.faces() {
        work.step(1)?;
        if face.object == object_index && face.mesh == mesh_index && face.face < nf {
            is_protected[face.face] = true;
        }
    }
    let mut selected_count = 0u64;
    for &face in selected.faces() {
        work.step(1)?;
        if face.object != object_index || face.face >= nf {
            return Err(invalid("selection", "Selection leaves its object"));
        }
        in_window[face.face] = 1;
        selected_count += 1;
    }
    let protected_on_object = is_protected.iter().filter(|&&p| p).count() as u64;
    let mut halo_count = 0u64;
    match params.mode {
        AdapterMode::Whole => {
            if selected_count != nf as u64 {
                return Err(invalid(
                    "selection",
                    format!(
                        "Whole mode needs every face of object {object_index} ({nf}); the selection has {selected_count}"
                    ),
                ));
            }
        }
        AdapterMode::Window => {
            if let Some(face) = (0..nf).find(|&f| in_window[f] == 1 && is_protected[f]) {
                return Err(fail(
                    "blender_adapter_window_protected",
                    "selection",
                    format!(
                        "Selected face {face} of object {object_index} belongs to a protected feature; the window may not contain protected faces. Blender was not started."
                    ),
                    2,
                ));
            }
            // Rings grow by exact corner position, the connectivity of unwelded STL soups.
            for _ in 0..params.halo_rings {
                work.step((nf as u64).saturating_mul(6))?;
                let mut marked: HashSet<[u64; 3]> = HashSet::new();
                for f in 0..nf {
                    if in_window[f] != 0 {
                        for &v in &pm.triangles[f] {
                            marked.insert(bits(pm.positions[v as usize]));
                        }
                    }
                }
                let charge = (marked.len() as u64).saturating_mul(HASH_ENTRY_BYTES);
                work.admit(charge)?;
                let grown: Vec<usize> = (0..nf)
                    .filter(|&f| {
                        in_window[f] == 0
                            && !is_protected[f]
                            && pm.triangles[f]
                                .iter()
                                .any(|&v| marked.contains(&bits(pm.positions[v as usize])))
                    })
                    .collect();
                for f in grown {
                    in_window[f] = 2;
                    halo_count += 1;
                }
                drop(marked);
                work.release(charge);
            }
        }
    }

    // Repository state: profile, pinned bytes, engine.
    let root = crate::repository::root().map_err(|e| {
        environment("root", e.message, "Set THREEDP_ROOT to the checkout.")
    })?;
    let profile = load_profile(&root)?;
    if params.halo_rings > profile.limits.max_halo_rings {
        return Err(invalid(
            "halo_rings",
            format!("halo_rings must be at most {}", profile.limits.max_halo_rings),
        ));
    }
    let mut budget = params.budget.clone().unwrap_or(profile.budget.clone());
    validate_budget(&budget, &profile.limits)?;
    let helper_bytes = verified_bytes(&root, &HELPER)?;
    let script_bytes = verified_bytes(&root, &pin.file)?;
    let machine = MachineContext::from_process(&root);
    let blender = machine
        .resolve("engines", "blender", None, true)
        .map_err(|f| {
            let mut error = environment(&f.field, f.message, f.hint);
            error.code = f.code.into();
            error
        })?
        .ok_or_else(|| environment("engines.blender", "Blender is unresolved", "Declare [engines.blender] in the machine profile."))?;
    let remaining_s = context.remaining_ms / 1000;
    if remaining_s == 0 {
        return Err(budget_error("max_elapsed_ms"));
    }
    budget.runtime_s = budget.runtime_s.min(remaining_s);

    // Exchange vertices are exact-position classes of window corners. STL imports are
    // unwelded soups whose connectivity is exact position; GLB meshes share indices. Either
    // way one class is one exchange vertex, represented by the first parent index seen.
    let window_faces: Vec<u32> = (0..nf as u32).filter(|&f| in_window[f as usize] != 0).collect();
    let class_charge = (window_faces.len() as u64)
        .saturating_mul(3)
        .saturating_mul(HASH_ENTRY_BYTES + 28);
    work.admit(class_charge)?;
    work.step((window_faces.len() as u64).saturating_mul(3))?;
    let mut class_of: HashMap<[u64; 3], u32> = HashMap::new();
    let mut vertices: Vec<u32> = Vec::new();
    let mut local = work.vec::<u32>(nv)?;
    local.resize(nv, NONE);
    for &f in &window_faces {
        for &v in &pm.triangles[f as usize] {
            let next = vertices.len() as u32;
            let class = *class_of.entry(bits(pm.positions[v as usize])).or_insert_with(|| {
                vertices.push(v);
                next
            });
            local[v as usize] = class;
        }
    }
    let mut pinned = vec![false; vertices.len()];
    work.step((nf as u64).saturating_mul(3))?;
    for f in 0..nf {
        if in_window[f] != 1 || is_protected[f] {
            for &v in &pm.triangles[f] {
                if let Some(&class) = class_of.get(&bits(pm.positions[v as usize])) {
                    pinned[class as usize] = true;
                }
            }
        }
    }
    let pinned_count = pinned.iter().filter(|&&p| p).count() as u64;

    // Attempt directory.
    let attempts = context.document.join(ATTEMPTS_DIR);
    fs::create_dir_all(&attempts).map_err(|e| io_error("attempt", &attempts, e))?;
    let attempt_name = format!(
        "{}-{}-{}",
        context.request_id,
        context.operation_id,
        uuid::Uuid::new_v4().simple()
    );
    let directory = attempts.join(&attempt_name);
    fs::create_dir(&directory).map_err(|e| io_error("attempt", &directory, e))?;
    // The engine runs as a separate service with its own working directory: absolute paths.
    let directory = fs::canonicalize(&directory).map_err(|e| io_error("attempt", &directory, e))?;
    *attempt = Some(AttemptHandle {
        directory: directory.clone(),
    });
    let attempt_rel = format!("{ATTEMPTS_DIR}/{attempt_name}");
    for sub in ["scripts", "in"] {
        fs::create_dir(directory.join(sub)).map_err(|e| io_error("attempt", &directory, e))?;
    }
    let script_copy = directory.join("scripts").join(format!("{}.py", pin.file.name));
    write_new(&directory.join("scripts").join(format!("{}.py", HELPER.name)), &helper_bytes)?;
    write_new(&script_copy, &script_bytes)?;
    let exchange_bytes = (vertices.len() * 29 + window_faces.len() * 16) as u64;
    work.admit(exchange_bytes)?;
    let mut inputs = Vec::new();
    inputs.push(write_new(
        &directory.join("in/positions.f64"),
        &le_bytes_f64(
            vertices
                .iter()
                .flat_map(|&v| apply(&to_world, pm.positions[v as usize]).into_iter()),
            vertices.len() * 3,
        ),
    )?);
    inputs.push(write_new(
        &directory.join("in/triangles.u32"),
        &le_bytes_u32(
            window_faces
                .iter()
                .flat_map(|&f| pm.triangles[f as usize].map(|v| local[v as usize]).into_iter()),
            window_faces.len() * 3,
        ),
    )?);
    inputs.push(write_new(
        &directory.join("in/vertex_ids.u32"),
        &le_bytes_u32(vertices.iter().copied(), vertices.len()),
    )?);
    inputs.push(write_new(
        &directory.join("in/vertex_pinned.u8"),
        &pinned.iter().map(|&p| u8::from(p)).collect::<Vec<u8>>(),
    )?);
    inputs.push(write_new(
        &directory.join("in/face_ids.u32"),
        &le_bytes_u32(window_faces.iter().copied(), window_faces.len()),
    )?);
    inputs.push(write_new(
        &directory.join("in/face_role.u8"),
        &window_faces
            .iter()
            .map(|&f| in_window[f as usize])
            .collect::<Vec<u8>>(),
    )?);
    work.release(exchange_bytes);
    work.step((vertices.len() + window_faces.len()) as u64)?;
    let mut attachments = Map::new();
    for a in &params.attachments {
        work.admit(a.bytes.len() as u64)?;
        inputs.push(write_new(&directory.join("in").join(&a.name), &a.bytes)?);
        work.release(a.bytes.len() as u64);
        attachments.insert(a.name.clone(), json!(format!("in/{}", a.name)));
    }
    let request = json!({
        "schema":REQUEST_SCHEMA,"mode":params.mode.name(),"script":pin.file.name,
        "args":params.args,"units":"mm","frame":if to_world == IDENTITY {"mesh_local"} else {"world"},
        "input":{"vertex_count":vertices.len(),"face_count":window_faces.len(),
            "positions":"in/positions.f64","triangles":"in/triangles.u32","vertex_ids":"in/vertex_ids.u32",
            "vertex_pinned":"in/vertex_pinned.u8","face_ids":"in/face_ids.u32","face_role":"in/face_role.u8"},
        "attachments":attachments,
        "output_dir":"out"
    });
    let request_bytes =
        serde_json::to_vec_pretty(&request).map_err(|e| invalid("request", e.to_string()))?;
    let request_record = write_new(&directory.join("request.json"), &request_bytes)?;
    inputs.push(request_record.clone());
    let exchange = ExchangeCounts {
        selected_faces: selected_count,
        halo_faces: halo_count,
        window_faces: window_faces.len() as u64,
        vertices: vertices.len() as u64,
        pinned_vertices: pinned_count,
        ..ExchangeCounts::default()
    };
    let script_identity = ScriptIdentity {
        name: pin.file.name.into(),
        path: format!("{SCRIPT_DIR}/{}.py", pin.file.name),
        sha256: pin.file.sha256.into(),
        test_only: pin.test_only,
    };
    let helper_identity = ScriptIdentity {
        name: HELPER.name.into(),
        path: format!("{SCRIPT_DIR}/{}.py", HELPER.name),
        sha256: HELPER.sha256.into(),
        test_only: false,
    };
    let mut record = json!({
        "schema":ATTEMPT_SCHEMA,"status":"started","backend":{"kind":BACKEND_KIND,"native":false,"executable":blender},
        "document_request_id":context.request_id,"operation_id":context.operation_id,
        "script":script_identity,"helper":helper_identity,"mode":params.mode.name(),"args":params.args,
        "budget":budget,"request_sha256":request_record.sha256,"inputs":inputs,"exchange":exchange,
        "object":object_index,"mesh":mesh_index,
    });

    // Engine: version once, then the script.
    let probe_budget = AdapterBudget {
        memory_mib: profile.limits.probe_memory_mib,
        runtime_s: profile.limits.probe_runtime_s.min(budget.runtime_s.max(1)),
        tasks: budget.tasks.max(8),
        threads: 1,
    };
    let version_run = run_bounded(
        &[blender.display().to_string(), "--version".into()],
        &directory,
        "blender-version",
        &probe_budget,
        profile.limits.kill_grace_s,
    )?;
    if !version_run.succeeded() {
        return Err(engine_failure(
            &directory,
            &mut record,
            &version_run,
            profile.limits.stderr_tail_bytes,
            "--version probe",
        ));
    }
    let version = tail(&directory.join(&version_run.stdout), 4096)
        .lines()
        .find(|l| l.starts_with("Blender "))
        .map(str::to_string)
        .ok_or_else(|| {
            fail(
                "blender_adapter_engine_failed",
                "blender",
                format!("Blender --version printed no version line; attempt {}", directory.display()),
                4,
            )
        })?;
    record["backend"]["blender_version"] = json!(version);
    let argv = vec![
        blender.display().to_string(),
        "--factory-startup".into(),
        "-b".into(),
        "-t".into(),
        budget.threads.to_string(),
        "--python-exit-code".into(),
        "1".into(),
        "--python".into(),
        script_copy.display().to_string(),
        "--".into(),
        directory.join("request.json").display().to_string(),
    ];
    let run = run_bounded(&argv, &directory, "blender", &budget, profile.limits.kill_grace_s)?;
    let engine = json!({"wall_ms":run.wall_ms,"peak_memory_bytes":run.peak_memory_bytes,"exit_code":run.exit_code,
        "result":run.result,"unit":run.unit,"argv":run.argv,"limits":run.limits,"stdout":run.stdout,"stderr":run.stderr,
        "version_probe_wall_ms":version_run.wall_ms});
    record["engine"] = engine.clone();
    if !run.succeeded() {
        return Err(engine_failure(
            &directory,
            &mut record,
            &run,
            profile.limits.stderr_tail_bytes,
            &format!("script {}", pin.file.name),
        ));
    }
    let output = match read_output(&directory, &profile.limits, work) {
        Ok(mut output) => {
            if to_world != IDENTITY {
                to_local(&mut output, &to_world, pm, &vertices, work)?;
            }
            output
        }
        Err(error) => {
            record["status"] = json!("output_invalid");
            record["failure"] = json!({"code":error.code,"message":error.message});
            let _ = write_json_new(&directory.join("attempt.json"), &record);
            return Err(error);
        }
    };
    record["outputs"] = json!(output.records);
    record["script_report"] = output.report.clone();
    record["script_exchange"] = output.exchange.clone();

    // Window edges that an outside face also uses (class pairs). Only these must survive when
    // the patch may close open edges inside the window.
    let seam = if params.patch.as_ref().is_some_and(|p| p.close_open_edges) {
        work.step((nf as u64).saturating_mul(3))?;
        let mut seam: HashSet<(u32, u32)> = HashSet::new();
        for f in 0..nf {
            if in_window[f] != 0 {
                continue;
            }
            let row = pm.triangles[f];
            for k in 0..3 {
                let a = class_of.get(&bits(pm.positions[row[k] as usize]));
                let b = class_of.get(&bits(pm.positions[row[(k + 1) % 3] as usize]));
                if let (Some(&a), Some(&b)) = (a, b) {
                    seam.insert((a.min(b), a.max(b)));
                }
            }
        }
        work.admit((seam.len() as u64).saturating_mul(HASH_ENTRY_BYTES))?;
        Some(seam)
    } else {
        None
    };
    // Native mapping and stitch.
    let stitched = stitch(
        StitchInput {
            parent_mesh: pm,
            in_window: &in_window,
            is_protected: &is_protected,
            local: &local,
            class_of: &class_of,
            class_rep: &vertices,
            class_pinned: &pinned,
            window_faces: &window_faces,
            mode: params.mode,
            snap_tolerance_mm: params.snap_tolerance_mm.map(|t| t / scale),
            seam: seam.as_ref(),
        },
        &output,
        work,
    );
    let (local_output, mut mapping) = match stitched {
        Ok(result) => result,
        Err(error) => {
            record["status"] = json!("refused");
            record["failure"] = json!({"code":error.code,"message":error.message,"stage":"native_stitch"});
            let _ = write_json_new(&directory.join("attempt.json"), &record);
            return Err(error);
        }
    };
    mapping.protected_faces_retained = protected_on_object;
    // Distances above were measured in mesh-local units.
    mapping.max_vertex_displacement_mm *= scale;
    mapping.max_snap_mm *= scale;
    let patch_report = match &params.patch {
        None => None,
        Some(requirement) => {
            match patch_verify::verify(pm, &in_window, &local_output, requirement, scale, work)? {
                Ok(report) => Some(json!(report)),
                Err(refusal) => {
                    if let Some(report) = &refusal.report {
                        record["patch"] = json!(report);
                    }
                    record["status"] = json!("refused");
                    record["failure"] = json!({"code":refusal.code,"message":refusal.message,"stage":"native_patch_gates"});
                    let _ = write_json_new(&directory.join("attempt.json"), &record);
                    return Err(gate(refusal.code, refusal.message));
                }
            }
        }
    };
    if let Some(report) = &patch_report {
        record["patch"] = report.clone();
    }
    let generated_expected = mapping.changed_faces + mapping.generated_faces;
    let place = placement(parent, object_index, mesh_index, work)?;
    let installed = install_local(
        BLENDER,
        parent,
        protected,
        object_index,
        mesh_index,
        place,
        parent_bytes,
        local_output,
        |counts: &Counts, class: &[u8], work: &mut Work| {
            if counts.generated != generated_expected || counts.split_parents != 0 {
                return Err(refused_by(
                    BLENDER,
                    "blender.faces",
                    "Installed relations disagree with the adapter mapping",
                ));
            }
            for (f, &state) in class.iter().enumerate() {
                if f % 4096 == 0 {
                    work.step(4096)?;
                }
                if in_window[f] == 0 && state != 1 {
                    return Err(refused_by(
                        BLENDER,
                        "blender.faces",
                        format!("Face {f} outside the window is not an exact unchanged relation"),
                    ));
                }
            }
            Ok(())
        },
        work,
    );
    let installed = match installed {
        Ok(installed) => installed,
        Err(error) => {
            record["status"] = json!("refused");
            record["failure"] = json!({"code":error.code,"message":error.message,"stage":"native_install"});
            let _ = write_json_new(&directory.join("attempt.json"), &record);
            return Err(error);
        }
    };
    let mut exchange = exchange;
    exchange.output_vertices = output.positions.len() as u64;
    exchange.output_faces = output.triangles.len() as u64;
    mapping.exact_fraction_of_parent_faces = if nf == 0 {
        0.0
    } else {
        (mapping.retained_faces + mapping.unchanged_outside_faces) as f64 / nf as f64
    };
    record["status"] = json!("awaiting_native_verification");
    record["mapping"] = json!(mapping);
    record["exchange"] = json!(exchange);
    let record_sha256 = write_json_new(&directory.join("attempt.json"), &record)?;
    let report = AdapterReport {
        schema: EFFECT_SCHEMA,
        backend: Backend {
            kind: BACKEND_KIND,
            native: false,
            executable: blender.display().to_string(),
            blender_version: version,
        },
        script: script_identity,
        helper: helper_identity,
        mode: params.mode.name(),
        args: Value::Object(params.args.clone()),
        budget,
        request_sha256: request_record.sha256,
        attempt: attempt_rel,
        attempt_record_sha256: record_sha256,
        inputs,
        outputs: output.records,
        engine,
        exchange,
        mapping,
        script_report: output.report,
        thickness: None,
        patch: patch_report,
        native_verification: "FM04 all-eight world checks with all_objects intersections are required by the transaction on the installed result before publication",
    };
    Ok(BlenderCandidate {
        asset: installed.asset,
        mapping: installed.mapping,
        faces: installed.faces,
        split_corners: installed.split_corners,
        summary: installed.summary,
        report,
    })
}

// ------------------------------------------------------------------ transforms

pub(crate) fn apply(m: &super::super::mesh::Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

/// The uniform scale of a similarity transform (s * rotation + translation, s > 0), else None.
pub(crate) fn similarity_scale(m: &super::super::mesh::Matrix4) -> Option<f64> {
    if m[3] != [0.0, 0.0, 0.0, 1.0] || m.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    let col = |j: usize| [m[0][j], m[1][j], m[2][j]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let s2 = dot(col(0), col(0));
    if !(s2 > 0.0) {
        return None;
    }
    for i in 0..3 {
        for j in 0..3 {
            let expect = if i == j { s2 } else { 0.0 };
            if (dot(col(i), col(j)) - expect).abs() > 1e-9 * s2 {
                return None;
            }
        }
    }
    let c = [col(0), col(1), col(2)];
    let det = c[0][0] * (c[1][1] * c[2][2] - c[1][2] * c[2][1])
        - c[1][0] * (c[0][1] * c[2][2] - c[0][2] * c[2][1])
        + c[2][0] * (c[0][1] * c[1][2] - c[0][2] * c[1][1]);
    (det > 0.0).then(|| s2.sqrt())
}

/// Map a world-millimetre result back to mesh-local coordinates: a position bit-equal to a sent
/// one becomes that vertex's exact local position; anything else is inverted (R^T (w - t) / s).
fn to_local(
    output: &mut Output,
    m: &super::super::mesh::Matrix4,
    pm: &Mesh,
    vertices: &[u32],
    work: &mut Work,
) -> ModelResult<()> {
    work.admit((vertices.len() as u64).saturating_mul(HASH_ENTRY_BYTES + 24))?;
    work.step((vertices.len() + output.positions.len()) as u64)?;
    let sent: HashMap<[u64; 3], [f64; 3]> = vertices
        .iter()
        .map(|&v| {
            let local = pm.positions[v as usize];
            (bits(apply(m, local)), local)
        })
        .collect();
    let s2 = m[0][0] * m[0][0] + m[1][0] * m[1][0] + m[2][0] * m[2][0];
    for p in output.positions.iter_mut() {
        if let Some(&local) = sent.get(&bits(*p)) {
            *p = local;
        } else {
            let d = [p[0] - m[0][3], p[1] - m[1][3], p[2] - m[2][3]];
            *p = std::array::from_fn(|j| (m[0][j] * d[0] + m[1][j] * d[1] + m[2][j] * d[2]) / s2);
        }
    }
    work.release((vertices.len() as u64).saturating_mul(HASH_ENTRY_BYTES + 24));
    Ok(())
}

// ------------------------------------------------------------------ native stitch

struct StitchInput<'a> {
    parent_mesh: &'a Mesh,
    in_window: &'a [u8],
    is_protected: &'a [bool],
    /// Parent vertex index -> exchange class, for every corner of a window face.
    local: &'a [u32],
    class_of: &'a HashMap<[u64; 3], u32>,
    /// Exchange class -> representative parent vertex index (its exchange vertex ID).
    class_rep: &'a [u32],
    class_pinned: &'a [bool],
    window_faces: &'a [u32],
    mode: AdapterMode,
    snap_tolerance_mm: Option<f64>,
    /// Present when the patch may close open window edges: the window edges an outside face
    /// uses, which must still be reproduced.
    seam: Option<&'a HashSet<(u32, u32)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VertexState {
    Unassigned,
    /// At its class's exact parent position (or snapped onto it): uses the class representative.
    Exact(u32),
    /// Moved; reuses the class representative's slot.
    Moved(u32),
    Appended,
}

fn gate(code: &str, message: impl Into<String>) -> ModelError {
    fail(code, "blender.result", message, 1)
}

/// Directed boundary edges of a triangle list over vertex identities: edges whose undirected
/// pair occurs once.
fn boundary_edges(rows: &[[u32; 3]], work: &mut Work) -> ModelResult<Vec<(u32, u32)>> {
    let charge = (rows.len() as u64)
        .saturating_mul(3)
        .saturating_mul(HASH_ENTRY_BYTES);
    work.admit(charge)?;
    work.step((rows.len() as u64).saturating_mul(6))?;
    let mut counts: HashMap<(u32, u32), u32> = HashMap::new();
    for row in rows {
        for k in 0..3 {
            let (a, b) = (row[k], row[(k + 1) % 3]);
            *counts.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
    }
    let mut out = Vec::new();
    for row in rows {
        for k in 0..3 {
            let (a, b) = (row[k], row[(k + 1) % 3]);
            if counts[&(a.min(b), a.max(b))] == 1 {
                out.push((a, b));
            }
        }
    }
    drop(counts);
    work.release(charge);
    out.sort_unstable();
    Ok(out)
}

#[derive(Clone, Copy)]
enum Class {
    Retained,
    Changed(u32),
    Generated,
}

fn stitch(
    input: StitchInput<'_>,
    output: &Output,
    work: &mut Work,
) -> ModelResult<(LocalOutput, MappingReport)> {
    let pm = input.parent_mesh;
    let (nv, nf) = (pm.positions.len(), pm.triangles.len());
    let classes_n = input.class_rep.len();
    let on = output.positions.len();
    let mut report = MappingReport::default();
    if output.triangles.is_empty() && !input.window_faces.is_empty() {
        return Err(gate(
            "blender_adapter_result_empty",
            "The script returned no faces for a nonempty window",
        ));
    }
    work.admit((on * (size_of::<VertexState>() + 4) + classes_n * 2) as u64)?;
    let mut state = vec![VertexState::Unassigned; on];
    let mut claimed = vec![false; classes_n];
    let mut reused = vec![false; classes_n];
    // The class an output vertex names through its parent vertex ID.
    let class_by_id = |o: u32| -> Option<u32> {
        input
            .local
            .get(o as usize)
            .copied()
            .filter(|&c| c != NONE)
    };
    let class_position = |c: u32| pm.positions[input.class_rep[c as usize] as usize];

    // Pass 1: vertices at their class's exact position, and pinned vertices.
    let mut pinned_moved = 0u64;
    let mut pinned_worst = (0u32, 0.0f64);
    work.step(on as u64)?;
    for r in 0..on {
        let Some(c) = class_by_id(output.vertex_ids[r]) else {
            continue;
        };
        let parent = class_position(c);
        if bits(output.positions[r]) == bits(parent) {
            state[r] = VertexState::Exact(c);
            claimed[c as usize] = true;
        } else if input.class_pinned[c as usize] {
            let deviation = distance(output.positions[r], parent);
            if input.snap_tolerance_mm.is_some_and(|t| deviation <= t) {
                state[r] = VertexState::Exact(c);
                claimed[c as usize] = true;
                report.snapped_vertices += 1;
                report.max_snap_mm = report.max_snap_mm.max(deviation);
            } else {
                pinned_moved += 1;
                if deviation > pinned_worst.1 {
                    pinned_worst = (input.class_rep[c as usize], deviation);
                }
            }
        }
    }
    if pinned_moved > 0 {
        return Err(gate(
            "blender_adapter_pinned_moved",
            format!(
                "{pinned_moved} pinned vertices (window boundary, halo or protected) came back moved; worst is parent vertex {} by {:.6e} mm{}",
                pinned_worst.0,
                pinned_worst.1,
                match input.snap_tolerance_mm {
                    Some(t) => format!(", beyond the declared snap tolerance {t} mm"),
                    None => ", and no snap tolerance was declared".into(),
                }
            ),
        ));
    }
    // Pass 2: vertices without a usable parent ID, matched by exact position.
    for r in 0..on {
        if state[r] == VertexState::Unassigned
            && class_by_id(output.vertex_ids[r]).is_none()
            && let Some(&c) = input.class_of.get(&bits(output.positions[r]))
        {
            state[r] = VertexState::Exact(c);
            claimed[c as usize] = true;
            report.position_fallback_vertices += 1;
        }
    }
    // Pass 3: moved vertices reuse their unclaimed, unpinned class slot; others are appended.
    let mut appended: Vec<[f64; 3]> = Vec::new();
    let mut appended_index = vec![NONE; on];
    for r in 0..on {
        if state[r] != VertexState::Unassigned {
            continue;
        }
        let class = class_by_id(output.vertex_ids[r]);
        if let Some(c) = class {
            let d = distance(output.positions[r], class_position(c));
            report.max_vertex_displacement_mm = report.max_vertex_displacement_mm.max(d);
        }
        match class {
            Some(c)
                if !input.class_pinned[c as usize]
                    && !claimed[c as usize]
                    && !reused[c as usize] =>
            {
                state[r] = VertexState::Moved(c);
                reused[c as usize] = true;
                report.moved_vertices += 1;
            }
            _ => {
                state[r] = VertexState::Appended;
                appended_index[r] = (nv + appended.len()) as u32;
                appended.push(output.positions[r]);
                report.appended_vertices += 1;
            }
        }
    }
    report.exact_vertices = state
        .iter()
        .filter(|s| matches!(s, VertexState::Exact(_)))
        .count() as u64;
    if nv + appended.len() >= NONE as usize {
        return Err(budget_error("max_vertices"));
    }
    // Output-mesh vertex index and boundary identity of each output vertex.
    let final_index = |r: usize| -> u32 {
        match state[r] {
            VertexState::Exact(c) | VertexState::Moved(c) => input.class_rep[c as usize],
            VertexState::Appended => appended_index[r],
            VertexState::Unassigned => unreachable!("every output vertex was assigned"),
        }
    };
    let identity = |r: usize| -> u32 {
        match state[r] {
            VertexState::Exact(c) => c,
            _ => (classes_n + r) as u32,
        }
    };

    // Faces: retained when their corner positions are bit-equal to a window face in the same
    // cyclic order; otherwise changed (parent face ID kept) or generated.
    let wf = input.window_faces.len() as u64;
    let charge = wf.saturating_mul(HASH_ENTRY_BYTES + 72) + nf as u64;
    work.admit(charge)?;
    work.step(wf)?;
    let corner_bits = |row: [u32; 3]| row.map(|v| bits(pm.positions[v as usize]));
    let mut by_corners: HashMap<[[u64; 3]; 3], u32> = HashMap::with_capacity(input.window_faces.len());
    for &f in input.window_faces {
        let mut key = corner_bits(pm.triangles[f as usize]);
        key.sort_unstable();
        by_corners.entry(key).or_insert(f);
    }
    let mut taken = vec![false; nf];
    let mut classes = Vec::with_capacity(output.triangles.len());
    work.step(output.triangles.len() as u64)?;
    for (o, tri) in output.triangles.iter().enumerate() {
        let exact = tri
            .iter()
            .all(|&r| matches!(state[r as usize], VertexState::Exact(_)));
        let hit = if exact {
            let corners = tri.map(|r| bits(output.positions[r as usize]));
            let mut key = corners;
            key.sort_unstable();
            by_corners.get(&key).copied().filter(|&f| {
                let parent = corner_bits(pm.triangles[f as usize]);
                !taken[f as usize] && (0..3).any(|s| (0..3).all(|k| parent[(k + s) % 3] == corners[k]))
            })
        } else {
            None
        };
        classes.push(match hit {
            Some(f) => {
                taken[f as usize] = true;
                Class::Retained
            }
            None => {
                let origin = output.face_ids[o];
                if (origin as usize) < nf && input.in_window[origin as usize] != 0 {
                    Class::Changed(origin)
                } else {
                    Class::Generated
                }
            }
        });
    }
    drop(by_corners);
    work.release(wf.saturating_mul(HASH_ENTRY_BYTES + 72));
    for &f in input.window_faces {
        let f = f as usize;
        if taken[f] {
            report.retained_faces += 1;
            continue;
        }
        report.removed_parent_faces += 1;
        if input.in_window[f] == 2 {
            return Err(gate(
                "blender_adapter_halo_changed",
                format!("Halo face {f} is context only and came back changed or missing"),
            ));
        }
        if input.is_protected[f] {
            return Err(gate(
                "blender_adapter_protected_changed",
                format!("Protected face {f} has no exact counterpart in the adapter result"),
            ));
        }
    }
    for class in &classes {
        match class {
            Class::Retained => {}
            Class::Changed(_) => report.changed_faces += 1,
            Class::Generated => report.generated_faces += 1,
        }
    }
    if input.mode == AdapterMode::Window {
        let parent_rows: Vec<[u32; 3]> = input
            .window_faces
            .iter()
            .map(|&f| pm.triangles[f as usize].map(|v| input.local[v as usize]))
            .collect();
        let output_rows: Vec<[u32; 3]> = output
            .triangles
            .iter()
            .map(|t| t.map(|r| identity(r as usize)))
            .collect();
        let mut parent_boundary = boundary_edges(&parent_rows, work)?;
        let output_boundary = boundary_edges(&output_rows, work)?;
        if let Some(seam) = input.seam {
            // Open window edges nobody outside uses may close; any edge the result leaves open
            // must still be one of the parent's window boundary edges.
            let closed_ok = output_boundary
                .iter()
                .all(|e| parent_boundary.binary_search(e).is_ok());
            if closed_ok {
                let before = parent_boundary.len();
                parent_boundary.retain(|&(a, b)| {
                    seam.contains(&(a.min(b), a.max(b))) || output_boundary.binary_search(&(a, b)).is_ok()
                });
                report.open_edges_closed = (before - parent_boundary.len()) as u64;
            }
        }
        if parent_boundary != output_boundary {
            let missing = parent_boundary
                .iter()
                .filter(|e| output_boundary.binary_search(e).is_err())
                .count();
            let extra = output_boundary
                .iter()
                .filter(|e| parent_boundary.binary_search(e).is_err())
                .count();
            return Err(gate(
                "blender_adapter_boundary_mismatch",
                format!(
                    "The result's open edges differ from the window boundary: {missing} of {} boundary edges missing, {extra} unexpected open edges",
                    parent_boundary.len()
                ),
            ));
        }
        report.boundary_edges = parent_boundary.len() as u64;
    }

    // Assemble: parent rows first (outside and retained, byte-exact), then the patch.
    let window_material = {
        let mut materials = input
            .window_faces
            .iter()
            .map(|&f| pm.face_materials[f as usize]);
        let first = materials.next().flatten();
        materials.all(|m| m == first).then_some(first)
    };
    let total_positions = nv + appended.len();
    work.admit((total_positions * 24) as u64)?;
    let mut positions = Vec::new();
    positions
        .try_reserve_exact(total_positions)
        .map_err(|_| budget_error("allocation"))?;
    positions.extend_from_slice(&pm.positions);
    for r in 0..on {
        if let VertexState::Moved(c) = state[r] {
            positions[input.class_rep[c as usize] as usize] = output.positions[r];
        }
    }
    positions.extend_from_slice(&appended);
    let kept = (0..nf)
        .filter(|&f| input.in_window[f] == 0 || taken[f])
        .count();
    let patch = classes
        .iter()
        .filter(|c| !matches!(c, Class::Retained))
        .count();
    let total = kept + patch;
    work.admit((total * (12 + 8 + 8 + 72 + 48 + 96)) as u64)?;
    let mut triangles = Vec::with_capacity(total);
    let mut materials = Vec::with_capacity(total);
    let mut faces = Vec::with_capacity(total);
    let mut normals = pm
        .corner_normals
        .as_ref()
        .map(|_| Vec::with_capacity(total * 3));
    let mut uvs = pm.corner_uv0.as_ref().map(|_| Vec::with_capacity(total * 3));
    let mut colours = pm
        .corner_colours
        .as_ref()
        .map(|_| Vec::with_capacity(total * 3));
    let has_attributes = normals.is_some() || uvs.is_some() || colours.is_some();
    work.step(total as u64)?;
    for f in 0..nf {
        if input.in_window[f] != 0 && !taken[f] {
            continue;
        }
        if input.in_window[f] == 0 {
            report.unchanged_outside_faces += 1;
        }
        triangles.push(pm.triangles[f]);
        materials.push(pm.face_materials[f]);
        faces.push(FaceOrigin::Unchanged { parent: f as u32 });
        for k in 0..3 {
            if let (Some(out), Some(src)) = (normals.as_mut(), &pm.corner_normals) {
                out.push(src[f * 3 + k]);
            }
            if let (Some(out), Some(src)) = (uvs.as_mut(), &pm.corner_uv0) {
                out.push(src[f * 3 + k]);
            }
            if let (Some(out), Some(src)) = (colours.as_mut(), &pm.corner_colours) {
                out.push(src[f * 3 + k]);
            }
        }
    }
    for (o, class) in classes.iter().enumerate() {
        let origin = match class {
            Class::Retained => continue,
            Class::Changed(f) => Some(*f as usize),
            Class::Generated => None,
        };
        let tri = output.triangles[o];
        let row = tri.map(|r| final_index(r as usize));
        triangles.push(row);
        faces.push(FaceOrigin::Generated {
            role: GeneratedRole::Adapter,
            loop_index: 0,
        });
        materials.push(match origin {
            Some(f) => pm.face_materials[f],
            None => window_material.ok_or_else(|| {
                gate(
                    "blender_adapter_attribute_unresolved",
                    format!("Generated face {o} has no parent face and the window mixes materials"),
                )
            })?,
        });
        let [a, b, c] = row.map(|v| positions[v as usize]);
        let flat = {
            let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let w = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let x = [
                u[1] * w[2] - u[2] * w[1],
                u[2] * w[0] - u[0] * w[2],
                u[0] * w[1] - u[1] * w[0],
            ];
            let l = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt();
            if l > 0.0 {
                [x[0] / l, x[1] / l, x[2] / l]
            } else {
                [0.0, 0.0, 0.0]
            }
        };
        for (k, &r) in tri.iter().enumerate() {
            let r = r as usize;
            // The parent corner of the origin face in this output vertex's position class.
            let corner = origin.and_then(|f| {
                let class = class_by_id(output.vertex_ids[r])?;
                (0..3)
                    .find(|&j| input.local[pm.triangles[f][j] as usize] == class)
                    .map(|j| f * 3 + j)
            });
            match corner {
                Some(source) => {
                    if has_attributes {
                        report.corner_attributes_carried += 1;
                    }
                    if let (Some(out), Some(src)) = (normals.as_mut(), &pm.corner_normals) {
                        out.push(src[source]);
                        if !matches!(state[r], VertexState::Exact(_)) {
                            report.stale_authored_normals += 1;
                        }
                    }
                    if let (Some(out), Some(src)) = (uvs.as_mut(), &pm.corner_uv0) {
                        out.push(src[source]);
                    }
                    if let (Some(out), Some(src)) = (colours.as_mut(), &pm.corner_colours) {
                        out.push(src[source]);
                    }
                }
                None => {
                    if colours.is_some() {
                        return Err(gate(
                            "blender_adapter_attribute_unresolved",
                            format!("Generated face {o} corner {k} has no parent corner colour"),
                        ));
                    }
                    if has_attributes {
                        report.corner_attributes_defaulted += 1;
                    }
                    if let Some(out) = normals.as_mut() {
                        out.push(flat);
                    }
                    if let Some(out) = uvs.as_mut() {
                        out.push([0.0, 0.0]);
                    }
                }
            }
        }
    }
    let mut referenced = vec![false; positions.len()];
    for row in &triangles {
        for &v in row {
            referenced[v as usize] = true;
        }
    }
    report.unreferenced_parent_vertices = input
        .window_faces
        .iter()
        .flat_map(|&f| pm.triangles[f as usize])
        .filter(|&v| !referenced[v as usize])
        .collect::<HashSet<u32>>()
        .len() as u64;
    Ok((
        LocalOutput {
            mesh: Mesh {
                id: pm.id.clone(),
                positions,
                triangles,
                corner_normals: normals,
                corner_uv0: uvs,
                corner_colours: colours,
                face_materials: materials,
            },
            faces,
            split_corners: Vec::new(),
        },
        report,
    ))
}

// ------------------------------------------------------------------ FM09 on changed faces

/// Screen thickness on the adapter's changed/generated faces of the installed candidate.
/// Refuses when any consistent sample is below the minimum, or when no sample is consistent.
pub fn verify_thickness(
    candidate: &mut BlenderCandidate,
    requirement: &ThicknessRequirement,
    remaining_ms: u64,
) -> ModelResult<()> {
    let object = candidate.summary.selected_object;
    let mesh = candidate.summary.current_mesh;
    let changed: Vec<usize> = candidate
        .faces
        .iter()
        .enumerate()
        .filter(|(_, o)| matches!(o, FaceOrigin::Generated { .. }))
        .map(|(i, _)| i)
        .collect();
    if changed.is_empty() {
        candidate.report.thickness = Some(json!({"status":"no_changed_faces"}));
        return Ok(());
    }
    let step = changed.len().div_ceil(requirement.max_samples);
    let samples: Vec<SampleHandle> = changed
        .iter()
        .step_by(step.max(1))
        .take(requirement.max_samples)
        .map(|&face| SampleHandle {
            face: FaceRef { object, mesh, face },
            barycentric: None,
        })
        .collect();
    let selection = FaceSet::from_faces(&candidate.asset, samples.iter().map(|s| s.face))?;
    let mut spatial = SpatialLimits::default();
    spatial.max_elapsed_ms = spatial.max_elapsed_ms.min(remaining_ms.max(1));
    let index = SpatialIndex::build(&candidate.asset, &spatial)?;
    let mut limits = MeasureLimits::default();
    limits.max_elapsed_ms = limits.max_elapsed_ms.min(remaining_ms.max(1));
    limits.max_samples = requirement.max_samples;
    let mut work = measure::Work::new(&limits)?;
    let options = ThicknessOptions {
        mode: ScreenMode::Thickness,
        max_distance_mm: requirement.max_distance_mm,
        agreement_tolerance_mm: requirement.agreement_tolerance_mm,
        min_thickness_mm: Some(requirement.min_thickness_mm),
        min_clearance_mm: None,
        samples: Some(samples),
        connectivity: super::super::select::Connectivity::ExactPosition,
        numeric_tolerance_mm: None,
        max_hits_per_ray: 64,
        max_section_checks: 4,
        max_component_queries: 8,
    };
    let report = screen_thickness(&candidate.asset, &index, &selection, &options, &mut work)?;
    let summary = report.thickness.clone().unwrap_or_default();
    let value = json!({"method":report.method,"samples_measured":report.samples_measured,
        "consistent":summary.consistent,"sampled_min_consistent_mm":summary.sampled_min_consistent_mm,
        "below_threshold":summary.below_threshold.len(),"possibly_below_threshold":summary.possibly_below_threshold.len(),
        "threshold_mm":requirement.min_thickness_mm,"changed_faces":changed.len(),
        "scope":"Sampled FM09 screen on changed faces; not a certified wall minimum."});
    candidate.report.thickness = Some(value.clone());
    if !summary.below_threshold.is_empty() {
        return Err(gate(
            "blender_adapter_thickness_below",
            format!(
                "{} consistent samples on changed faces are thinner than {} mm: {value}",
                summary.below_threshold.len(),
                requirement.min_thickness_mm
            ),
        ));
    }
    if summary.consistent == 0 {
        return Err(gate(
            "blender_adapter_thickness_unverified",
            format!("No thickness sample on the changed faces was consistent; an unverified screen never counts as clear: {value}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pin_matches_the_committed_script_bytes() {
        let root = crate::repository::root().expect("repository root");
        for pin in std::iter::once(&HELPER).chain(SCRIPTS.iter().map(|s| &s.file)) {
            let bytes = fs::read(script_path(&root, pin.name)).unwrap();
            assert_eq!(sha256_hex(&bytes), pin.sha256, "{} is not pinned", pin.name);
        }
    }

    #[test]
    fn sizes_parse_like_systemd_prints_them() {
        assert_eq!(parse_size("32M"), Some(32 * 1024 * 1024));
        assert_eq!(parse_size("2.5M"), Some(2_621_440));
        assert_eq!(parse_size("900B"), Some(900));
        assert_eq!(parse_size("1.5G"), Some(1_610_612_736));
        assert_eq!(parse_size("n/a"), None);
    }

    #[test]
    fn boundary_of_two_triangles_is_their_outer_loop() {
        let limits = super::super::super::operations::EditLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let edges = boundary_edges(&[[0, 1, 2], [0, 2, 3]], &mut work).unwrap();
        assert_eq!(edges, vec![(0, 1), (1, 2), (2, 3), (3, 0)]);
    }
}
