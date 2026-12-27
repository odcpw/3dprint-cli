//! Shared input loading for the native document validators.

use crate::docs_cad::DocError;
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn read_one(path: &Path) -> Result<(PathBuf, Value), DocError> {
    let source = crate::native_slice::resolver::identity(path).map_err(|error| {
        DocError::input(
            "document",
            format!("Cannot read {}: {error}", path.display()),
            if error.kind() == std::io::ErrorKind::NotFound {
                "missing_file"
            } else {
                "unreadable_file"
            },
        )
    })?;
    let raw = crate::manufacturing::validation_reads::read(&source, u64::MAX).map_err(|error| {
        DocError::input(
            "document",
            format!("Cannot read {}: {error}", source.display()),
            "unreadable_file",
        )
    })?;
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Err(DocError::input(
            "document",
            format!("{} is empty", source.display()),
            "unreadable_file",
        ));
    }
    let raw = std::str::from_utf8(&raw).map_err(|error| {
        DocError::input(
            "document",
            format!("Cannot parse {}: {error}", source.display()),
            "invalid_json",
        )
    })?;
    let suffix = source
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let data = match suffix.as_str() {
        "md" | "markdown" => {
            let fences = Regex::new(r"(?ms)^```json\s*$\n?(.*?)^```\s*$").unwrap();
            let blocks: Vec<_> = fences.captures_iter(raw).collect();
            if blocks.len() != 1 {
                return Err(DocError::input(
                    "$",
                    format!(
                        "{}: expected exactly one fenced ```json block, found {}",
                        source.display(),
                        blocks.len()
                    ),
                    "no_fenced_block",
                ));
            }
            serde_json::from_str(&blocks[0][1]).map_err(|error| {
                DocError::input(
                    "$",
                    format!(
                        "{}: the fenced JSON block does not parse: {error}",
                        source.display()
                    ),
                    "invalid_json",
                )
            })?
        }
        "toml" => {
            let parsed: toml::Value = toml::from_str(raw).map_err(|error| {
                DocError::input(
                    "document",
                    format!("Cannot parse {}: {error}", source.display()),
                    "invalid_json",
                )
            })?;
            serde_json::to_value(parsed).expect("TOML values serialize to JSON")
        }
        _ => serde_json::from_str(raw).map_err(|error| {
            DocError::input(
                "document",
                format!("Cannot parse {}: {error}", source.display()),
                "invalid_json",
            )
        })?,
    };
    if !data.is_object() {
        return Err(DocError::input(
            "$",
            "Expected one JSON object",
            "not_an_object",
        ));
    }
    Ok((source, data))
}
