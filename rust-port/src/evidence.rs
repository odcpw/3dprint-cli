use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PENDING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: PathBuf,
    pub sha256: String,
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn digest(path: &Path) -> io::Result<String> {
    let mut source = crate::native_slice::resolver::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = [0_u8; 1024 * 1024];
    loop {
        let read = source.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn digest_bytes(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

/// Build-independent identity of one native stage: the crate version and the
/// stage's name, nothing else. Stage products and sealed packages used to embed
/// a digest of their own source text, so a comment added anywhere in a stage
/// changed every product hash, every fill path id and every package manifest,
/// and no archived package was replayable by a later build. Identity is now the
/// released crate version plus the hashes of the actual inputs each product
/// already carries; sealed packages still verify by member hash.
pub fn implementation_identity(stage: &str) -> String {
    digest_bytes(format!("threedp-rs/{}/{stage}", env!("CARGO_PKG_VERSION")).as_bytes())
}

/// Match the reference's nonempty regular-file requirement.
pub fn artifact(path: &Path) -> io::Result<Artifact> {
    let resolved = crate::native_slice::resolver::identity(path)?;
    let metadata = crate::native_slice::resolver::metadata(&resolved)?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing_artifact",
        ));
    }
    Ok(Artifact {
        sha256: digest(&resolved)?,
        path: resolved,
    })
}

pub fn verify(item: &Artifact) -> io::Result<PathBuf> {
    if !crate::native_slice::resolver::is_file(&item.path) || digest(&item.path)? != item.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "artifact_changed",
        ));
    }
    Ok(item.path.clone())
}

#[cfg(target_os = "linux")]
pub(crate) fn publish_no_replace(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in source path"))?;
    let to = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in destination path"))?;
    // The reference's Linux publication primitive is renameat2 with NOREPLACE.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn publish_no_replace(source: &Path, destination: &Path) -> io::Result<()> {
    // Windows rename without MOVEFILE_REPLACE_EXISTING refuses an existing file.
    std::fs::rename(source, destination)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn publish_no_replace(_source: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace publish unavailable",
    ))
}

/// Serialize and publish a JSON record atomically without overwriting evidence.
pub fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let bytes = python_json_pretty(value).map_err(io::Error::other)?;
    let mut bytes = bytes.into_bytes();
    bytes.push(b'\n');
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name")
    })?;
    let instant = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let sequence = PENDING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let pending = parent.join(format!(
        ".{}.{}-{}-{sequence}.pending",
        name.to_string_lossy(),
        std::process::id(),
        instant
    ));
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    stream.write_all(&bytes)?;
    stream.sync_all()?;
    drop(stream);
    publish_no_replace(&pending, path)?;
    #[cfg(target_os = "linux")]
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Python's json.dumps(value, indent=2) with ensure_ascii=True and no trailing newline.
pub fn python_json_pretty(value: &Value) -> serde_json::Result<String> {
    let formatted = serde_json::to_string_pretty(value)?;
    let mut bytes = String::with_capacity(formatted.len());
    // Python json.dumps(..., indent=2) defaults to ensure_ascii=True.
    for character in formatted.chars() {
        if character.is_ascii() {
            bytes.push(character);
        } else {
            let code = character as u32;
            if code <= 0xffff {
                bytes.push_str(&format!("\\u{code:04x}"));
            } else {
                let scalar = code - 0x10000;
                bytes.push_str(&format!(
                    "\\u{:04x}\\u{:04x}",
                    0xd800 + (scalar >> 10),
                    0xdc00 + (scalar & 0x3ff)
                ));
            }
        }
    }
    Ok(bytes)
}

/// One nonblocking writer per job, interoperable with Python's fcntl.flock.
pub struct JobLock {
    file: File,
}

impl JobLock {
    pub fn acquire(root: &Path) -> io::Result<Self> {
        Self::acquire_named(root, ".lock")
    }

    pub fn acquire_named(root: &Path, name: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(name))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let error = io::Error::last_os_error();
                return Err(if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!("Another operation owns {}", root.display()),
                    )
                } else {
                    error
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::LockFile;
            let acquired = unsafe { LockFile(file.as_raw_handle(), 0, 0, 1, 0) };
            if acquired == 0 {
                let error = io::Error::last_os_error();
                return Err(if matches!(error.raw_os_error(), Some(32 | 33)) {
                    io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!("Another operation owns {}", root.display()),
                    )
                } else {
                    error
                });
            }
        }
        #[cfg(not(any(unix, windows)))]
        compile_error!("job locking requires Unix flock or Windows LockFile");
        Ok(Self { file })
    }
}

