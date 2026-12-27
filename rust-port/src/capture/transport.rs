//! Transfer immutable capture packages to the NUC using the installed SSH tools.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde_json::{Value, json};
use uuid::Uuid;

use super::store::Store;
use super::{CaptureError, Result, io_error};

/// Relative to the remote SSH user's home; no local account name is embedded.
pub const NUC_ROOT: &str = "print-observations/q2";

fn command(program: &str, args: &[String]) -> Result<std::process::Output> {
    Command::new(program).args(args).output().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            CaptureError::new(
                "missing_capture_transport",
                format!("Install {program} to send a capture package."),
                3,
            )
        } else {
            io_error(error)
        }
    })
}

fn ssh(host: &str, remote: &str) -> Result<std::process::Output> {
    command(
        "ssh",
        &[
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ConnectTimeout=10".into(),
            "-o".into(),
            "ServerAliveInterval=10".into(),
            "-o".into(),
            "ServerAliveCountMax=30".into(),
            "--".into(),
            host.into(),
            remote.into(),
        ],
    )
}

pub fn send(
    source: &Path,
    context: &Path,
    assets: &[PathBuf],
    prediction: Option<&Path>,
    host: &str,
) -> Result<Value> {
    let host_rule = Regex::new(r"^[a-zA-Z0-9_.-]+@[a-zA-Z0-9_.-]+$").unwrap();
    if !host_rule.is_match(host) {
        return Err(CaptureError::new(
            "invalid_host",
            "Use user@hostname for the recorder SSH host.",
            2,
        ));
    }
    let temp = std::env::temp_dir().join(format!("3dp-capture-input-{}", Uuid::new_v4().simple()));
    let result = (|| {
        let store = Store::new(temp.join("archive"))?;
        let prepared = store.prepare(source, context, assets, prediction)?;
        for directory in ["blobs", "inputs"] {
            let args = vec![
                "-a".into(),
                "--ignore-existing".into(),
                "--timeout=600".into(),
                "-e".into(),
                "ssh -o BatchMode=yes -o ConnectTimeout=10".into(),
                "--".into(),
                format!("{}/", store.root.join(directory).display()),
                format!("{host}:{NUC_ROOT}/{directory}/"),
            ];
            let transfer = command("rsync", &args)?;
            if !transfer.status.success() {
                return Err(CaptureError::new(
                    "capture_transfer_failed",
                    format!(
                        "Capture package transfer failed: {}",
                        String::from_utf8_lossy(&transfer.stderr)
                            .chars()
                            .take(500)
                            .collect::<String>()
                    ),
                    3,
                ));
            }
        }
        let mut references = vec![
            prepared["record"].clone(),
            prepared["gcode"].clone(),
            prepared["context_file"].clone(),
        ];
        references.extend(prepared["assets"].as_array().into_iter().flatten().cloned());
        if !prepared["prediction_before_print"].is_null() {
            references.push(prepared["prediction_before_print"].clone());
        }
        let mut names = Vec::new();
        for reference in &references {
            let name = reference["path"].as_str().unwrap_or("");
            if !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
                || name.contains("..")
            {
                return Err(CaptureError::new(
                    "capture_path_invalid",
                    "Generated transfer reference is unsafe.",
                    5,
                ));
            }
            names.push(name.to_string());
        }
        let verify_command = format!("cd {NUC_ROOT} && sha256sum -- {}", names.join(" "));
        let verification = ssh(host, &verify_command)?;
        if !verification.status.success() {
            return Err(CaptureError::new(
                "remote_capture_verification_failed",
                format!(
                    "The transferred package could not be verified on the NUC: {}",
                    String::from_utf8_lossy(&verification.stderr)
                        .chars()
                        .rev()
                        .take(500)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect::<String>()
                ),
                5,
            ));
        }
        let output = String::from_utf8_lossy(&verification.stdout);
        let lines: Vec<_> = output.lines().collect();
        if lines.len() != references.len() {
            return Err(CaptureError::new(
                "remote_capture_verification_failed",
                "Remote verification returned the wrong number of artifacts.",
                5,
            ));
        }
        for (line, reference) in lines.iter().zip(&references) {
            let (digest, path) = line.split_once("  ").ok_or_else(|| {
                CaptureError::new(
                    "remote_capture_verification_failed",
                    "Malformed remote hash result.",
                    5,
                )
            })?;
            if digest != reference["sha256"].as_str().unwrap_or("")
                || path != reference["path"].as_str().unwrap_or("")
            {
                return Err(CaptureError::new(
                    "remote_capture_verification_failed",
                    "Remote artifact hash differs from prepared input.",
                    5,
                ));
            }
        }
        let health_output = ssh(host, &format!("cat -- {NUC_ROOT}/health.json"))?;
        let health: Value = if health_output.status.success() {
            serde_json::from_slice(&health_output.stdout).map_err(|e| {
                CaptureError::new("remote_capture_verification_failed", e.to_string(), 5)
            })?
        } else {
            json!({})
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let age = now
            - health
                .pointer("/meta/unix_ns")
                .and_then(Value::as_u64)
                .unwrap_or(0) as f64
                / 1e9;
        let status = health.get("status").and_then(Value::as_str);
        let ready = matches!(status, Some("ready" | "recording")) && age < 120.0;
        let receipt = json!({"verified_artifacts": references.len(), "recorder_ready": ready,
            "status": status, "health_age_seconds": (age * 10.0).round() / 10.0});
        if !ready {
            return Err(CaptureError::new(
                "recorder_not_ready",
                format!(
                    "Package {} is archived and verified on the NUC, but recorder state is {}. Check the printer connection before printing.",
                    prepared["id"].as_str().unwrap_or(""),
                    status.unwrap_or("unknown")
                ),
                1,
            ));
        }
        Ok(
            json!({"input_id": prepared["id"], "host": host, "root": NUC_ROOT,
            "gcode_sha256": prepared["gcode"]["sha256"], "receipt": receipt,
            "unavailable_referenced_assets": prepared["unavailable_referenced_assets"]}),
        )
    })();
    let _ = fs::remove_dir_all(temp);
    result
}
