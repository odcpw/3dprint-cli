//! Offline operating facts from explicit process settings and retained evidence.

use crate::capability;
use crate::evidence::artifact;
use crate::machine::MachineContext;
use serde_json::{Value, json};
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

fn json_file(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Parse the one explicit endpoint without DNS, network I/O or consulting agent settings.
/// Error messages must stay safe to include in diagnostic artifacts.
pub(crate) fn moonraker_address(url: &str) -> Result<SocketAddr, &'static str> {
    let authority = url
        .strip_prefix("http://")
        .ok_or("Only an explicit HTTP Moonraker URL is supported")?
        .trim_end_matches('/');
    let address = authority
        .parse::<SocketAddr>()
        .or_else(|_| {
            authority
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, 80))
        })
        .map_err(|_| "Use an IP address and optional port without credentials, paths or queries")?;
    if address.port() == 0 {
        return Err("Invalid Moonraker port");
    }
    Ok(address)
}

fn runtime(machine: &MachineContext) -> Vec<Value> {
    let Some(url) = machine.environment.get("MOONRAKER_URL") else {
        return Vec::new();
    };
    vec![json!({
        "source":"env:MOONRAKER_URL",
        "value":"<redacted>",
        "declared":true,
        "configured":moonraker_address(url).is_ok()
    })]
}

fn children(path: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(path)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    entries
}

fn capability_paths(path: &Path, found: &mut Vec<PathBuf>) {
    for entry in children(path) {
        if entry.is_dir() {
            capability_paths(&entry, found);
        } else if entry
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".capability.json"))
        {
            found.push(entry);
        }
    }
}

pub fn snapshot(project: Option<&Path>, repo: &Path) -> Value {
    let machine = MachineContext::from_process(repo);
    let base = project
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
        .unwrap_or_else(|| repo.join("output"));
    let candidates: Vec<_> = if project.is_some() {
        vec![base.join("qa/arrival.json")]
    } else {
        children(&base)
            .into_iter()
            .map(|entry| entry.join("qa/arrival.json"))
            .filter(|path| path.is_file())
            .collect()
    };
    let mut arrivals = Vec::new();
    let mut observations = Vec::new();
    for path in candidates.iter().take(128).filter(|path| path.exists()) {
        let result = (|| {
            let doc = json_file(path).ok_or("Arrival evidence is unreadable JSON")?;
            if !doc.is_object() {
                return Err("Arrival evidence must be an object".to_owned());
            }
            let evidence = artifact(path).map_err(|error| error.to_string())?;
            Ok::<_, String>(json!({
                "evidence":evidence,
                "recorded_state":doc.get("klippy_state"),
                "nozzle_mm":doc.get("nozzle_mm"),
                "box_count":doc.get("box_count"),
                "scope":doc.get("scope"),
                "historical_only":true
            }))
        })();
        match result {
            Ok(value) => arrivals.push(value),
            Err(reason) => observations.push(json!({"path":path,"reason":reason})),
        }
    }
    let mut profiles = Vec::new();
    if project.is_some() {
        let mut paths = Vec::new();
        capability_paths(&base.join("qa"), &mut paths);
        paths.sort();
        for path in paths.iter().take(128) {
            match capability::inspect(path) {
                Ok(value) => profiles.push(value),
                Err(error) => observations.push(json!({"path":path,"reason":error.message})),
            }
        }
    }
    json!({
        "host":machine.hostname(),
        "runtime_configuration":{
            "klipper":runtime(&machine),
            "print3d":[]
        },
        "arrival_evidence":arrivals,
        "capability_profiles":profiles,
        "observations":observations,
        "scan":{"root":base,"max_arrivals":128,"truncated":candidates.len()>128},
        "live_printer_state":"not queried",
        "printer_contacted":false,
        "physical_calibration":"See individual measured limits; historical arrival is not calibration."
    })
}
