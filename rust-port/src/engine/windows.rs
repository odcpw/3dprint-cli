//! Windows engine scopes use a Job Object, with a retained execution record.

use super::EngineFailure;
use crate::evidence::write_json;
use serde_json::{Value, json};
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};

struct JobObject {
    handle: HANDLE,
    error: Option<String>,
}

impl JobObject {
    fn new(memory_gib: f64) -> Self {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Self {
                handle,
                error: Some(io::Error::last_os_error().to_string()),
            };
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_JOB_MEMORY
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        limits.BasicLimitInformation.ActiveProcessLimit = 128;
        limits.JobMemoryLimit = (memory_gib * 1024_f64.powi(3)) as usize;
        let accepted = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast::<c_void>(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        Self {
            handle,
            error: (accepted == 0).then(|| io::Error::last_os_error().to_string()),
        }
    }

    fn assign(&mut self, process: &std::process::Child) -> bool {
        if self.error.is_some() {
            return false;
        }
        let accepted = unsafe { AssignProcessToJobObject(self.handle, process.as_raw_handle()) };
        if accepted == 0 {
            self.error = Some(io::Error::last_os_error().to_string());
            return false;
        }
        true
    }

    fn terminate(&self, code: u32) {
        if !self.handle.is_null() && self.error.is_none() {
            unsafe { TerminateJobObject(self.handle, code) };
        }
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

pub(super) fn available_bytes(directory: &Path) -> io::Result<u64> {
    let wide: Vec<u16> = directory
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0_u64;
    let accepted = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if accepted == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

fn split_env_prefix(argv: &[String]) -> (Vec<(String, String)>, &[String]) {
    let mut overrides = Vec::new();
    if argv.first().is_none_or(|first| first != "env") {
        return (overrides, argv);
    }
    let mut index = 1;
    while let Some(value) = argv.get(index) {
        if value.starts_with('-') {
            break;
        }
        let Some((key, value)) = value.split_once('=') else {
            break;
        };
        overrides.push((key.to_owned(), value.to_owned()));
        index += 1;
    }
    (overrides, &argv[index..])
}

pub(super) fn run_engine_windows(
    argv: &[String],
    directory: &Path,
    name: &str,
    timeout_s: u64,
    memory_gib: f64,
) -> Result<Value, EngineFailure> {
    if available_bytes(directory).map_err(EngineFailure::io)? < 2 * 1024_u64.pow(3) {
        return Err(EngineFailure::new(
            "low_disk",
            "Less than 2 GiB free on the job volume.",
            3,
        ));
    }
    let (overrides, command) = split_env_prefix(argv);
    let executable = command
        .first()
        .ok_or_else(|| EngineFailure::new("invalid_arguments", "Engine command is empty.", 2))?;
    let mut job = JobObject::new(memory_gib);
    if let Some(reason) = &job.error {
        return Err(EngineFailure::new(
            "limits_unavailable",
            format!("Windows Job Object limits could not be established: {reason}"),
            3,
        ));
    }
    let log = directory.join(format!("{name}.log"));
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&log)
        .map_err(EngineFailure::io)?;
    let stderr = stream.try_clone().map_err(EngineFailure::io)?;
    let started = Instant::now();
    let mut child_command = Command::new(executable);
    child_command
        .args(&command[1..])
        .current_dir(directory)
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .envs(overrides)
        .stdout(Stdio::from(stream.try_clone().map_err(EngineFailure::io)?))
        .stderr(Stdio::from(stderr));
    let mut timed_out = false;
    let exit_code = match child_command.spawn() {
        Ok(mut child) => {
            if !job.assign(&child) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(EngineFailure::new(
                    "limits_unavailable",
                    format!(
                        "Windows Job Object could not own the engine: {}",
                        job.error.as_deref().unwrap_or("unknown error")
                    ),
                    3,
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(timeout_s);
            loop {
                if let Some(status) = child.try_wait().map_err(EngineFailure::io)? {
                    break status.code().unwrap_or(4);
                }
                if Instant::now() >= deadline {
                    job.terminate(124);
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break 124;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            writeln!(stream, "{error}").map_err(EngineFailure::io)?;
            127
        }
        Err(error) => return Err(EngineFailure::io(error)),
    };
    let limits = json!({
        "memory_gib":memory_gib,
        "timeout_s":timeout_s,
        "swap":false,
        "runner":"windows_job_object",
        "enforced":true
    });
    let seconds = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    let record = json!({
        "argv":argv,
        "exit_code":exit_code,
        "log":log,
        "seconds":seconds,
        "limits":limits,
        "timed_out":timed_out
    });
    write_json(&directory.join(format!("{name}-execution.json")), &record)
        .map_err(EngineFailure::io)?;
    Ok(record)
}
