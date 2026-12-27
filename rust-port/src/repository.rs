//! Resolve shipped repository assets from the running checkout, not the build host.

use std::env;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct RepositoryFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn is_root(path: &Path) -> bool {
    path.join("profiles/thresholds-default.toml").is_file() && path.join("plugin/skills").is_dir()
}

pub fn find_from(directory: &Path) -> Option<PathBuf> {
    directory
        .ancestors()
        .find(|path| is_root(path))
        .map(Path::to_path_buf)
}

pub fn root() -> Result<PathBuf, RepositoryFailure> {
    if let Some(override_path) = env::var_os("THREEDP_ROOT").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(override_path);
        if !is_root(&path) {
            return Err(RepositoryFailure {
                code: "environment_unavailable",
                message: format!(
                    "THREEDP_ROOT does not contain the 3dp profiles and plugin skills: {}",
                    path.display()
                ),
                exit_code: 3,
            });
        }
        return path.canonicalize().map_err(|error| RepositoryFailure {
            code: "environment_unavailable",
            message: format!("Cannot resolve THREEDP_ROOT {}: {error}", path.display()),
            exit_code: 3,
        });
    }
    if let Ok(executable) = env::current_exe()
        && let Some(directory) = executable.parent()
        && let Some(root) = find_from(directory)
    {
        return Ok(root);
    }
    if let Ok(directory) = env::current_dir()
        && let Some(root) = find_from(&directory)
    {
        return Ok(root);
    }
    Err(RepositoryFailure {
        code: "environment_unavailable",
        message: "Cannot find 3dp repository assets beside the executable or current directory; set THREEDP_ROOT to the checkout.".to_owned(),
        exit_code: 3,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_nested_binary_without_build_machine_path() {
        let fixture = env::temp_dir().join(format!("3dp-rs-repo-{}", uuid::Uuid::new_v4()));
        let binary_dir = fixture.join("rust-port/target/debug");
        std::fs::create_dir_all(fixture.join("profiles")).unwrap();
        std::fs::create_dir_all(fixture.join("plugin/skills")).unwrap();
        std::fs::create_dir_all(&binary_dir).unwrap();
        std::fs::write(fixture.join("profiles/thresholds-default.toml"), b"fixture").unwrap();
        assert_eq!(find_from(&binary_dir), Some(fixture.clone()));
        assert_eq!(
            find_from(&fixture.parent().unwrap().join("elsewhere")),
            None
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }
}
