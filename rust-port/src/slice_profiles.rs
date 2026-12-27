//! Freeze the actual settings passed to the external slicer. Re-read the saved
//! bytes when checking a bundle, including its material identities and tool order.
use crate::docs_cad::{Context, DocError, object, sequence, text};
use crate::evidence;
use serde_json::{Value, json};
use std::{fs, path::Path};

fn describe(bytes: &[u8], role: &str, path: &str) -> Result<Value, String> {
    let mut row = json!({"role":role,"path":path,"sha256":evidence::digest_bytes(bytes)});
    let known = |s: &str| {
        !s.trim().is_empty()
            && !s.eq_ignore_ascii_case("unknown")
            && !s.chars().any(char::is_control)
    };
    if role == "combined" {
        let ini = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        let get = |key: &str| {
            let mut matches = ini
                .lines()
                .filter_map(|s| s.split_once('='))
                .filter(|(name, _)| name.trim() == key)
                .map(|(_, val)| val.trim().trim_matches('"'));
            let val = matches.next().filter(|s| known(s) && !s.contains(';'));
            if matches.next().is_some() { None } else { val }
        };
        let ty = get("filament_type").ok_or("Prusa profile needs one explicit filament_type")?;
        row["material"] = json!({"name":get("filament_settings_id").unwrap_or(ty),"type":ty});
    } else {
        let doc: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if doc["type"] != role {
            return Err(format!("Expected a QIDI {role} profile at {path}"));
        }
        if role == "filament" {
            let single = |key: &str| {
                doc[key].as_str().or_else(|| {
                    let items = doc[key].as_array()?;
                    if items.len() == 1 {
                        items[0].as_str()
                    } else {
                        None
                    }
                })
            };
            let ty = single("filament_type")
                .filter(|s| known(s))
                .ok_or("QIDI profile needs filament_type")?;
            row["material"] =
                json!({"name":doc["name"].as_str().filter(|s|known(s)).unwrap_or(ty),"type":ty});
            // Several Q2 presets have identical names and types.
            if let Some(colour) =
                single("default_filament_colour").filter(|s| known(s) && s.len() <= 32)
            {
                row["material"]["colour"] = json!(colour);
            }
        }
    }
    Ok(row)
}

pub(crate) fn freeze(
    root: &Path,
    staging: &Path,
    inputs: &[(&str, &str)],
) -> Result<(Vec<Value>, Vec<String>), String> {
    fs::create_dir(staging).map_err(|e| e.to_string())?;
    let mut profiles = vec![];
    let mut paths = vec![];
    for (ix, (role, name)) in inputs.iter().enumerate() {
        let path = root.join("profiles/qidi-q2").join(name);
        let file = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Invalid profile path")?;
        if file.contains(';') || file.chars().any(char::is_control) {
            return Err("Invalid profile filename".into());
        }
        let bytes = fs::read(&path).map_err(|e| format!("Profile {}: {e}", path.display()))?;
        let saved = format!("{ix:02}-{file}");
        let row = describe(&bytes, role, &format!("profiles/{saved}"))?;
        let target = staging.join(&saved);
        if target.to_string_lossy().contains(';') {
            return Err("Profile paths cannot contain semicolons".into());
        }
        fs::write(&target, bytes).map_err(|e| e.to_string())?;
        paths.push(
            target
                .to_str()
                .ok_or("Profile paths must be UTF-8")?
                .to_owned(),
        );
        profiles.push(row);
    }
    Ok((profiles, paths))
}

pub(crate) fn validate(ctx: &mut Context, bundle: &Value) -> Result<(), DocError> {
    let key = "$.input_profiles";
    let profiles = sequence(&bundle["input_profiles"], key, 1, 18)?;
    let prusa = bundle["route"] == "prusaslicer";
    let count = if prusa {
        1
    } else {
        2 + bundle["box_mapping"]
            .as_array()
            .map_or(1, |a| a.len().max(1))
    };
    if profiles.len() != count {
        return Err(DocError::document(
            key,
            "Expected a combined Prusa profile or machine, process and one profile per QIDI tool",
        ));
    }
    for (i, item) in profiles.iter().enumerate() {
        let role = if prusa {
            "combined"
        } else {
            match i {
                0 => "machine",
                1 => "process",
                _ => "filament",
            }
        };
        let field = format!("{key}[{i}]");
        object(item, &field, &["path", "sha256", "role"], &["material"])?;
        let name = text(&item["path"], &field, 1, 4096)?;
        if item["role"] != role || name.chars().any(char::is_control) {
            return Err(DocError::document(
                &field,
                format!("Expected {role} profile"),
            ));
        }
        if matches!(role, "combined" | "filament") {
            for (key, limit) in [("name", 100), ("type", 32)] {
                text(&item["material"][key], &field, 1, limit)?;
            }
        }
        ctx.artifact(&json!({"path":name,"sha256":item["sha256"]}), &field)?;
        let path = ctx.base.join(name);
        if path.is_file() {
            let bytes = fs::read(path).map_err(|e| DocError::document(&field, e.to_string()))?;
            let actual = describe(&bytes, role, name).map_err(|e| DocError::document(&field, e))?;
            if &actual != item {
                return Err(DocError::named(
                    &field,
                    "Saved profile or material identity changed",
                    "artifact_changed",
                ));
            }
        }
    }
    Ok(())
}
