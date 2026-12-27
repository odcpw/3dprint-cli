//! Bounded external-engine invocation. Engines stay external; their execution record is Rust-owned.

#[cfg(target_os = "linux")]
use crate::evidence::write_json;
use serde_json::Value;
#[cfg(target_os = "linux")]
use serde_json::json;
#[cfg(target_os = "linux")]
use std::fs::OpenOptions;
#[cfg(any(target_os = "linux", windows))]
use std::io;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;

#[derive(Debug, Clone)]
pub struct EngineFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl EngineFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    fn io(error: io::Error) -> Self {
        Self::new("os_error", error.to_string(), 2)
    }
}

#[cfg(target_os = "linux")]
pub fn available_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in job path"))?;
    let mut result = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), result.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let result = unsafe { result.assume_init() };
    Ok(result.f_bavail.saturating_mul(result.f_frsize))
}

#[cfg(windows)]
pub fn available_bytes(path: &Path) -> io::Result<u64> {
    windows::available_bytes(path)
}

#[cfg(target_os = "linux")]
fn executable_on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|directory| directory.join(name))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(target_os = "linux")]
fn run_linux(
    argv: &[String],
    directory: &Path,
    name: &str,
    timeout_s: u64,
    memory_gib: f64,
    runner: &Path,
) -> Result<Value, EngineFailure> {
    if available_bytes(directory).map_err(EngineFailure::io)? < 2 * 1024_u64.pow(3) {
        return Err(EngineFailure::new(
            "low_disk",
            "Less than 2 GiB free on the job volume.",
            3,
        ));
    }
    let unit = format!("3dp-{}", uuid::Uuid::new_v4().simple());
    let log = directory.join(format!("{name}.log"));
    let stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&log)
        .map_err(EngineFailure::io)?;
    let stderr = stream.try_clone().map_err(EngineFailure::io)?;
    let command = [
        "--user".to_owned(),
        "--wait".to_owned(),
        "--pipe".to_owned(),
        "--collect".to_owned(),
        "--unit".to_owned(),
        unit.clone(),
        "-p".to_owned(),
        format!("MemoryMax={memory_gib}G"),
        "-p".to_owned(),
        "MemorySwapMax=0".to_owned(),
        "-p".to_owned(),
        format!("RuntimeMaxSec={timeout_s}"),
        "-p".to_owned(),
        "LimitCORE=0".to_owned(),
        "-p".to_owned(),
        "TasksMax=128".to_owned(),
        "env".to_owned(),
        "LIBGL_ALWAYS_SOFTWARE=1".to_owned(),
    ];
    let started = Instant::now();
    let mut process = Command::new(runner);
    process
        .args(command)
        .args(argv)
        .current_dir(directory)
        .stdout(Stdio::from(stream))
        .stderr(Stdio::from(stderr));
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    unsafe {
        process.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = process.spawn().map_err(EngineFailure::io)?;
    let deadline = Instant::now() + Duration::from_secs(timeout_s.saturating_add(20));
    let (code, timed_out) = loop {
        if let Some(status) = child.try_wait().map_err(EngineFailure::io)? {
            break (
                status.code().unwrap_or(-status.signal().unwrap_or(0)),
                false,
            );
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = Command::new("systemctl")
                .args(["--user", "stop", &unit])
                .output();
            break (124, true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let seconds = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    let record = json!({
        "argv":argv,"exit_code":code,"log":log,"seconds":seconds,
        "limits":{"memory_gib":memory_gib,"timeout_s":timeout_s,"swap":false},
        "timed_out":timed_out
    });
    write_json(&directory.join(format!("{name}-execution.json")), &record)
        .map_err(EngineFailure::io)?;
    Ok(record)
}

/// Execute an engine in a Linux systemd scope or Windows Job Object.
pub fn run_engine(
    argv: &[String],
    directory: &Path,
    name: &str,
    timeout_s: u64,
    memory_gib: f64,
) -> Result<Value, EngineFailure> {
    #[cfg(target_os = "linux")]
    {
        let runner = executable_on_path("systemd-run").ok_or_else(|| {
            EngineFailure::new(
                "missing_runtime",
                "This runner requires systemd-run on Linux.",
                3,
            )
        })?;
        run_linux(argv, directory, name, timeout_s, memory_gib, &runner)
    }
    #[cfg(windows)]
    {
        windows::run_engine_windows(argv, directory, name, timeout_s, memory_gib)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (argv, directory, name, timeout_s, memory_gib);
        Err(EngineFailure::new(
            "missing_runtime",
            "Bounded engine execution is not ported on this host.",
            3,
        ))
    }
}

pub fn require_engine(record: &Value, allowed: &[i32]) -> Result<(), EngineFailure> {
    let code = record["exit_code"].as_i64().unwrap_or(4) as i32;
    if allowed.contains(&code) {
        return Ok(());
    }
    Err(EngineFailure::new(
        "engine_failed",
        format!(
            "Engine exited {code}; see {}",
            record["log"].as_str().unwrap_or("<missing log>")
        ),
        4,
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn controlled_runner_logs_records_and_never_overwrites() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("3dp-rs-engine-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let fake = root.join("systemd-run");
        std::fs::write(
            &fake,
            b"#!/bin/sh\nwhile [ \"$1\" != env ]; do shift; done\nshift\nexec env \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let argv = vec!["/bin/echo".to_owned(), "safe fixture".to_owned()];
        let result = run_linux(&argv, &root, "fixture", 5, 1.0, &fake).unwrap();
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["timed_out"], false);
        assert_eq!(result["limits"]["memory_gib"], 1.0);
        assert_eq!(
            std::fs::read_to_string(root.join("fixture.log")).unwrap(),
            "safe fixture\n"
        );
        assert!(require_engine(&result, &[0]).is_ok());
        assert_eq!(
            run_linux(&argv, &root, "fixture", 5, 1.0, &fake)
                .err()
                .unwrap()
                .exit_code,
            2
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
