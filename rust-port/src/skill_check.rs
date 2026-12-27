//! Public skill-check verb backed by the native, read-only structural checker.

use crate::{repository, skillcheck_native};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

#[derive(Debug)]
pub struct SkillFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

fn failure(code: &'static str, message: impl Into<String>, exit_code: i32) -> SkillFailure {
    SkillFailure {
        code,
        message: message.into(),
        exit_code,
    }
}

pub struct CheckResult {
    pub payload: Value,
    pub failed: Vec<String>,
}

pub fn check(
    directories: &[PathBuf],
    every: bool,
    strict: bool,
) -> Result<CheckResult, SkillFailure> {
    let root = repository::root().map_err(|e| failure(e.code, e.message, e.exit_code))?;
    let shared = std::env::var_os("THREEDP_SHARED")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("plugin/skills/_shared"));
    let clause = shared.join("references/safety-clause.md");
    if !clause.is_file() {
        return Err(failure(
            "missing_checker",
            format!("The shared skill rules are not at {}.", clause.display()),
            3,
        ));
    }
    if every && !directories.is_empty() {
        return Err(failure(
            "conflicting_arguments",
            "Give directories or --all, not both.",
            2,
        ));
    }
    let targets: Vec<PathBuf> = if every {
        let tree = shared
            .parent()
            .ok_or_else(|| failure("no_skills", "The shared skills directory has no parent.", 3))?;
        let mut found: Vec<_> = fs::read_dir(tree)
            .map_err(|e| failure("no_skills", e.to_string(), 3))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.join("SKILL.md").is_file())
            .collect();
        found.sort();
        if found.is_empty() {
            return Err(failure(
                "no_skills",
                format!("No directory under {} has a SKILL.md.", tree.display()),
                3,
            ));
        }
        found
    } else if directories.is_empty() {
        return Err(failure(
            "missing_argument",
            "Name at least one skill directory, or pass --all.",
            2,
        ));
    } else {
        for path in directories {
            if !path.is_dir() {
                return Err(failure(
                    "missing_file",
                    format!("Not a directory: {}", path.display()),
                    2,
                ));
            }
        }
        directories.to_vec()
    };
    let mut reports = Vec::new();
    for target in targets {
        let resolved = target.canonicalize().unwrap_or(target);
        let findings = skillcheck_native::check_skill(&root, &resolved, strict);
        let errors = findings.iter().filter(|f| f.level == "error").count();
        let warnings = findings.len() - errors;
        reports.push(json!({"skill":resolved,"ok":errors==0,"counts":{"error":errors,"warning":warnings},"findings":findings}));
    }
    let failed: Vec<_> = reports
        .iter()
        .filter(|r| r["ok"] == false)
        .filter_map(|r| r["skill"].as_str().map(str::to_owned))
        .collect();
    let errors: usize = reports
        .iter()
        .map(|r| r["counts"]["error"].as_u64().unwrap_or(0) as usize)
        .sum();
    let warnings: usize = reports
        .iter()
        .map(|r| r["counts"]["warning"].as_u64().unwrap_or(0) as usize)
        .sum();
    Ok(CheckResult {
        payload: json!({"checker":"native-rust","strict":strict,"skills":reports,"counts":{"error":errors,"warning":warnings,"skills":reports.len(),"failed":failed.len()}}),
        failed,
    })
}
