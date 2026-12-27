//! Bounded process companion for FM07's one explicit constructive Boolean.
//! No in-process Boolean fallback is permitted: native backend allocation is
//! enclosed by the child's OS limits, while the parent retains exact bindings.
use crate::modeller::document::{BufferKind, BufferRef, ComponentType, MeshRecord, NO_MATERIAL};
use crate::modeller::mesh::{Mesh, ModelError, ModelResult};
use crate::modeller::operations::construct_kernel::{
    ConstructOp, ConstructOutput, KernelLimits, construct_mesh,
};
use crate::modeller::operations::{
    ConstructReport, FaceOrigin, GeneratedFaceSource, SplitCornerTrace,
};
use crate::modeller::operations::{EditLimits, PrimitiveParams, Work};
use crate::modeller::store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_CHILD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DEFAULT_WIRE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CONTROL_BYTES: u64 = 128 * 1024 * 1024;
const MIN_CHILD_BYTES: u64 = 64 * 1024 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;
const STDERR_BYTES: usize = 64 * 1024;
const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;
const SCHEMA: &str = "3dp/1";
const COMMAND: &str = "fmodeller-worker";

fn failure(code: &str, field: &str, message: impl Into<String>, exit_code: i32) -> ModelError {
    let mut error = ModelError::new(code, message, exit_code);
    error.field = Some(field.into());
    error.hint = "The constructive candidate was not published. Inspect the retained bounded worker files and correct the located input or budget.".into();
    error
}

#[derive(Clone, Copy)]
struct Caps {
    child_bytes: u64,
    wire_bytes: u64,
}

impl Caps {
    fn parent() -> ModelResult<Self> {
        // Explicit lower ceilings are for installation and controlled tests;
        // the environment cannot raise the declared defaults.
        fn lower(name: &str, default: u64) -> ModelResult<u64> {
            match std::env::var(name) {
                Ok(s) => s
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| n > 0 && n <= default)
                    .ok_or_else(|| {
                        failure(
                            "edit_worker_invalid_budget",
                            name,
                            "Override must be positive and no greater than the worker default",
                            2,
                        )
                    }),
                Err(std::env::VarError::NotPresent) => Ok(default),
                Err(_) => Err(failure(
                    "edit_worker_invalid_budget",
                    name,
                    "Override is not valid UTF-8",
                    2,
                )),
            }
        }
        let child_bytes = lower("FMODELLER_WORKER_CHILD_BYTES", DEFAULT_CHILD_BYTES)?;
        let wire_bytes = lower("FMODELLER_WORKER_WIRE_BYTES", DEFAULT_WIRE_BYTES)?;
        if child_bytes < MIN_CHILD_BYTES || wire_bytes < 1024 {
            return Err(failure(
                "edit_worker_invalid_budget",
                "worker_caps",
                "Child needs at least 64 MiB; wire needs at least 1024 bytes",
                2,
            ));
        }
        Ok(Self {
            child_bytes,
            wire_bytes,
        })
    }
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct BorrowedRequest<'a> {
    source: &'a Mesh,
    primitive: &'a PrimitiveParams,
    material_count: usize,
    op: ConstructOp,
    kernel_limits: &'a KernelLimits,
    child_limits: ChildLimits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedRequest {
    source: Mesh,
    primitive: PrimitiveParams,
    material_count: usize,
    op: ConstructOp,
    kernel_limits: KernelLimits,
    child_limits: ChildLimits,
}