impl Drop for JobLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::UnlockFile;
            unsafe { UnlockFile(self.file.as_raw_handle(), 0, 0, 1, 0) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct AttemptFailure {
    pub code: String,
    pub message: String,
}

impl AttemptFailure {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// An append-only evidence attempt. The caller holds JobLock around begin and run.
pub struct Attempt {
    pub path: PathBuf,
    pub record: Value,
    finished: bool,
}

impl Attempt {
    pub fn begin(root: &Path, command: &str, parameters: Value) -> io::Result<Self> {
        let parent = root.join("attempts");
        std::fs::create_dir_all(&parent)?;
        let mut number = 0_u32;
        for entry in std::fs::read_dir(&parent)? {
            let path = entry?.path();
            if path.is_dir() {
                let name = path.file_name().unwrap_or_else(|| OsStr::new(""));
                let head = name.to_string_lossy();
                if let Some(prefix) = head.split('-').next()
                    && let Ok(found) = prefix.parse::<u32>()
                {
                    number = number.max(found);
                }
            }
        }
        let name = format!("{:04}-{command}", number + 1);
        let path = parent.join(&name);
        std::fs::create_dir(&path)?;
        let job_spec = artifact(&root.join("job.json"))?;
        let record = json!({
            "schema":"3dp/attempt/1",
            "attempt":name,
            "command":command,
            "parameters":parameters,
            "ok":false,
            "state":"running",
            "job_spec":job_spec,
        });
        write_json(&path.join("start.json"), &record)?;
        Ok(Self {
            path,
            record,
            finished: false,
        })
    }

    pub fn run<T>(
        mut self,
        action: impl FnOnce(&Path, &mut Value) -> Result<T, AttemptFailure>,
    ) -> Result<T, AttemptFailure> {
        let result = action(&self.path, &mut self.record);
        match &result {
            Ok(_) => {
                self.record["state"] = json!(if self.record["ok"] == true {
                    "completed"
                } else {
                    "needs_attention"
                })
            }
            Err(error) => {
                self.record["state"] = json!("failed");
                self.record["error"] = json!({"code":error.code,"message":error.message});
            }
        }
        let write = write_json(&self.path.join("result.json"), &self.record);
        self.finished = true;
        if let Err(error) = write {
            return Err(AttemptFailure::new("os_error", error.to_string()));
        }
        result
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.finished {
            self.record["state"] = json!("failed");
            self.record["error"] =
                json!({"code":"abandoned_attempt","message":"Attempt dropped before completion"});
            let _ = write_json(&self.path.join("result.json"), &self.record);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sha256_matches_known_bytes() {
        let path = std::env::temp_dir().join(format!("3dp-rs-digest-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let found = artifact(&path).unwrap();
        assert_eq!(
            found.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(verify(&found).unwrap(), path);
        std::fs::write(&path, b"changed").unwrap();
        assert!(verify(&found).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn json_publication_never_overwrites() {
        let root = std::env::temp_dir().join(format!("3dp-rs-publish-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("record.json");
        write_json(&path, &json!({"one": 1})).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(write_json(&path, &json!({"two": 2})).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lock_refuses_second_writer_and_attempts_are_append_only() {
        let root = std::env::temp_dir().join(format!(
            "3dp-rs-attempt-{}-{}",
            std::process::id(),
            PENDING_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("job.json"), b"{\"schema\":\"3dp/job/1\"}\n").unwrap();
        let lock = JobLock::acquire(&root).unwrap();
        assert_eq!(
            JobLock::acquire(&root).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        let first = Attempt::begin(&root, "inspect", json!({"mesh":"part.stl"})).unwrap();
        let first_path = first.path.clone();
        let success = first.run(|_, record| {
            record["ok"] = json!(true);
            Ok::<_, AttemptFailure>(())
        });
        assert!(success.is_ok());
        let start: Value =
            serde_json::from_slice(&std::fs::read(first_path.join("start.json")).unwrap()).unwrap();
        let result: Value =
            serde_json::from_slice(&std::fs::read(first_path.join("result.json")).unwrap())
                .unwrap();
        assert_eq!(start["state"], "running");
        assert_eq!(result["state"], "completed");
        assert_eq!(result["job_spec"], start["job_spec"]);
        let second = Attempt::begin(&root, "inspect", json!({})).unwrap();
        let second_path = second.path.clone();
        let failed =
            second.run(|_, _| Err::<(), _>(AttemptFailure::new("engine_failed", "test failure")));
        assert_eq!(failed.err().unwrap().code, "engine_failed");
        let result: Value =
            serde_json::from_slice(&std::fs::read(second_path.join("result.json")).unwrap())
                .unwrap();
        assert_eq!(result["state"], "failed");
        assert_eq!(result["error"]["code"], "engine_failed");
        assert!(first_path.ends_with("0001-inspect"));
        assert!(second_path.ends_with("0002-inspect"));
        drop(lock);
        assert!(JobLock::acquire(&root).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
}
