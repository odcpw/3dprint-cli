//! Scoped, read-only logical artifact resolution for relocated native replay.
//! Original paths remain part of every hash. While active, missing mappings
//! fail closed; the verifier never falls back to the generating host's files.
//! All admitted replay libraries perform their reads synchronously on this
//! thread. Callers must not send replay work to another thread while scoped.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};
#[derive(Clone, serde::Serialize)]
pub(crate) struct ReadBinding {
    pub identity: PathBuf,
    pub physical: PathBuf,
}
thread_local! { static SOURCES: RefCell<Option<BTreeMap<PathBuf, ReadBinding>>> = const { RefCell::new(None) }; }
pub(crate) fn normalized(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Resolve relative artifact references against their owning document before replay",
        ));
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Artifact escapes filesystem root",
                    ));
                }
            }
            _ => out.push(component.as_os_str()),
        }
    }
    Ok(out)
}
pub(crate) fn physical(path: &Path) -> io::Result<PathBuf> {
    SOURCES.with(|state| {
        let state = state.borrow();
        match state.as_ref() {
            None => Ok(path.to_path_buf()),
            Some(mapping) => {
                let logical = normalized(path)?;
                mapping
                    .get(&logical)
                    .map(|b| b.physical.clone())
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("Unarchived native source: {}", logical.display()),
                        )
                    })
            }
        }
    })
}
pub(crate) fn identity(path: &Path) -> io::Result<PathBuf> {
    SOURCES.with(|state| {
        if state.borrow().is_none() {
            path.canonicalize()
        } else {
            let logical = normalized(path)?;
            state
                .borrow()
                .as_ref()
                .unwrap()
                .get(&logical)
                .map(|b| b.identity.clone())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("Unarchived native source: {}", logical.display()),
                    )
                })
        }
    })
}
/// Keep the original workspace identity during archived replay. Freeze still
/// reopens every bound source through this resolver; the source workspace
/// directory itself is not an archived member and need not exist on this host.
pub(crate) fn workspace_identity(path: &Path) -> io::Result<PathBuf> {
    if SOURCES.with(|state| state.borrow().is_some()) {
        let logical = normalized(path)?;
        if logical != path {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Replay workspace must keep its frozen absolute spelling",
            ));
        }
        Ok(logical)
    } else {
        path.canonicalize()
    }
}
pub(crate) fn open(path: impl AsRef<Path>) -> io::Result<fs::File> {
    fs::File::open(physical(path.as_ref())?)
}
pub(crate) fn metadata(path: impl AsRef<Path>) -> io::Result<fs::Metadata> {
    fs::metadata(physical(path.as_ref())?)
}
/// Used by the archived-replay callbacks of test modules only.
#[cfg(test)]
pub(crate) fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    fs::read(physical(path.as_ref())?)
}
pub(crate) fn exists(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok()
}
pub(crate) fn is_file(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok_and(|m| m.is_file())
}
struct Scope;
impl Drop for Scope {
    fn drop(&mut self) {
        SOURCES.with(|state| {
            state.replace(None);
        });
    }
}
pub(crate) fn with_sources<T>(
    mapping: BTreeMap<PathBuf, ReadBinding>,
    action: impl FnOnce() -> T,
) -> io::Result<T> {
    SOURCES.with(|state| {
        let mut state = state.borrow_mut();
        if state.is_some() {
            return Err(io::Error::other(
                "Nested artifact resolver scope is forbidden",
            ));
        }
        *state = Some(mapping);
        Ok(())
    })?;
    let _scope = Scope;
    Ok(action())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archived_workspace_keeps_exact_identity_without_reopening_original_directory() {
        let absent = std::env::temp_dir().join(format!(
            "3dp-archived-workspace-{}-absent",
            std::process::id()
        ));
        assert_eq!(
            workspace_identity(&absent).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        with_sources(BTreeMap::new(), || {
            assert_eq!(workspace_identity(&absent).unwrap(), absent);
            assert!(workspace_identity(Path::new("relative-workspace")).is_err());
            assert!(workspace_identity(&absent.join("..").join("other")).is_err());
        })
        .unwrap();
        assert_eq!(
            workspace_identity(&absent).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