/// Small JSON control/provenance; numeric mesh arrays are native typed blobs.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferOutput {
    mesh: MeshRecord,
    faces: Vec<FaceOrigin>,
    split_corners: Vec<SplitCornerTrace>,
    generated_face_sources: Vec<GeneratedFaceSource>,
    report: ConstructReport,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildLimits {
    max_bytes: u64,
    max_work_steps: u64,
    max_elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireError {
    code: String,
    message: String,
    exit_code: i32,
    field: Option<String>,
    hint: String,
}

impl From<ModelError> for WireError {
    fn from(e: ModelError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            exit_code: e.exit_code,
            field: e.field,
            hint: e.hint,
        }
    }
}
impl From<WireError> for ModelError {
    fn from(e: WireError) -> Self {
        ModelError {
            code: e.code,
            message: e.message,
            exit_code: e.exit_code,
            field: e.field,
            hint: e.hint,
            recovery: Vec::new(),
            details: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Recovery {
    argv: Vec<String>,
    effect: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Meta {
    tool_version: String,
    deterministic: bool,
}
#[derive(Serialize, Deserialize)]
struct WireReply<T> {
    schema: String,
    contract_version: String,
    command: String,
    ok: bool,
    result: Option<T>,
    error: Option<WireError>,
    warnings: Vec<String>,
    recovery: Vec<Recovery>,
    meta: Meta,
}

impl<T> WireReply<T> {
    fn new(result: Result<T, ModelError>) -> (Self, i32) {
        let (ok, payload, error, code) = match result {
            Ok(value) => (true, Some(value), None, 0),
            Err(error) => {
                let code = error.exit_code;
                (false, None, Some(error.into()), code)
            }
        };
        (
            Self {
                schema: SCHEMA.into(),
                contract_version: "1.1".into(),
                command: COMMAND.into(),
                ok,
                result: payload,
                error,
                warnings: vec![],
                recovery: if ok {
                    vec![]
                } else {
                    vec![Recovery {
                        argv: vec![COMMAND.into(), "--help".into()],
                        effect: "Inspect the bounded companion contract and retained worker files"
                            .into(),
                    }]
                },
                meta: Meta {
                    tool_version: env!("CARGO_PKG_VERSION").into(),
                    deterministic: true,
                },
            },
            code,
        )
    }
}

fn checked_mul(a: u64, b: u64, field: &str) -> ModelResult<u64> {
    a.checked_mul(b).ok_or_else(|| {
        failure(
            "edit_worker_budget_exceeded",
            field,
            "Byte count overflow",
            2,
        )
    })
}
fn checked_add(a: u64, b: u64, field: &str) -> ModelResult<u64> {
    a.checked_add(b).ok_or_else(|| {
        failure(
            "edit_worker_budget_exceeded",
            field,
            "Byte count overflow",
            2,
        )
    })
}

fn vec_bytes<T>(v: &Vec<T>) -> ModelResult<u64> {
    checked_mul(v.capacity() as u64, size_of::<T>() as u64, "max_bytes")
}
fn optional_vec_bytes<T>(v: &Option<Vec<T>>) -> ModelResult<u64> {
    v.as_ref().map_or(Ok(0), vec_bytes)
}
fn mesh_capacity_bytes(m: &Mesh) -> ModelResult<u64> {
    let mut total = m.id.capacity() as u64;
    for part in [
        vec_bytes(&m.positions)?,
        vec_bytes(&m.triangles)?,
        vec_bytes(&m.face_materials)?,
        optional_vec_bytes(&m.corner_normals)?,
        optional_vec_bytes(&m.corner_uv0)?,
        optional_vec_bytes(&m.corner_colours)?,
    ] {
        total = checked_add(total, part, "max_bytes")?;
    }
    Ok(total)
}

/// Exact owned capacities of the returned typed candidate, including sparse
/// lineage and report buffers. Sol1's wire report string fields are owned.
fn output_capacity_bytes(o: &ConstructOutput) -> ModelResult<u64> {
    let mut total = mesh_capacity_bytes(&o.mesh)?;
    for part in [
        vec_bytes(&o.faces)?,
        vec_bytes(&o.split_corners)?,
        vec_bytes(&o.generated_face_sources)?,
        vec_bytes(&o.report.generated_primitive_face_ids)?,
        o.report.backend.capacity() as u64,
        o.report.engine.capacity() as u64,
        o.report.backend_memory_scope.capacity() as u64,
    ] {
        total = checked_add(total, part, "max_bytes")?;
    }
    Ok(total)
}

fn mesh_ref_bytes(record: &MeshRecord) -> ModelResult<u64> {
    let mut total = 0u64;
    for reference in [&record.positions, &record.triangles, &record.face_materials] {
        total = checked_add(total, reference.byte_length, "reply")?;
    }
    for reference in [
        &record.corner_normals,
        &record.corner_uv0,
        &record.corner_colours,
    ]
    .into_iter()
    .flatten()
    {
        total = checked_add(total, reference.byte_length, "reply")?;
    }
    Ok(total)
}

fn write_materials(root: &Path, values: &[Option<u32>], work: &Work) -> ModelResult<BufferRef> {
    let mut stopped = None;
    let result = store::put_blob(
        root,
        BufferKind::FaceMaterials,
        ComponentType::U32,
        1,
        values.len() as u64,
        |writer| {
            let mut bytes = Vec::with_capacity(4096 * 4);
            for chunk in values.chunks(4096) {
                if let Err(e) = work.check() {
                    stopped = Some(e);
                    return Err(io::Error::other("material write stopped"));
                }
                bytes.clear();
                for &value in chunk {
                    let encoded = match value {
                        Some(NO_MATERIAL) => {
                            stopped = Some(failure(
                                "edit_worker_malformed",
                                "face_materials",
                                "Reserved material index",
                                2,
                            ));
                            return Err(io::Error::other("reserved material index"));
                        }
                        Some(index) => index,
                        None => NO_MATERIAL,
                    };
                    bytes.extend_from_slice(&encoded.to_le_bytes());
                }
                writer.write_all(&bytes)?;
            }
            Ok(())
        },
    );
    match stopped {
        Some(e) => Err(e),
        None => result,
    }
}

fn transfer_output(
    output: ConstructOutput,
    root: &Path,
    wire: u64,
    work: &mut Work,
) -> ModelResult<TransferOutput> {
    work.check()?;
    let mesh = &output.mesh;
    let binary_bytes = checked_add(
        checked_add(
            checked_mul(mesh.positions.len() as u64, 24, "reply")?,
            checked_mul(mesh.triangles.len() as u64, 12, "reply")?,
            "reply",
        )?,
        checked_add(
            checked_mul(mesh.face_materials.len() as u64, 4, "reply")?,
            checked_add(
                mesh.corner_normals
                    .as_ref()
                    .map_or(Ok(0), |v| checked_mul(v.len() as u64, 24, "reply"))?,
                checked_add(
                    mesh.corner_uv0
                        .as_ref()
                        .map_or(Ok(0), |v| checked_mul(v.len() as u64, 16, "reply"))?,
                    mesh.corner_colours
                        .as_ref()
                        .map_or(Ok(0), |v| checked_mul(v.len() as u64, 32, "reply"))?,
                    "reply",
                )?,
                "reply",
            )?,
            "reply",
        )?,
        "reply",
    )?;
    if binary_bytes >= wire {
        return Err(failure(
            "edit_worker_budget_exceeded",
            "reply",
            "Binary mesh exceeds aggregate wire cap",
            2,
        ));
    }
    work.admit(256 * 1024)?;
    let written = (|| {
        fs::create_dir(root.join("blobs")).map_err(|e| io_error("reply", e))?;
        let positions =
            store::put_f64_checked(root, BufferKind::Positions, &mesh.positions, || {
                work.check()
            })?;
        let triangles =
            store::put_u32_checked(root, BufferKind::Triangles, &mesh.triangles, || {
                work.check()
            })?;
        let corner_normals = mesh
            .corner_normals
            .as_ref()
            .map(|v| store::put_f64_checked(root, BufferKind::CornerNormals, v, || work.check()))
            .transpose()?;
        let corner_uv0 = mesh
            .corner_uv0
            .as_ref()
            .map(|v| store::put_f64_checked(root, BufferKind::CornerUv0, v, || work.check()))
            .transpose()?;
        let corner_colours = mesh
            .corner_colours
            .as_ref()
            .map(|v| store::put_f64_checked(root, BufferKind::CornerColours, v, || work.check()))
            .transpose()?;
        let face_materials = write_materials(root, &mesh.face_materials, work)?;
        let record = MeshRecord {
            id: mesh.id.clone(),
            positions,
            triangles,
            corner_normals,
            corner_uv0,
            corner_colours,
            face_materials,
        };
        if mesh_ref_bytes(&record)? != binary_bytes {
            return Err(failure(
                "edit_worker_malformed",
                "reply",
                "Written mesh lengths disagree",
                4,
            ));
        }
        Ok(record)
    })();
    work.release(256 * 1024);
    let record = written?;
    let ConstructOutput {
        mesh,
        faces,
        split_corners,
        generated_face_sources,
        report,
    } = output;
    work.release(mesh_capacity_bytes(&mesh)?);
    drop(mesh);
    Ok(TransferOutput {
        mesh: record,
        faces,
        split_corners,
        generated_face_sources,
        report,
    })
}

fn io_error(field: &str, e: io::Error) -> ModelError {
    failure("edit_worker_io", field, e.to_string(), 3)
}

struct CappedWriter<W> {
    inner: W,
    count: u64,
    cap: u64,
}
impl<W: Write> Write for CappedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let left = self.cap.saturating_sub(self.count);
        if left == 0 {
            return Err(io::Error::other("worker wire byte limit"));
        }
        let n = self.inner.write(&bytes[..bytes.len().min(left as usize)])?;
        self.count += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_request(
    path: &Path,
    request: &BorrowedRequest<'_>,
    cap: u64,
    work: &Work,
) -> ModelResult<()> {
    work.check()?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_error("request", e))?;
    let mut writer = CappedWriter {
        inner: BufWriter::with_capacity(BUFFER_BYTES, file),
        count: 0,
        cap,
    };
    serde_json::to_writer(&mut writer, request)
        .map_err(|e| failure("edit_worker_wire", "request", e.to_string(), 2))?;
    writer.flush().map_err(|e| io_error("request", e))?;
    writer
        .inner
        .get_ref()
        .sync_all()
        .map_err(|e| io_error("request", e))?;
    work.check()?;
    Ok(())
}

fn file_sha(path: &Path, work: &mut Work) -> ModelResult<String> {
    let shape = fs::metadata(path).map_err(|e| io_error("worker_binary", e))?;
    if !shape.is_file() || shape.len() == 0 || shape.len() > MAX_EXECUTABLE_BYTES {
        return Err(failure(
            "edit_worker_unavailable",
            "worker_binary",
            "Companion is absent, empty, or exceeds the executable byte cap",
            3,
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if shape.permissions().mode() & 0o111 == 0 {
            return Err(failure(
                "edit_worker_unavailable",
                "worker_binary",
                "Companion is not executable",
                3,
            ));
        }
    }
    let mut f = File::open(path).map_err(|e| io_error("worker_binary", e))?;
    let mut hash = Sha256::new();
    let mut chunk = [0u8; BUFFER_BYTES];
    let mut read_bytes = 0u64;
    loop {
        work.check()?;
        let n = f
            .read(&mut chunk)
            .map_err(|e| io_error("worker_binary", e))?;
        if n == 0 {
            break;
        }
        read_bytes = checked_add(read_bytes, n as u64, "worker_binary")?;
        if read_bytes > MAX_EXECUTABLE_BYTES {
            return Err(failure(
                "edit_worker_changed",
                "worker_binary",
                "Companion grew while hashing",
                5,
            ));
        }
        work.step(1)?;
        hash.update(&chunk[..n]);
    }
    if read_bytes != shape.len() {
        return Err(failure(
            "edit_worker_changed",
            "worker_binary",
            "Companion size changed while hashing",
            5,
        ));
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

const WORKER_NAME: &str = "fmodeller-worker";

/// The companion executable: `FMODELLER_WORKER_BIN` when set (an explicit installation or
/// test override always wins), otherwise the companion in this executable's directory.
pub(crate) fn worker_path() -> ModelResult<PathBuf> {
    if let Some(value) = std::env::var_os("FMODELLER_WORKER_BIN") {
        return Ok(PathBuf::from(value));
    }
    let exe = std::env::current_exe().map_err(|e| io_error("worker_binary", e))?;
    let dir = exe.parent().ok_or_else(|| {
        failure(
            "edit_worker_unavailable",
            "worker_binary",
            "No companion directory",
            3,
        )
    })?;
    Ok(companion_in(dir))
}

/// The installed layout puts the companion beside `threedp-rs`. Cargo puts binaries in
/// `target/<profile>/` but test executables one level down in `target/<profile>/deps/`, so an
/// executable in a directory named `deps` with no companion beside it uses the profile
/// directory's companion. Deterministic: no PATH search and no other fallback. A missing
/// companion still fails when it is hashed and launched.
fn companion_in(dir: &Path) -> PathBuf {
    let sibling = dir.join(WORKER_NAME);
    if sibling.exists() || dir.file_name() != Some(std::ffi::OsStr::new("deps")) {
        return sibling;
    }
    dir.parent()
        .map_or(sibling.clone(), |profile| profile.join(WORKER_NAME))
}

/// Each attempt uses a newly created private directory. An explicit root overrides
/// the OS temp directory, including when the override is invalid.
pub(crate) fn scratch_root() -> ModelResult<PathBuf> {
    let root = std::env::var_os("FMODELLER_WORKER_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    if !root.is_dir() {
        return Err(failure("edit_worker_unavailable", "FMODELLER_WORKER_SCRATCH",
            format!("{} is not a scratch directory. Set FMODELLER_WORKER_SCRATCH to a writable directory or unset it to use system temp.", root.display()), 3));
    }
    Ok(root)
}

fn scratch_dir() -> ModelResult<PathBuf> {
    let dir = scratch_root()?.join(format!("3dp-construct-{}", uuid::Uuid::new_v4()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).map_err(|e| io_error("worker_scratch", e))?;
    Ok(dir)
}

#[cfg(unix)]
fn bounded_command(
    binary: &Path,
    request: &Path,
    reply: &Path,
    reply_root: &Path,
    caps: Caps,
    remaining_ms: u64,
) -> ModelResult<Child> {
    use std::os::unix::process::CommandExt;
    let stdin = File::open(request).map_err(|e| io_error("request", e))?;
    let stdout = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(reply)
        .map_err(|e| io_error("reply", e))?;
    let cpu_seconds = remaining_ms.div_ceil(1000).saturating_add(1).max(1);
    let mut command = Command::new(binary);
    command
        .arg("--stdin-json")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::piped())
        .env("FMODELLER_WORKER_WIRE_BYTES", caps.wire_bytes.to_string())
        .env("FMODELLER_WORKER_REPLY_ROOT", reply_root);
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            for (resource, limit) in [
                (libc::RLIMIT_AS, caps.child_bytes),
                (libc::RLIMIT_CPU, cpu_seconds),
                (libc::RLIMIT_FSIZE, caps.wire_bytes),
                (libc::RLIMIT_CORE, 0),
            ] {
                let value = libc::rlimit {
                    rlim_cur: limit as libc::rlim_t,
                    rlim_max: limit as libc::rlim_t,
                };
                if libc::setrlimit(resource, &value) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command.spawn().map_err(|e| io_error("worker_binary", e))
}

#[cfg(not(unix))]
fn bounded_command(
    _binary: &Path,
    _request: &Path,
    _reply: &Path,
    _reply_root: &Path,
    _caps: Caps,
    _remaining_ms: u64,
) -> ModelResult<Child> {
    Err(failure(
        "edit_worker_unavailable",
        "worker_limits",
        "Required process limits are unavailable",
        3,
    ))
}

struct OwnedChild {
    child: Child,
    stderr: Option<std::process::ChildStderr>,
    captured: Vec<u8>,
    reaped: bool,
}
impl OwnedChild {
    fn new(mut child: Child) -> ModelResult<Self> {
        let stderr = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(failure(
                    "edit_worker_io",
                    "stderr",
                    "Worker stderr pipe missing",
                    4,
                ));
            }
        };
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let fd = stderr.as_raw_fd();
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                let reason = io::Error::last_os_error();
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(io_error("stderr", reason));
            }
        }
        Ok(Self {
            child,
            stderr: Some(stderr),
            captured: Vec::with_capacity(STDERR_BYTES),
            reaped: false,
        })
    }
    fn drain(&mut self) -> ModelResult<()> {
        let Some(pipe) = self.stderr.as_mut() else {
            return Ok(());
        };
        let mut chunk = [0u8; 4096];
        for _ in 0..16 {
            match pipe.read(&mut chunk) {
                Ok(0) => {
                    self.stderr = None;
                    return Ok(());
                }
                Ok(n) => {
                    let keep = n.min(STDERR_BYTES - self.captured.len());
                    self.captured.extend_from_slice(&chunk[..keep]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_error("stderr", e)),
            }
        }
        Ok(())
    }
    fn kill_owned(&mut self) {
        if self.reaped {
            return;
        }
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }
    fn wait_bounded(
        &mut self,
        work: &Work,
        launched: Instant,
        child_wall_ms: u64,
    ) -> ModelResult<std::process::ExitStatus> {
        loop {
            if let Err(e) = work.check() {
                self.kill_owned();
                let _ = self.drain();
                return Err(e);
            }
            if launched.elapsed().as_millis() >= child_wall_ms as u128 {
                self.kill_owned();
                let _ = self.drain();
                return Err(failure(
                    "edit_worker_budget_exceeded",
                    "kernel_limits.max_elapsed_ms",
                    "Companion exceeded the declared kernel wall allowance",
                    2,
                ));
            }
            self.drain()?;
            match self
                .child
                .try_wait()
                .map_err(|e| io_error("worker_process", e))?
            {
                Some(status) => {
                    self.reaped = true;
                    self.drain()?;
                    self.stderr = None;
                    return Ok(status);
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    fn stderr_bytes(&mut self) -> ModelResult<Vec<u8>> {
        Ok(std::mem::take(&mut self.captured))
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.reaped {
            self.kill_owned();
        }
    }
}

struct CappedReader<R> {
    inner: R,
    count: u64,
    cap: u64,
}
impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.count == self.cap {
            let mut probe = [0u8; 1];
            return if self.inner.read(&mut probe)? == 0 {
                Ok(0)
            } else {
                Err(io::Error::other("worker wire byte limit"))
            };
        }
        let take = bytes.len().min((self.cap - self.count) as usize);
        let n = self.inner.read(&mut bytes[..take])?;
        self.count += n as u64;
        Ok(n)
    }
}

fn read_transfer_mesh(
    root: &Path,
    record: &MeshRecord,
    expected_id: &str,
    control_len: u64,
    wire: u64,
    work: &mut Work,
) -> ModelResult<(Mesh, u64)> {
    if record.id != expected_id {
        return Err(failure(
            "edit_worker_malformed",
            "reply.mesh.id",
            "Returned mesh ID differs from the bound source mesh",
            4,
        ));
    }
    record
        .positions
        .validate(BufferKind::Positions, ComponentType::F64, 3)?;
    record
        .triangles
        .validate(BufferKind::Triangles, ComponentType::U32, 3)?;
    record
        .face_materials
        .validate(BufferKind::FaceMaterials, ComponentType::U32, 1)?;
    for (reference, kind, arity) in [
        (&record.corner_normals, BufferKind::CornerNormals, 3),
        (&record.corner_uv0, BufferKind::CornerUv0, 2),
        (&record.corner_colours, BufferKind::CornerColours, 4),
    ] {
        if let Some(reference) = reference {
            reference.validate(kind, ComponentType::F64, arity)?;
        }
    }
    let faces = record.triangles.count;
    let corners = checked_mul(faces, 3, "reply")?;
    if faces == 0
        || faces > u32::MAX as u64
        || record.positions.count == 0
        || record.positions.count > u32::MAX as u64
        || record.face_materials.count != faces
        || record
            .corner_normals
            .as_ref()
            .is_some_and(|v| v.count != corners)
        || record
            .corner_uv0
            .as_ref()
            .is_some_and(|v| v.count != corners)
        || record
            .corner_colours
            .as_ref()
            .is_some_and(|v| v.count != corners)
    {
        return Err(failure(
            "edit_worker_malformed",
            "reply.mesh",
            "Inconsistent output mesh counts",
            4,
        ));
    }
    let binary = mesh_ref_bytes(record)?;
    if checked_add(binary, control_len, "reply")? > wire {
        return Err(failure(
            "edit_worker_budget_exceeded",
            "reply",
            "Aggregate control and mesh bytes exceed wire cap",
            2,
        ));
    }
    // All typed target arrays are admitted before the first blob is read.
    let material_bytes = checked_mul(faces, size_of::<Option<u32>>() as u64, "reply")?;
    let typed = checked_add(
        binary - record.face_materials.byte_length,
        material_bytes,
        "reply",
    )?;
    let typed = checked_add(typed, record.id.len() as u64, "reply")?;
    work.admit(typed)?;
    let positions = store::read_f64_checked::<3>(root, &record.positions, || work.check())?;
    let triangles = store::read_u32_checked::<3>(root, &record.triangles, || work.check())?;
    let corner_normals = record
        .corner_normals
        .as_ref()
        .map(|r| store::read_f64_checked::<3>(root, r, || work.check()))
        .transpose()?;
    let corner_uv0 = record
        .corner_uv0
        .as_ref()
        .map(|r| store::read_f64_checked::<2>(root, r, || work.check()))
        .transpose()?;
    let corner_colours = record
        .corner_colours
        .as_ref()
        .map(|r| store::read_f64_checked::<4>(root, r, || work.check()))
        .transpose()?;
    let mut face_materials = Vec::new();
    face_materials
        .try_reserve_exact(faces as usize)
        .map_err(|_| {
            failure(
                "edit_worker_budget_exceeded",
                "reply",
                "Cannot reserve material rows",
                2,
            )
        })?;
    store::visit_blob_checked(
        root,
        &record.face_materials,
        4,
        || work.check(),
        |chunk| {
            for raw in chunk.chunks_exact(4) {
                let value = u32::from_le_bytes(raw.try_into().expect("four-byte chunk"));
                face_materials.push((value != NO_MATERIAL).then_some(value));
            }
            Ok(())
        },
    )?;
    let mesh = Mesh {
        id: record.id.clone(),
        positions,
        triangles,
        corner_normals,
        corner_uv0,
        corner_colours,
        face_materials,
    };
    let actual = mesh_capacity_bytes(&mesh)?;
    if actual > typed {
        work.admit(actual - typed)?;
    } else {
        work.release(typed - actual);
    }
    for (i, p) in mesh.positions.iter().enumerate() {
        work.step(1)?;
        if i % 4096 == 0 {
            work.check()?;
        }
        if !p.iter().all(|v| v.is_finite()) {
            return Err(failure(
                "edit_worker_malformed",
                "reply.mesh.positions",
                format!("Nonfinite position {i}"),
                4,
            ));
        }
    }
    for (i, tri) in mesh.triangles.iter().enumerate() {
        work.step(1)?;
        if i % 4096 == 0 {
            work.check()?;
        }
        if tri.iter().any(|&v| v as usize >= mesh.positions.len()) {
            return Err(failure(
                "edit_worker_malformed",
                "reply.mesh.triangles",
                format!("Out-of-range triangle {i}"),
                4,
            ));
        }
    }
    if let Some(rows) = &mesh.corner_normals {
        validate_finite_rows(rows, "reply.mesh.corner_normals", work)?;
    }
    if let Some(rows) = &mesh.corner_uv0 {
        validate_finite_rows(rows, "reply.mesh.corner_uv0", work)?;
    }
    if let Some(rows) = &mesh.corner_colours {
        validate_finite_rows(rows, "reply.mesh.corner_colours", work)?;
    }
    Ok((mesh, actual))
}

fn validate_finite_rows<const N: usize>(
    rows: &[[f64; N]],
    field: &str,
    work: &mut Work,
) -> ModelResult<()> {
    for (index, row) in rows.iter().enumerate() {
        work.step(1)?;
        if index % 4096 == 0 {
            work.check()?;
        }
        if row.iter().any(|v| !v.is_finite()) {
            return Err(failure(
                "edit_worker_malformed",
                field,
                format!("Nonfinite row {index}"),
                4,
            ));
        }
    }
    Ok(())
}

fn decode_reply(
    path: &Path,
    cap: u64,
    expected_id: &str,
    work: &mut Work,
) -> ModelResult<ConstructOutput> {
    let before = work.resident_bytes();
    let result = decode_reply_inner(path, cap, expected_id, work);
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

fn decode_reply_inner(
    path: &Path,
    cap: u64,
    expected_id: &str,
    work: &mut Work,
) -> ModelResult<ConstructOutput> {
    work.check()?;
    let len = fs::metadata(path).map_err(|e| io_error("reply", e))?.len();
    if len == 0 || len > cap.min(MAX_CONTROL_BYTES) {
        return Err(failure(
            "edit_worker_wire",
            "reply",
            "Missing or oversized worker reply",
            4,
        ));
    }
    let transient = checked_add(checked_mul(len, 8, "reply")?, BUFFER_BYTES as u64, "reply")?;
    work.admit(transient)?;
    let parsed = (|| {
        let file = File::open(path).map_err(|e| io_error("reply", e))?;
        let reader = CappedReader {
            inner: BufReader::with_capacity(BUFFER_BYTES, file),
            count: 0,
            cap: len,
        };
        let reply: WireReply<TransferOutput> = serde_json::from_reader(reader)
            .map_err(|e| failure("edit_worker_malformed", "reply", e.to_string(), 4))?;
        work.check()?;
        if fs::metadata(path).map_err(|e| io_error("reply", e))?.len() != len {
            return Err(failure(
                "edit_worker_changed",
                "reply",
                "Reply changed while decoding",
                5,
            ));
        }
        if reply.schema != SCHEMA
            || reply.contract_version != "1.1"
            || reply.command != COMMAND
            || !reply.warnings.is_empty()
            || !reply.meta.deterministic
        {
            return Err(failure(
                "edit_worker_malformed",
                "reply",
                "Wrong worker envelope",
                4,
            ));
        }
        if reply.ok {
            if reply.error.is_some() || !reply.recovery.is_empty() {
                return Err(failure(
                    "edit_worker_malformed",
                    "reply",
                    "Success envelope contains error or recovery",
                    4,
                ));
            }
            let transfer = reply.result.ok_or_else(|| {
                failure("edit_worker_malformed", "reply", "Success has no result", 4)
            })?;
            let root = path.parent().ok_or_else(|| {
                failure("edit_worker_malformed", "reply", "No transfer directory", 4)
            })?;
            let (mesh, mesh_bytes) =
                read_transfer_mesh(root, &transfer.mesh, expected_id, len, cap, work)?;
            if transfer.faces.len() != mesh.triangles.len()
                || transfer.report.output_faces != mesh.triangles.len() as u64
            {
                return Err(failure(
                    "edit_worker_malformed",
                    "reply",
                    "Face provenance or report count disagrees with mesh",
                    4,
                ));
            }
            let output = ConstructOutput {
                mesh,
                faces: transfer.faces,
                split_corners: transfer.split_corners,
                generated_face_sources: transfer.generated_face_sources,
                report: transfer.report,
            };
            let actual = output_capacity_bytes(&output)?;
            let admitted = checked_add(transient, mesh_bytes, "reply")?;
            if actual > admitted {
                return Err(failure(
                    "edit_worker_budget_exceeded",
                    "reply",
                    "Decoded capacities exceed pre-admitted control and mesh bytes",
                    2,
                ));
            }
            Ok((output, actual, mesh_bytes))
        } else {
            if reply.result.is_some() || reply.recovery.is_empty() {
                return Err(failure(
                    "edit_worker_malformed",
                    "reply",
                    "Failure envelope shape invalid",
                    4,
                ));
            }
            Err(reply
                .error
                .ok_or_else(|| {
                    failure("edit_worker_malformed", "reply", "Failure has no error", 4)
                })?
                .into())
        }
    })();
    let (output, actual, mesh_bytes) = parsed?;
    work.release(checked_add(transient, mesh_bytes, "reply")? - actual);
    Ok(output)
}

/// Run exactly one Boolean in the hash-bound sibling companion. All request and
/// reply bytes are streamed through bounded files. A failed attempt retains its
/// directory under `FMODELLER_WORKER_SCRATCH` for diagnosis.
pub fn run(
    source: &Mesh,
    primitive: &PrimitiveParams,
    material_count: usize,
    op: ConstructOp,
    kernel_limits: &KernelLimits,
    work: &mut Work,
) -> ModelResult<ConstructOutput> {
    let before = work.resident_bytes();
    let result = run_inner(source, primitive, material_count, op, kernel_limits, work);
    if result.is_err() {
        work.release(work.resident_bytes().saturating_sub(before));
    }
    result
}

fn run_inner(
    source: &Mesh,
    primitive: &PrimitiveParams,
    material_count: usize,
    op: ConstructOp,
    kernel_limits: &KernelLimits,
    work: &mut Work,
) -> ModelResult<ConstructOutput> {
    work.check()?;
    let caps = Caps::parent()?;
    let steady = checked_add(
        (BUFFER_BYTES + STDERR_BYTES) as u64,
        BUFFER_BYTES as u64,
        "max_bytes",
    )?;
    let available = work.remaining_bytes().checked_sub(steady).ok_or_else(|| {
        failure(
            "edit_worker_budget_exceeded",
            "max_bytes",
            "No worker reservation room",
            2,
        )
    })?;
    let child_bytes = caps.child_bytes.min(available);
    if child_bytes < MIN_CHILD_BYTES {
        return Err(failure(
            "edit_worker_budget_exceeded",
            "max_bytes",
            "Insufficient child memory reservation",
            2,
        ));
    }
    let caps = Caps {
        child_bytes,
        ..caps
    };
    let reserve = checked_add(
        child_bytes,
        (BUFFER_BYTES + STDERR_BYTES) as u64,
        "max_bytes",
    )?;
    work.admit(reserve)?;
    let binary = worker_path()?;
    let original_hash = file_sha(&binary, work)?;
    let scratch = scratch_dir()?;
    let request_path = scratch.join("request.json");
    let reply_path = scratch.join("reply.json");
    let result = (|| {
        let child_limits = ChildLimits {
            max_bytes: child_bytes / 2,
            max_work_steps: work.limits().max_work_steps.saturating_sub(work.steps()),
            max_elapsed_ms: work.remaining_ms().min(kernel_limits.max_elapsed_ms),
        };
        if child_limits.max_work_steps == 0 || child_limits.max_elapsed_ms == 0 {
            return Err(failure(
                "edit_worker_budget_exceeded",
                "limits",
                "No remaining worker work or time",
                2,
            ));
        }
        let request = BorrowedRequest {
            source,
            primitive,
            material_count,
            op,
            kernel_limits,
            child_limits,
        };
        write_request(&request_path, &request, caps.wire_bytes, work)?;
        work.check()?;
        let child_wall_ms = child_limits.max_elapsed_ms.min(work.remaining_ms());
        if child_wall_ms == 0 {
            return Err(failure(
                "edit_worker_budget_exceeded",
                "kernel_limits.max_elapsed_ms",
                "No remaining companion wall allowance",
                2,
            ));
        }
        let launched = Instant::now();
        let child = bounded_command(
            &binary,
            &request_path,
            &reply_path,
            &scratch,
            caps,
            child_wall_ms,
        )?;
        let mut child = OwnedChild::new(child)?;
        let status = child.wait_bounded(work, launched, child_wall_ms);
        let stderr = child.stderr_bytes()?;
        if !stderr.is_empty() {
            fs::write(scratch.join("stderr.log"), &stderr).map_err(|e| io_error("stderr", e))?;
        }
        let status = status?;
        let final_hash = file_sha(&binary, work)?;
        if final_hash != original_hash {
            return Err(failure(
                "edit_worker_changed",
                "worker_binary",
                "Companion changed during invocation",
                5,
            ));
        }
        work.release(child_bytes + STDERR_BYTES as u64);
        // The reply's entire typed allocation is admitted before decoding.
        let output = decode_reply(&reply_path, caps.wire_bytes, &source.id, work)?;
        if !status.success() {
            return Err(failure(
                "edit_worker_failed",
                "worker_process",
                format!(
                    "Worker returned exit {:?} with a success envelope",
                    status.code()
                ),
                4,
            ));
        }
        // The child's own admitted kernel work is part of the caller's one
        // aggregate quota. Refuse an overspend before returning its candidate.
        work.step(output.report.work_steps)?;
        work.check()?;
        work.release(BUFFER_BYTES as u64);
        Ok(output)
    })();
    match result {
        Ok(output) => {
            let _ = fs::remove_dir_all(&scratch);
            Ok(output)
        }
        Err(mut error) => {
            error.hint = format!(
                "{} Retained worker attempt: {}",
                error.hint,
                scratch.display()
            );
            Err(error)
        }
    }
}

fn child_limits_from_os() -> ModelResult<u64> {
    #[cfg(unix)]
    unsafe {
        let mut as_limit = std::mem::zeroed::<libc::rlimit>();
        let mut cpu_limit = std::mem::zeroed::<libc::rlimit>();
        let mut file_limit = std::mem::zeroed::<libc::rlimit>();
        let mut core_limit = std::mem::zeroed::<libc::rlimit>();
        for (resource, target) in [
            (libc::RLIMIT_AS, &mut as_limit),
            (libc::RLIMIT_CPU, &mut cpu_limit),
            (libc::RLIMIT_FSIZE, &mut file_limit),
            (libc::RLIMIT_CORE, &mut core_limit),
        ] {
            if libc::getrlimit(resource, target) != 0 {
                return Err(io_error("worker_limits", io::Error::last_os_error()));
            }
        }
        if as_limit.rlim_cur == libc::RLIM_INFINITY
            || as_limit.rlim_cur > DEFAULT_CHILD_BYTES
            || cpu_limit.rlim_cur == libc::RLIM_INFINITY
            || file_limit.rlim_cur == libc::RLIM_INFINITY
            || file_limit.rlim_cur > DEFAULT_WIRE_BYTES
            || core_limit.rlim_cur != 0
        {
            return Err(failure(
                "edit_worker_unavailable",
                "worker_limits",
                "Child requires bounded AS, CPU, file and zero core limits",
                3,
            ));
        }
        Ok(as_limit.rlim_cur as u64)
    }
    #[cfg(not(unix))]
    {
        Err(failure(
            "edit_worker_unavailable",
            "worker_limits",
            "Required OS resource enforcement is unavailable",
            3,
        ))
    }
}

fn admit_request_inputs(request: &OwnedRequest, work: &mut Work) -> ModelResult<()> {
    work.admit(mesh_capacity_bytes(&request.source)?)?;
    work.admit(request.primitive.id.capacity() as u64)?;
    match &request.primitive.shape {
        crate::modeller::operations::PrimitiveShape::EllipticProfile { rings, .. } => {
            work.admit(vec_bytes(rings)?)?;
        }
        crate::modeller::operations::PrimitiveShape::PolygonPrism {
            outline_uv, holes, ..
        } => {
            work.admit(vec_bytes(outline_uv)?)?;
            work.admit(vec_bytes(holes)?)?;
            for hole in holes {
                work.admit(hole.id.capacity() as u64)?;
                if let crate::modeller::operations::construct_holes::HoleShape::Polygon {
                    outline_xy_mm,
                } = &hole.shape
                {
                    work.admit(vec_bytes(outline_xy_mm)?)?;
                }
            }
        }
        crate::modeller::operations::PrimitiveShape::EllipticRevolve { profile_rz, .. } => {
            work.admit(vec_bytes(profile_rz)?)?;
        }
        _ => {}
    }
    Ok(())
}

fn child_run() -> ModelResult<(ConstructOutput, Work)> {
    let max_child_bytes = child_limits_from_os()?;
    let wire = std::env::var("FMODELLER_WORKER_WIRE_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&v| v >= 1024 && v <= DEFAULT_WIRE_BYTES)
        .ok_or_else(|| {
            failure(
                "edit_worker_invalid_budget",
                "worker_wire",
                "Missing bounded wire limit",
                2,
            )
        })?;
    let reader = CappedReader {
        inner: BufReader::with_capacity(BUFFER_BYTES, io::stdin().lock()),
        count: 0,
        cap: wire,
    };
    let request: OwnedRequest = serde_json::from_reader(reader)
        .map_err(|e| failure("edit_worker_malformed", "request", e.to_string(), 2))?;
    if request.child_limits.max_bytes == 0
        || request.child_limits.max_bytes > max_child_bytes / 2
        || request.child_limits.max_work_steps == 0
        || request.child_limits.max_elapsed_ms == 0
        || request.child_limits.max_elapsed_ms > request.kernel_limits.max_elapsed_ms
    {
        return Err(failure(
            "edit_worker_invalid_budget",
            "child_limits",
            "Child limits exceed the enforced process or kernel bounds",
            2,
        ));
    }
    let mut limits = EditLimits {
        max_bytes: request.child_limits.max_bytes,
        max_work_steps: request.child_limits.max_work_steps,
        max_elapsed_ms: request.child_limits.max_elapsed_ms,
        ..EditLimits::default()
    };
    limits.cancellation = None;
    let mut work = Work::new(&limits)?;
    admit_request_inputs(&request, &mut work)?;
    let output = construct_mesh(
        &request.source,
        &request.primitive,
        request.material_count,
        request.op,
        &request.kernel_limits,
        &mut work,
    )?;
    work.check()?;
    Ok((output, work))
}

/// Thin `fmodeller-worker` bin calls this. It never dispatches from the public CLI.
pub fn main_entry() -> i32 {
    let wire = std::env::var("FMODELLER_WORKER_WIRE_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&v| v >= 1024 && v <= DEFAULT_WIRE_BYTES)
        .unwrap_or(1024);
    let result: ModelResult<TransferOutput> =
        if std::env::args().skip(1).collect::<Vec<_>>() == ["--stdin-json"] {
            child_run().and_then(|(output, mut work)| {
                let root = std::env::var_os("FMODELLER_WORKER_REPLY_ROOT")
                    .map(PathBuf::from)
                    .ok_or_else(|| {
                        failure(
                            "edit_worker_unavailable",
                            "reply",
                            "Missing reply transfer root",
                            3,
                        )
                    })?;
                if !root.is_dir() {
                    return Err(failure(
                        "edit_worker_unavailable",
                        "reply",
                        "Reply transfer root is unavailable",
                        3,
                    ));
                }
                transfer_output(output, &root, wire, &mut work)
            })
        } else {
            Err(failure(
                "edit_worker_invalid",
                "argv",
                "Use --stdin-json",
                2,
            ))
        };
    let (reply, code) = WireReply::new(result);
    let mut out = CappedWriter {
        inner: BufWriter::with_capacity(BUFFER_BYTES, io::stdout().lock()),
        count: 0,
        cap: wire.min(MAX_CONTROL_BYTES),
    };
    if serde_json::to_writer(&mut out, &reply).is_err() || out.flush().is_err() {
        return 4;
    }
    if reply.ok
        && reply.result.as_ref().is_none_or(|result| {
            mesh_ref_bytes(&result.mesh)
                .ok()
                .and_then(|bytes| bytes.checked_add(out.count))
                .is_none_or(|total| total > wire)
        })
    {
        return 4;
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::operations::PrimitiveShape;
    use std::sync::{Arc, atomic::AtomicBool};

    fn source_box() -> Mesh {
        Mesh {
            id: "source-box".into(),
            positions: vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [1., 1., 0.],
                [0., 1., 0.],
                [0., 0., 1.],
                [1., 0., 1.],
                [1., 1., 1.],
                [0., 1., 1.],
            ],
            triangles: vec![
                [0, 2, 1],
                [0, 3, 2],
                [4, 5, 6],
                [4, 6, 7],
                [0, 1, 5],
                [0, 5, 4],
                [1, 2, 6],
                [1, 6, 5],
                [2, 3, 7],
                [2, 7, 6],
                [3, 0, 4],
                [3, 4, 7],
            ],
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; 12],
        }
    }
    fn attributed_box() -> Mesh {
        let mut mesh = source_box();
        let corners = mesh.triangles.len() * 3;
        mesh.corner_normals = Some(
            (0..corners)
                .map(|i| [0.0, 0.0, if i / 3 < 2 { -1.0 } else { 1.0 }])
                .collect(),
        );
        mesh.corner_uv0 = Some(
            (0..corners)
                .map(|i| [(i / 3) as f64, (i % 3) as f64])
                .collect(),
        );
        mesh.corner_colours = Some(
            (0..corners)
                .map(|i| [0.25 + (i % 3) as f64 * 0.1, 0.5, 0.75, 1.0])
                .collect(),
        );
        mesh.face_materials
            .iter_mut()
            .enumerate()
            .for_each(|(i, m)| *m = (i % 2 == 0).then_some(0));
        mesh
    }
    fn overlapping_base() -> PrimitiveParams {
        PrimitiveParams {
            id: "overlap-base".into(),
            shape: PrimitiveShape::Box,
            center_xy_mm: [1.0, 0.75],
            z_min_mm: -0.25,
            width_mm: 1.0,
            depth_mm: 1.0,
            height_mm: 1.0,
            material: None,
        }
    }
    fn generous_work() -> Work {
        Work::new(&EditLimits {
            max_bytes: 3 * 1024 * 1024 * 1024,
            max_elapsed_ms: 60_000,
            ..EditLimits::default()
        })
        .unwrap()
    }
    fn test_scratch() -> PathBuf {
        let base = scratch_root().expect("worker scratch root");
        let dir = base.join(format!("worker-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn decoded_revolve_profile_capacity_is_admitted_before_kernel_work() {
        let source = source_box();
        let primitive = PrimitiveParams {
            id: "annular-pedestal".into(),
            shape: PrimitiveShape::EllipticRevolve {
                segments: 64,
                profile_rz: vec![[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]],
            },
            center_xy_mm: [0.0, 0.0],
            z_min_mm: -1.0,
            width_mm: 4.0,
            depth_mm: 4.0,
            height_mm: 1.0,
            material: None,
        };
        let kernel_limits = KernelLimits::default();
        let borrowed = BorrowedRequest {
            source: &source,
            primitive: &primitive,
            material_count: 0,
            op: ConstructOp::Union,
            kernel_limits: &kernel_limits,
            child_limits: ChildLimits {
                max_bytes: 1024 * 1024,
                max_work_steps: 100_000,
                max_elapsed_ms: 1000,
            },
        };
        let wire = serde_json::to_vec(&borrowed).unwrap();
        let decoded: OwnedRequest = serde_json::from_slice(&wire).unwrap();
        let PrimitiveShape::EllipticRevolve { profile_rz, .. } = &decoded.primitive.shape else {
            panic!("revolve shape did not survive request decoding")
        };
        let other_bytes =
            mesh_capacity_bytes(&decoded.source).unwrap() + decoded.primitive.id.capacity() as u64;
        let profile_bytes = vec_bytes(profile_rz).unwrap();
        assert!(profile_bytes > 0);
        let exact = other_bytes + profile_bytes;
        let mut admitted = Work::new(&EditLimits {
            max_bytes: exact,
            ..EditLimits::default()
        })
        .unwrap();
        admit_request_inputs(&decoded, &mut admitted).unwrap();
        assert_eq!(admitted.resident_bytes(), exact);
        let mut short = Work::new(&EditLimits {
            max_bytes: exact - 1,
            ..EditLimits::default()
        })
        .unwrap();
        let refusal = admit_request_inputs(&decoded, &mut short).unwrap_err();
        assert_eq!(refusal.field.as_deref(), Some("max_bytes"));
        assert_eq!(short.resident_bytes(), other_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn companion_is_the_sibling_or_the_cargo_profile_companion_and_never_searched() {
        let root = test_scratch();
        let profile = root.join("release");
        let deps = profile.join("deps");
        let bin = root.join("bin");
        fs::create_dir_all(&deps).unwrap();
        fs::create_dir_all(&bin).unwrap();
        // A Cargo test executable in deps/ uses the profile directory's companion.
        assert_eq!(companion_in(&deps), profile.join(WORKER_NAME));
        // Any other directory names only its own sibling: no climbing, no search.
        assert_eq!(companion_in(&bin), bin.join(WORKER_NAME));
        assert_eq!(companion_in(&profile), profile.join(WORKER_NAME));
        // An installed sibling inside deps/ wins over the profile directory.
        executable(&deps.join(WORKER_NAME), b"#!/bin/sh\nexit 0\n");
        assert_eq!(companion_in(&deps), deps.join(WORKER_NAME));
        // A missing companion is refused loudly when it is hashed, before any launch.
        let mut work = generous_work();
        let missing = file_sha(&bin.join(WORKER_NAME), &mut work).unwrap_err();
        assert_eq!((missing.code.as_str(), missing.exit_code), ("edit_worker_io", 3));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn actual_companion_union_roundtrip() {
        // No skip: central integration must build and install the real companion.
        let bin = worker_path().unwrap();
        assert!(
            bin.is_file(),
            "Real fmodeller-worker companion is required: {} (build it first: cargo build \
             --release --locked --features model-render --bin fmodeller-worker, or set \
             FMODELLER_WORKER_BIN)",
            bin.display()
        );
        let mut work = generous_work();
        let result = run(
            &source_box(),
            &overlapping_base(),
            0,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work,
        )
        .unwrap();
        assert_eq!(result.report.op, ConstructOp::Union);
        assert!(work.steps() >= result.report.work_steps);
        assert_eq!(result.faces.len(), result.mesh.triangles.len());
        assert!(!result.mesh.triangles.is_empty());
        let min_x = result
            .mesh
            .positions
            .iter()
            .map(|p| p[0])
            .fold(f64::INFINITY, f64::min);
        let max_x = result
            .mesh
            .positions
            .iter()
            .map(|p| p[0])
            .fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - 0.0).abs() < 1.0e-9);
        assert!((max_x - 1.5).abs() < 1.0e-9);
        // Two unit cubes overlap by 0.5 * 0.75 * 0.75 mm^3.
        assert!((result.report.output_signed_volume_mm3 - 1.71875).abs() < 1.0e-8);
    }

    #[test]
    fn actual_companion_preserves_all_authored_corner_rows_on_unchanged_faces() {
        let mut source = attributed_box();
        source.id = "long-valid-source-mesh-id-".repeat(8);
        let mut work = generous_work();
        let output = run(
            &source,
            &overlapping_base(),
            1,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work,
        )
        .unwrap();
        assert_eq!(
            output.mesh.corner_normals.as_ref().unwrap().len(),
            output.mesh.triangles.len() * 3
        );
        assert_eq!(
            output.mesh.corner_uv0.as_ref().unwrap().len(),
            output.mesh.triangles.len() * 3
        );
        assert_eq!(
            output.mesh.corner_colours.as_ref().unwrap().len(),
            output.mesh.triangles.len() * 3
        );
        let mut copied = 0;
        for (child, relation) in output.faces.iter().enumerate() {
            if let FaceOrigin::Unchanged { parent } = relation {
                let parent = *parent as usize;
                copied += 1;
                assert_eq!(output.mesh.triangles[child], source.triangles[parent]);
                assert_eq!(
                    output.mesh.face_materials[child],
                    source.face_materials[parent]
                );
                assert_eq!(
                    &output.mesh.corner_normals.as_ref().unwrap()[child * 3..child * 3 + 3],
                    &source.corner_normals.as_ref().unwrap()[parent * 3..parent * 3 + 3]
                );
                assert_eq!(
                    &output.mesh.corner_uv0.as_ref().unwrap()[child * 3..child * 3 + 3],
                    &source.corner_uv0.as_ref().unwrap()[parent * 3..parent * 3 + 3]
                );
                assert_eq!(
                    &output.mesh.corner_colours.as_ref().unwrap()[child * 3..child * 3 + 3],
                    &source.corner_colours.as_ref().unwrap()[parent * 3..parent * 3 + 3]
                );
            }
        }
        assert!(
            copied > 0,
            "Union must preserve at least one exact source face"
        );
        assert!(work.steps() >= output.report.work_steps);
    }

    fn stored_test_mesh(root: &Path, mesh: &Mesh, work: &Work) -> MeshRecord {
        fs::create_dir(root.join("blobs")).unwrap();
        MeshRecord {
            id: mesh.id.clone(),
            positions: store::put_f64_checked(root, BufferKind::Positions, &mesh.positions, || {
                work.check()
            })
            .unwrap(),
            triangles: store::put_u32_checked(root, BufferKind::Triangles, &mesh.triangles, || {
                work.check()
            })
            .unwrap(),
            corner_normals: mesh.corner_normals.as_ref().map(|v| {
                store::put_f64_checked(root, BufferKind::CornerNormals, v, || work.check()).unwrap()
            }),
            corner_uv0: mesh.corner_uv0.as_ref().map(|v| {
                store::put_f64_checked(root, BufferKind::CornerUv0, v, || work.check()).unwrap()
            }),
            corner_colours: mesh.corner_colours.as_ref().map(|v| {
                store::put_f64_checked(root, BufferKind::CornerColours, v, || work.check()).unwrap()
            }),
            face_materials: write_materials(root, &mesh.face_materials, work).unwrap(),
        }
    }

    #[test]
    fn checked_mesh_blobs_roundtrip_and_refuse_missing_truncated_growing_or_wrong_kind() {
        let dir = test_scratch();
        let mut source = attributed_box();
        source.id = "long-valid-source-mesh-id-".repeat(8);
        let writer_work = generous_work();
        let record = stored_test_mesh(&dir, &source, &writer_work);
        let cap = mesh_ref_bytes(&record).unwrap() + 1024;
        let mut work = generous_work();
        let (reopened, _) =
            read_transfer_mesh(&dir, &record, &source.id, 1024, cap, &mut work).unwrap();
        assert_eq!(reopened, source);
        let path = dir.join(&record.positions.path);
        fs::remove_file(&path).unwrap();
        let mut tiny = Work::new(&EditLimits {
            max_bytes: 1,
            ..EditLimits::default()
        })
        .unwrap();
        assert_eq!(
            read_transfer_mesh(&dir, &record, &source.id, 1024, cap, &mut tiny)
                .unwrap_err()
                .code,
            "edit_budget_exceeded"
        ); // Admission precedes the missing-blob read.
        assert_eq!(
            read_transfer_mesh(&dir, &record, &source.id, 1024, cap, &mut generous_work())
                .unwrap_err()
                .exit_code,
            5
        );
        store::put_f64_checked(&dir, BufferKind::Positions, &source.positions, || {
            writer_work.check()
        })
        .unwrap();
        fs::write(&path, b"short").unwrap();
        assert_eq!(
            read_transfer_mesh(&dir, &record, &source.id, 1024, cap, &mut generous_work())
                .unwrap_err()
                .exit_code,
            5
        );
        fs::remove_file(&path).unwrap();
        store::put_f64_checked(&dir, BufferKind::Positions, &source.positions, || {
            writer_work.check()
        })
        .unwrap();
        let mut altered = fs::read(&path).unwrap();
        altered[0] ^= 1;
        fs::write(&path, &altered).unwrap();
        assert_eq!(
            read_transfer_mesh(&dir, &record, &source.id, 1024, cap, &mut generous_work())
                .unwrap_err()
                .exit_code,
            5
        );
        fs::remove_file(&path).unwrap();
        store::put_f64_checked(&dir, BufferKind::Positions, &source.positions, || {
            writer_work.check()
        })
        .unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"x")
            .unwrap();
        assert_eq!(
            read_transfer_mesh(&dir, &record, &source.id, 1024, cap, &mut generous_work())
                .unwrap_err()
                .exit_code,
            5
        );
        let mut wrong = record.clone();
        wrong.positions.kind = BufferKind::Triangles;
        assert_eq!(
            read_transfer_mesh(&dir, &wrong, &source.id, 1024, cap, &mut generous_work())
                .unwrap_err()
                .exit_code,
            1
        );
        let mut wrong_id = record.clone();
        wrong_id.id = "unbound-mesh".into();
        let identity_error =
            read_transfer_mesh(&dir, &wrong_id, &source.id, 1024, cap, &mut generous_work())
                .unwrap_err();
        assert_eq!(identity_error.code, "edit_worker_malformed");
        assert_eq!(identity_error.field.as_deref(), Some("reply.mesh.id"));
        let mut wrong_path = record.clone();
        wrong_path.positions.path = "../outside".into();
        assert_eq!(
            read_transfer_mesh(
                &dir,
                &wrong_path,
                &source.id,
                1024,
                cap,
                &mut generous_work()
            )
            .unwrap_err()
            .exit_code,
            1
        );
        let mut wrong_count = record.clone();
        wrong_count.positions.count += 1;
        assert_eq!(
            read_transfer_mesh(
                &dir,
                &wrong_count,
                &source.id,
                1024,
                cap,
                &mut generous_work()
            )
            .unwrap_err()
            .exit_code,
            1
        );
        assert_eq!(
            read_transfer_mesh(
                &dir,
                &record,
                &source.id,
                1024,
                cap - 1,
                &mut generous_work()
            )
            .unwrap_err()
            .code,
            "edit_worker_budget_exceeded"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn low_parent_memory_refuses_before_launch() {
        let mut work = Work::new(&EditLimits {
            max_bytes: MIN_CHILD_BYTES,
            ..EditLimits::default()
        })
        .unwrap();
        let e = run(
            &source_box(),
            &overlapping_base(),
            0,
            ConstructOp::Union,
            &KernelLimits::default(),
            &mut work,
        )
        .unwrap_err();
        assert_eq!(e.code, "edit_worker_budget_exceeded");
        assert_eq!(work.resident_bytes(), 0);
    }

    #[test]
    fn malformed_and_growing_reply_never_returns_candidate() {
        let dir = test_scratch();
        let path = dir.join("reply.json");
        fs::write(&path, b"{\"schema\":\"3dp/1\",\"ok\":true,\"result\":{}}").unwrap();
        let mut work = generous_work();
        let e = decode_reply(&path, 512 * 1024, "source-box", &mut work).unwrap_err();
        assert_eq!(e.code, "edit_worker_malformed");
        assert_eq!(work.resident_bytes(), 0);
        let bytes = vec![b' '; 1025];
        fs::write(&path, &bytes).unwrap();
        let e = decode_reply(&path, 1024, "source-box", &mut work).unwrap_err();
        assert_eq!(e.code, "edit_worker_wire");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn executable(path: &Path, bytes: &[u8]) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn process_boundary_rejects_malformed_success_and_enforces_memory() {
        let dir = test_scratch();
        let request = dir.join("request.json");
        fs::write(&request, b"{}").unwrap();
        let script = dir.join("controlled-adverse");
        let reply = dir.join("bad-reply.json");
        executable(&script, b"#!/bin/sh\nprintf 'not-json'\n");
        let caps = Caps {
            child_bytes: MIN_CHILD_BYTES,
            wire_bytes: 1024 * 1024,
        };
        let mut child =
            OwnedChild::new(bounded_command(&script, &request, &reply, &dir, caps, 2000).unwrap())
                .unwrap();
        let mut work = generous_work();
        assert!(
            child
                .wait_bounded(&work, Instant::now(), 2000)
                .unwrap()
                .success()
        );
        assert_eq!(
            decode_reply(&reply, caps.wire_bytes, "source-box", &mut work)
                .unwrap_err()
                .code,
            "edit_worker_malformed"
        );

        // This controlled process allocates above its 64 MiB RLIMIT_AS. It is
        // an adverse enforcement test, never a stand-in for Boolean output.
        let memory_script = dir.join("controlled-memory");
        let memory_reply = dir.join("memory-reply.json");
        executable(
            &memory_script,
            b"#!/usr/bin/python3\na=bytearray(256*1024*1024)\nprint(len(a))\n",
        );
        let mut child = OwnedChild::new(
            bounded_command(&memory_script, &request, &memory_reply, &dir, caps, 2000).unwrap(),
        )
        .unwrap();
        assert!(
            !child
                .wait_bounded(&work, Instant::now(), 2000)
                .unwrap()
                .success()
        );
        let stderr = String::from_utf8(child.stderr_bytes().unwrap()).unwrap();
        assert!(stderr.contains("MemoryError"), "{stderr}");
        assert!(fs::metadata(&memory_reply).unwrap().len() < caps.wire_bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn running_owned_child_obeys_cancellation_and_deadline() {
        use std::os::unix::process::CommandExt;
        for deadline in [false, true] {
            let token = Arc::new(AtomicBool::new(false));
            let limits = EditLimits {
                max_elapsed_ms: if deadline { 30 } else { 2000 },
                cancellation: Some(token.clone()),
                ..EditLimits::default()
            };
            let work = Work::new(&limits).unwrap();
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg("sleep 5").stderr(Stdio::piped());
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            let mut owned = OwnedChild::new(command.spawn().unwrap()).unwrap();
            if !deadline {
                std::thread::sleep(Duration::from_millis(30));
                token.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let start = std::time::Instant::now();
            let e = owned.wait_bounded(&work, Instant::now(), 2000).unwrap_err();
            assert!(start.elapsed() < Duration::from_secs(2));
            assert_eq!(e.exit_code, if deadline { 2 } else { 130 });
            assert!(owned.reaped);
        }
    }

    #[cfg(unix)]
    #[test]
    fn shorter_kernel_wall_limit_kills_owned_child_before_parent_deadline() {
        use std::os::unix::process::CommandExt;
        let work = Work::new(&EditLimits {
            max_elapsed_ms: 2000,
            ..EditLimits::default()
        })
        .unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("sleep 5").stderr(Stdio::piped());
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let launched = Instant::now();
        let mut owned = OwnedChild::new(command.spawn().unwrap()).unwrap();
        let e = owned.wait_bounded(&work, launched, 30).unwrap_err();
        assert_eq!(e.code, "edit_worker_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("kernel_limits.max_elapsed_ms"));
        assert_eq!(e.exit_code, 2);
        assert!(launched.elapsed() < Duration::from_secs(1));
        assert!(
            work.remaining_ms() > 0,
            "parent deadline must remain unused"
        );
        assert!(owned.reaped);
    }

    #[test]
    fn capped_reader_refuses_extra_trailing_bytes() {
        let mut reader = CappedReader {
            inner: io::Cursor::new(b"{}x"),
            count: 0,
            cap: 2,
        };
        let result: Result<serde_json::Value, _> = serde_json::from_reader(&mut reader);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("wire byte limit"));
    }
}
