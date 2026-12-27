//! Profile-backed engine and interpreter lookup; never executes a candidate.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

const SCHEMA: &str = "3dp/machine/1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineFailure {
    pub code: &'static str,
    pub exit_code: i32,
    pub message: String,
    pub hint: String,
    pub field: String,
}

impl MachineFailure {
    fn unavailable(message: String, hint: String, field: String) -> Self {
        Self {
            code: "environment_unavailable",
            exit_code: 3,
            message,
            hint,
            field,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MachineContext {
    pub profile_dir: PathBuf,
    pub system_hostname: String,
    pub environment: HashMap<String, String>,
}

impl MachineContext {
    pub fn from_process(repo_root: &Path) -> Self {
        let system_hostname = hostname::get()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unknown".to_owned());
        Self {
            profile_dir: repo_root.join("profiles/machines"),
            system_hostname,
            environment: std::env::vars().collect(),
        }
    }

    fn env(&self, name: &str) -> Option<&str> {
        self.environment.get(name).map(String::as_str)
    }

    pub fn hostname(&self) -> String {
        self.env("THREEDP_MACHINE")
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.system_hostname.split('.').next().unwrap_or("unknown"))
            .to_owned()
    }

    pub fn profile_path(&self, host: Option<&str>) -> PathBuf {
        if host.is_none()
            && let Some(override_path) = self
                .env("THREEDP_MACHINE_PROFILE")
                .filter(|v| !v.is_empty())
        {
            return self.expand_user(override_path);
        }
        // A portable checkout can be configured without a hostname-specific file.
        if host.is_none() {
            let local = self
                .profile_dir
                .parent()
                .and_then(Path::parent)
                .unwrap_or(&self.profile_dir)
                .join(".local/machine.toml");
            // A broken private link is a selected but unavailable configuration.
            // Falling through could silently select a different machine.
            if local.exists() || local.is_symlink() {
                return local;
            }
        }
        self.profile_dir
            .join(format!("{}.toml", host.unwrap_or(&self.hostname())))
    }

    pub fn known_hosts(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.profile_dir) else {
            return Vec::new();
        };
        let mut hosts: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension().is_some_and(|ext| ext == "toml"))
                    .then(|| path.file_stem()?.to_str().map(str::to_owned))
                    .flatten()
            })
            .collect();
        hosts.sort();
        hosts
    }

    pub fn load(&self, host: Option<&str>) -> Result<Value, MachineFailure> {
        let path = self.profile_path(host);
        let text = fs::read_to_string(&path).map_err(|error| {
            if path.is_symlink() {
                return MachineFailure::unavailable(
                    format!("The machine profile link {} cannot be read: {error}", path.display()),
                    "Preserve the symlink. Restore access to its target or set THREEDP_MACHINE_PROFILE to an existing profile. Do not run setup over the link.".into(),
                    path.display().to_string(),
                );
            }
            if host.is_none() && self.env("THREEDP_MACHINE_PROFILE").is_some_and(|v| !v.is_empty()) {
                return MachineFailure::unavailable(
                    format!("THREEDP_MACHINE_PROFILE selects {} but it cannot be read: {error}", path.display()),
                    "Correct the override or unset it to check the local profile.".into(),
                    path.display().to_string(),
                );
            }
            let known = self.known_hosts();
            let known = if known.is_empty() { "no host".to_owned() } else { known.join(", ") };
            MachineFailure::unavailable(
                format!("This machine has no profile: {} does not exist (host '{}'; profiles exist for {known}).", path.display(), host.unwrap_or(&self.hostname())),
                format!("Run python3 configure.py to create .local/machine.toml, or set THREEDP_MACHINE_PROFILE to an existing profile. ({error})"),
                path.display().to_string(),
            )
        })?;
        let data: Value = toml::from_str(&text).map_err(|error| {
            MachineFailure::unavailable(
                format!(
                    "Machine profile {} is not valid TOML: {error}",
                    path.display()
                ),
                format!(
                    "Fix the syntax in {}; it is the only place 3dp reads engine paths from.",
                    path.display()
                ),
                path.display().to_string(),
            )
        })?;
        if data.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
            return Err(MachineFailure::unavailable(
                format!(
                    "Machine profile {} declares schema {:?}, not {SCHEMA:?}.",
                    path.display(),
                    data.get("schema").and_then(Value::as_str)
                ),
                format!(
                    "Set schema = \"{SCHEMA}\" in {}; see docs/SETUP.md or run python3 configure.py for a local profile.",
                    path.display()
                ),
                path.display().to_string(),
            ));
        }
        if host.is_none()
            && self.env("THREEDP_MACHINE_PROFILE").is_none_or(str::is_empty)
            && let Some(declared) = data.get("host").and_then(Value::as_str)
            && declared != "local" && declared != self.hostname()
        {
            return Err(MachineFailure::unavailable(
                format!("{} declares host {declared:?}, but the selected machine is {:?}.", path.display(), self.hostname()),
                "Check the local profile target. Select a verified profile explicitly with THREEDP_MACHINE_PROFILE.".into(),
                path.display().to_string(),
            ));
        }
        Ok(data)
    }

    fn entry(
        &self,
        kind: &str,
        name: &str,
        host: Option<&str>,
    ) -> Result<Option<Value>, MachineFailure> {
        let data = self.load(host)?;
        Ok(data
            .get(kind)
            .and_then(|table| table.get(name))
            .filter(|entry| entry.is_table())
            .cloned())
    }

    pub fn candidates(
        &self,
        kind: &str,
        name: &str,
        host: Option<&str>,
    ) -> Result<(Vec<String>, String), MachineFailure> {
        let Some((prefix, _noun)) = kind_info(kind) else {
            return Err(MachineFailure::unavailable(
                format!("Unknown machine entry kind: {kind}"),
                "Use interpreters, engines or resources.".to_owned(),
                kind.to_owned(),
            ));
        };
        let override_name = format!("{prefix}{}", name.to_uppercase());
        if let Some(value) = self.env(&override_name).filter(|v| !v.is_empty()) {
            return Ok((vec![value.to_owned()], override_name));
        }
        let entry = self.entry(kind, name, host)?;
        let paths = entry
            .as_ref()
            .and_then(|v| v.get("paths"))
            .and_then(Value::as_array)
            .map(|array| {
                array
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok((paths, self.profile_path(host).display().to_string()))
    }

    fn expand_user(&self, value: &str) -> PathBuf {
        if (value == "~" || value.starts_with("~/"))
            && let Some(home) = self.env(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        {
            return PathBuf::from(home).join(value.trim_start_matches('~').trim_start_matches('/'));
        }
        PathBuf::from(value)
    }

    pub fn present(&self, candidate: &str) -> Option<PathBuf> {
        if candidate.contains('/')
            || candidate.contains('\\')
            || candidate.as_bytes().get(1) == Some(&b':')
        {
            let path = self.expand_user(candidate);
            return path.exists().then_some(path);
        }
        let path = self.env("PATH")?;
        for directory in std::env::split_paths(path) {
            let candidate_path = directory.join(candidate);
            if is_executable(&candidate_path) {
                return Some(candidate_path);
            }
            #[cfg(windows)]
            for extension in self
                .env("PATHEXT")
                .unwrap_or(".COM;.EXE;.BAT;.CMD")
                .split(';')
            {
                let candidate_path = directory.join(format!("{candidate}{extension}"));
                if is_executable(&candidate_path) {
                    return Some(candidate_path);
                }
            }
        }
        None
    }

    pub fn elsewhere(&self, kind: &str, name: &str) -> Vec<(String, String)> {
        let here = self.hostname();
        let mut found = Vec::new();
        for host in self.known_hosts() {
            if host == here {
                continue;
            }
            if let Ok(Some(entry)) = self.entry(kind, name, Some(&host))
                && let Some(paths) = entry.get("paths").and_then(Value::as_array)
            {
                for path in paths.iter().filter_map(Value::as_str) {
                    found.push((host.clone(), path.to_owned()));
                }
            }
        }
        found
    }

    pub fn describe_missing(
        &self,
        kind: &str,
        name: &str,
        host: Option<&str>,
    ) -> Result<String, MachineFailure> {
        let (tried, source) = self.candidates(kind, name, host)?;
        let noun = kind_info(kind).map(|(_, noun)| noun).unwrap_or("entry");
        let where_host = host.map(str::to_owned).unwrap_or_else(|| self.hostname());
        if source.starts_with("THREEDP_") && !tried.is_empty() {
            return Ok(format!(
                "{source} names {} as the {noun} for '{name}' and it does not exist on {where_host}.",
                tried[0]
            ));
        }
        if !tried.is_empty() {
            return Ok(format!(
                "No {noun} for '{name}' on {where_host}: {source} declares it at {} and none of those exist here.",
                tried.join(", ")
            ));
        }
        let other = self.elsewhere(kind, name);
        let known = if other.is_empty() {
            format!(
                "no profile in {} declares it either",
                self.profile_dir.display()
            )
        } else {
            other
                .iter()
                .map(|(host, path)| format!("the {host} profile declares it at {path}"))
                .collect::<Vec<_>>()
                .join("; ")
        };
        Ok(format!(
            "{source} declares no {noun} named '{name}' — {known}."
        ))
    }

    pub fn missing_hint(
        &self,
        kind: &str,
        name: &str,
        host: Option<&str>,
    ) -> Result<String, MachineFailure> {
        let (_tried, source) = self.candidates(kind, name, host)?;
        if source.starts_with("THREEDP_") {
            return Ok(format!(
                "Point {source} at a path that exists, or unset it to use {}.",
                self.profile_path(host).display()
            ));
        }
        let other = self.elsewhere(kind, name);
        if !other.is_empty() {
            let mut hosts: Vec<String> = other.into_iter().map(|(host, _)| host).collect();
            hosts.sort();
            hosts.dedup();
            return Ok(format!(
                "Run this on {}, which the repo says has it, or install it here and add its path to [{kind}.{name}] in {source}.",
                hosts.join(", ")
            ));
        }
        Ok(format!(
            "Install it, then declare it as [{kind}.{name}] paths = [\"…\"] in {source}. Nothing in 3dp reads an engine path from anywhere else."
        ))
    }

    pub fn resolve(
        &self,
        kind: &str,
        name: &str,
        host: Option<&str>,
        required: bool,
    ) -> Result<Option<PathBuf>, MachineFailure> {
        let (tried, _source) = self.candidates(kind, name, host)?;
        for candidate in tried {
            if let Some(found) = self.present(&candidate) {
                return Ok(Some(found));
            }
        }
        if !required {
            return Ok(None);
        }
        Err(MachineFailure::unavailable(
            self.describe_missing(kind, name, host)?,
            self.missing_hint(kind, name, host)?,
            format!("{kind}.{name}"),
        ))
    }

    pub fn project_base(&self) -> PathBuf {
        if let Some(value) = self.env("THREEDP_PROJECT_BASE").filter(|v| !v.is_empty()) {
            return PathBuf::from(value);
        }
        if let Ok(Some(entry)) = self.entry("resources", "project_base", None)
            && let Some(path) = entry
                .get("paths")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
        {
            return self.expand_user(path);
        }
        self.env(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join("Projects/print"))
            .unwrap_or_else(|| PathBuf::from("projects"))
    }
}

fn kind_info(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "interpreters" => Some(("THREEDP_INTERPRETER_", "interpreter")),
        "engines" => Some(("THREEDP_ENGINE_", "engine")),
        "resources" => Some(("THREEDP_RESOURCE_", "resource")),
        _ => None,
    }
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        metadata.is_file()
    }
}
