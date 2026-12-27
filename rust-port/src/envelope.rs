use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCHEMA: &str = "3dp/1";
pub const CONTRACT_VERSION: &str = "1.1";
pub const TOOL_VERSION: &str = "0.1.0";
pub const EXIT_CODES: [i32; 7] = [0, 1, 2, 3, 4, 5, 130];
pub const RESERVED_KEYS: [&str; 8] = [
    "schema",
    "contract_version",
    "command",
    "ok",
    "error",
    "warnings",
    "recovery",
    "meta",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorObject {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryAction {
    pub argv: Vec<String>,
    pub effect: String,
}

pub struct EnvelopeInput<'a> {
    pub command: Option<&'a str>,
    pub payload: Map<String, Value>,
    pub exit_code: i32,
    pub error: Option<ErrorObject>,
    pub warnings: Vec<Warning>,
    pub recovery: Vec<RecoveryAction>,
    pub argv: &'a [String],
    pub recovery_bin: &'a str,
    /// Pass the environment value here. Tests can supply a fixed value without
    /// mutating process-wide environment state.
    pub source_date_epoch: Option<&'a str>,
}

pub fn default_recovery(bin: &str) -> Vec<RecoveryAction> {
    vec![RecoveryAction {
        argv: vec![bin.to_owned(), "capabilities".to_owned()],
        effect: "Read-only discovery of current evidence and available next actions.".to_owned(),
    }]
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn metadata(
    command: Option<&str>,
    argv: &[String],
    raw: Option<&str>,
) -> Result<(Value, Option<Warning>), String> {
    let parsed = raw.and_then(|s| {
        if s.trim().is_empty() {
            None
        } else {
            s.trim().parse::<i64>().ok()
        }
    });
    let warning = raw.and_then(|s| {
        if !s.trim().is_empty() && parsed.is_none() {
            Some(Warning {
                code: "invalid_source_date_epoch".to_owned(),
                message: format!(
                    "SOURCE_DATE_EPOCH is not an integer number of seconds: {s:?}; this run is timestamped from the clock and is not reproducible."
                ),
            })
        } else {
            None
        }
    });
    let deterministic = parsed.is_some();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    let seconds = parsed.unwrap_or_else(|| i64::try_from(now.as_secs()).unwrap_or(i64::MAX));
    let utc = DateTime::<Utc>::from_timestamp(seconds, 0)
        .ok_or_else(|| {
            format!("SOURCE_DATE_EPOCH is outside the supported timestamp range: {seconds}")
        })?
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let mut seed = vec![
        TOOL_VERSION.to_owned(),
        command.unwrap_or("").to_owned(),
        utc.clone(),
    ];
    seed.extend(argv.iter().cloned());
    if !deterministic {
        seed.push(std::process::id().to_string());
        seed.push(now.as_nanos().to_string());
    }
    let hash = Sha256::digest(seed.join("\0").as_bytes());
    let run_id = hex_lower(&hash[..6]);
    Ok((
        json!({
            "tool_version": TOOL_VERSION,
            "utc": utc,
            "deterministic": deterministic,
            "run_id": run_id,
        }),
        warning,
    ))
}

/// Construct the exact public envelope. Serialization is centralized here.
pub fn envelope(mut input: EnvelopeInput<'_>) -> Result<Value, String> {
    if !EXIT_CODES.contains(&input.exit_code) {
        return Err(format!(
            "Exit code {} is not in the 3dp dictionary",
            input.exit_code
        ));
    }
    for key in input.payload.keys() {
        if RESERVED_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "Payload key collides with reserved envelope key: {key}"
            ));
        }
        if key == "errors" {
            return Err(
                "The key 'errors' is retired; a 3dp/1 envelope carries one error object."
                    .to_owned(),
            );
        }
    }
    if input.exit_code == 0 && input.error.is_some() {
        return Err("An error object requires a non-zero exit code.".to_owned());
    }
    if input.exit_code != 0 && input.error.is_none() {
        return Err(format!(
            "Exit {} requires an error object.",
            input.exit_code
        ));
    }
    let (meta, epoch_warning) = metadata(input.command, input.argv, input.source_date_epoch)?;
    if let Some(warning) = epoch_warning {
        input.warnings.push(warning);
    }
    let mut body = Map::new();
    body.insert("schema".to_owned(), json!(SCHEMA));
    body.insert("contract_version".to_owned(), json!(CONTRACT_VERSION));
    body.insert("command".to_owned(), json!(input.command));
    body.insert("ok".to_owned(), json!(input.exit_code == 0));
    body.extend(input.payload);
    body.insert("warnings".to_owned(), json!(input.warnings));
    if let Some(error) = input.error {
        body.insert("error".to_owned(), json!(error));
        let recovery = if input.recovery.is_empty() {
            default_recovery(input.recovery_bin)
        } else {
            input.recovery
        };
        body.insert("recovery".to_owned(), json!(recovery));
    }
    body.insert("meta".to_owned(), meta);
    Ok(Value::Object(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(argv: &'a [String]) -> EnvelopeInput<'a> {
        EnvelopeInput {
            command: Some("example"),
            payload: Map::new(),
            exit_code: 0,
            error: None,
            warnings: Vec::new(),
            recovery: Vec::new(),
            argv,
            recovery_bin: "/tmp/3dp",
            source_date_epoch: None,
        }
    }

    #[test]
    fn rejects_reserved_payload_keys() {
        let argv = Vec::new();
        for key in RESERVED_KEYS {
            let mut request = input(&argv);
            request.payload.insert(key.to_owned(), json!(7));
            assert!(envelope(request).is_err(), "{key}");
        }
    }

    #[test]
    fn failure_requires_error_and_supplies_recovery() {
        let argv = Vec::new();
        let mut request = input(&argv);
        request.exit_code = 2;
        assert!(envelope(request).is_err());
        let mut request = input(&argv);
        request.exit_code = 2;
        request.error = Some(ErrorObject {
            code: "invalid_arguments".to_owned(),
            message: "bad input".to_owned(),
            field: None,
            hint: None,
        });
        let body = envelope(request).unwrap();
        assert_eq!(
            body["recovery"][0]["argv"],
            json!(["/tmp/3dp", "capabilities"])
        );
    }

    #[test]
    fn empty_warnings_are_present_in_every_envelope() {
        let argv = Vec::new();
        let success = envelope(input(&argv)).unwrap();
        assert_eq!(success["warnings"], json!([]));

        let mut failure = input(&argv);
        failure.exit_code = 2;
        failure.error = Some(ErrorObject {
            code: "invalid_arguments".to_owned(),
            message: "bad input".to_owned(),
            field: None,
            hint: None,
        });
        let failure = envelope(failure).unwrap();
        assert_eq!(failure["warnings"], json!([]));
    }
}
