//! Keep private job data out of paths Git would normally stage.
use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
};

pub(crate) fn check(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent)?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Output must name a new directory",
        )
    })?;
    let output = parent.join(name);
    if let Some(root) = parent.ancestors().find(|p| p.join(".git").exists()) {
        let status = Command::new("git")
            .args(["check-ignore", "-q", "--"])
            .arg(output.join(".3dp-private-output-check"))
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !status.is_ok_and(|s| s.success()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Private outputs must be outside Git worktrees or in a Git-ignored directory",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permits_external_and_ignored_outputs_but_not_stageable_outputs() {
        let dir = std::env::temp_dir().join(format!("3dp-privacy-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        assert!(check(&dir.join("external")).is_ok());
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&dir)
                .status()
                .unwrap()
                .success()
        );
        fs::write(dir.join(".gitignore"), "private/\n").unwrap();
        assert!(check(&dir.join("private")).is_ok());
        assert_eq!(
            check(&dir.join("would-be-staged")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
