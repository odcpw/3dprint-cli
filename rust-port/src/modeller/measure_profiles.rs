//! Bind measurement thresholds and density assumptions to explicit design inputs.
//! No source supplies a silent default or changes an option after it was requested.
use super::document::valid_digest;
use super::measure::{Work, budget, invalid};
use super::measure_requests::MeasureQuery;
use super::mesh::{ModelError, ModelResult};
use super::transaction_budget::json_reserve;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_PROFILE_BYTES: u64 = 256 * 1024;
const MAX_SOURCES: usize = 160;
// Bounded profiles are small metadata, not mesh buffers. This conservative
// allowance covers raw text, parser state, owned keys and the decoded value tree.
// It is an admission estimate, not an allocator/RSS claim.
const PROFILE_EXPANSION: u64 = 512;
const PROFILE_FIXED_BYTES: u64 = 64 * 1024;
const RECORD_RESERVE: u64 = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileArtifact {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileFormat {
    Json,
    Toml,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParameterOrigin {
    /// A named design profile declared in the exact hash-bound request file.
    DeclaredDesign { profile: String },
    /// A numeric value in the exact bytes of an existing JSON or TOML profile.
    Artifact {
        artifact: ProfileArtifact,
        pointer: String,
        format: ProfileFormat,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParameterSource {
    pub query_id: String,
    pub field: String,
    pub origin: ParameterOrigin,
}

fn conflict(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("measure_profile_conflict", message, 5);
    e.field = Some(field.into());
    e.hint = "Inspect the changed profile and explicitly update the request value and source hash if that change is intended.".into();
    e
}

fn required(query: &MeasureQuery) -> [Option<(&'static str, f64)>; 5] {
    let mut values = [None; 5];
    match query {
        MeasureQuery::Thickness { options, .. } => {
            values[0] = options.min_thickness_mm.map(|n| ("min_thickness_mm", n));
            values[1] = options.min_clearance_mm.map(|n| ("min_clearance_mm", n));
        }
        MeasureQuery::Stability { options, .. } => {
            values[0] = Some(("density_g_per_cm3", options.density_g_per_cm3));
            values[1] = Some(("contact_tolerance_mm", options.contact_tolerance_mm));
            values[2] = options
                .required_margin_mm
                .map(|n| ("required_margin_mm", n));
        }
        MeasureQuery::Distance { .. } | MeasureQuery::Section { .. } => {}
    }
    values
}

fn query_id(query: &MeasureQuery) -> &str {
    match query {
        MeasureQuery::Distance { id, .. }
        | MeasureQuery::Section { id, .. }
        | MeasureQuery::Thickness { id, .. }
        | MeasureQuery::Stability { id, .. } => id,
    }
}

/// Caller already accounts for request/queries. Returned JSON remains charged.
/// Missing, duplicate and extraneous bindings are errors, never ignored fields.
pub fn verify_sources(
    queries: &[MeasureQuery],
    sources: &[ParameterSource],
    request_path: &Path,
    work: &mut Work<'_>,
) -> ModelResult<Value> {
    let before = work.resident_bytes();
    let result = verify_sources_inner(queries, sources, request_path, work);
    if result.is_err() {
        // All buffers created by this call have been dropped; preserve any
        // caller-owned inputs and previous query outputs in the shared ledger.
        work.release(work.resident_bytes() - before);
    }
    result
}

fn verify_sources_inner(
    queries: &[MeasureQuery],
    sources: &[ParameterSource],
    request_path: &Path,
    work: &mut Work<'_>,
) -> ModelResult<Value> {
    if queries.len() > 32 || sources.len() > MAX_SOURCES {
        return Err(invalid(
            "parameter_sources",
            "At most 32 queries and 160 parameter sources are supported",
        ));
    }
    for (i, source) in sources.iter().enumerate() {
        work.step(1)?;
        if sources[..i]
            .iter()
            .any(|old| old.query_id == source.query_id && old.field == source.field)
        {
            return Err(invalid(
                "parameter_sources",
                "A parameter has duplicate source declarations",
            ));
        }
        if !queries.iter().any(|q| {
            query_id(q) == source.query_id
                && required(q)
                    .into_iter()
                    .flatten()
                    .any(|(f, _)| f == source.field)
        }) {
            return Err(invalid(
                "parameter_sources",
                "Source does not name a supplied threshold or density/contact assumption",
            ));
        }
    }
    let mut records = work.vec::<Value>(sources.len())?;
    let vector_bytes = (records.capacity() * std::mem::size_of::<Value>()) as u64;
    let mut record_bytes = 0u64;
    for query in queries {
        for (field, value) in required(query).into_iter().flatten() {
            work.step(1)?;
            if !value.is_finite() {
                return Err(invalid(field, "Declared parameter must be finite"));
            }
            let source = sources
                .iter()
                .find(|s| s.query_id == query_id(query) && s.field == field)
                .ok_or_else(|| {
                    invalid(
                        "parameter_sources",
                        format!(
                            "{}.{} requires an explicit design/profile source",
                            query_id(query),
                            field
                        ),
                    )
                })?;
            // IDs/field names are bounded at the request boundary; enforce them
            // here too before creating output strings when called directly.
            if source.query_id.len() > 64 || source.field.len() > 64 {
                return Err(invalid(
                    "parameter_sources",
                    "Query and field names exceed 64 bytes",
                ));
            }
            work.admit(RECORD_RESERVE)?;
            record_bytes += RECORD_RESERVE; // <= 160 fixed bounded records
            let verified = verify_parameter(&source.origin, value, request_path, work)?;
            records.push(
                json!({"query_id":source.query_id,"field":field,"value":value,"origin":verified}),
            );
        }
    }
    // json! above owns bounded record trees already admitted; moving them into
    // Value::Array creates no second copy and preserves the explicit charges.
    let result = Value::Array(records);
    let actual = json_reserve(&result, 1024 * 1024)
        .map_err(remap)?
        .peak_bytes;
    let held = vector_bytes + record_bytes;
    if actual > held {
        work.admit(actual - held)?;
    } else {
        work.release(held - actual);
    }
    work.check()?;
    Ok(result)
}

fn remap(mut e: ModelError) -> ModelError {
    if e.code == "edit_budget_exceeded" {
        e.code = "measure_budget_exceeded".into();
    } else if e.code == "edit_invalid" {
        e.code = "measure_invalid_input".into();
    }
    e
}

fn verify_parameter(
    origin: &ParameterOrigin,
    expected: f64,
    request_path: &Path,
    work: &mut Work<'_>,
) -> ModelResult<Value> {
    match origin {
        ParameterOrigin::DeclaredDesign { profile } => {
            if profile.trim().is_empty()
                || profile.len() > 128
                || profile.chars().any(char::is_control)
            {
                return Err(invalid(
                    "parameter_sources.origin.profile",
                    "Design profile must have a nonempty name of at most 128 bytes without control characters",
                ));
            }
            Ok(
                json!({"kind":"declared_design","profile":profile,"binding":"exact_request_artifact"}),
            )
        }
        ParameterOrigin::Artifact {
            artifact,
            pointer,
            format,
        } => {
            if !valid_digest(&artifact.sha256) || artifact.path.as_os_str().len() > 4096 {
                return Err(invalid(
                    "parameter_sources.origin.artifact",
                    "Profile requires a bounded path and lowercase SHA-256",
                ));
            }
            validate_pointer(pointer)?;
            let path = if artifact.path.is_absolute() {
                artifact.path.clone()
            } else {
                request_path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(&artifact.path)
            };
            if path.as_os_str().len() > 4096 {
                return Err(invalid(
                    "parameter_sources.origin.artifact.path",
                    "Resolved profile path exceeds 4096 bytes",
                ));
            }
            let mut options = OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NONBLOCK);
            }
            let mut file = options.open(&path).map_err(|e| {
                invalid(
                    "parameter_sources.origin.artifact",
                    format!("Cannot open profile {}: {e}", path.display()),
                )
            })?;
            let metadata = file
                .metadata()
                .map_err(|e| invalid("parameter_sources.origin.artifact", e.to_string()))?;
            let length = metadata.len();
            if !metadata.is_file() || length == 0 || length > MAX_PROFILE_BYTES {
                return Err(invalid(
                    "parameter_sources.origin.artifact",
                    "Profile must be a nonempty regular file of at most 256 KiB",
                ));
            }
            let reservation = (length + 1)
                .checked_mul(PROFILE_EXPANSION)
                .and_then(|n| n.checked_add(PROFILE_FIXED_BYTES))
                .ok_or_else(|| budget("limits.max_bytes", "Profile admission overflows"))?;
            work.admit(reservation)?;
            work.step(length)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact((length + 1) as usize)
                .map_err(|_| budget("limits.max_bytes", "Cannot allocate bounded profile input"))?;
            file.by_ref()
                .take(length + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| invalid("parameter_sources.origin.artifact", e.to_string()))?;
            if bytes.len() as u64 != length
                || crate::evidence::digest_bytes(&bytes) != artifact.sha256
            {
                return Err(conflict(
                    "parameter_sources.origin.artifact",
                    "Profile bytes differ from the bound artifact",
                ));
            }
            let observed = match format {
                ProfileFormat::Json => {
                    let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
                        invalid(
                            "parameter_sources.origin.artifact",
                            format!("Invalid JSON profile: {e}"),
                        )
                    })?;
                    value.pointer(pointer).and_then(Value::as_f64)
                }
                ProfileFormat::Toml => {
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|e| invalid("parameter_sources.origin.artifact", e.to_string()))?;
                    let value: toml::Value = toml::from_str(text).map_err(|e| {
                        invalid(
                            "parameter_sources.origin.artifact",
                            format!("Invalid TOML profile: {e}"),
                        )
                    })?;
                    toml_pointer(&value, pointer)
                        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|n| n as f64)))
                }
            }
            .ok_or_else(|| {
                invalid(
                    "parameter_sources.origin.pointer",
                    "Profile pointer does not identify a numeric value",
                )
            })?;
            if !observed.is_finite() || observed != expected {
                return Err(conflict(
                    "parameter_sources.origin.pointer",
                    format!("Profile value {observed} differs from requested value {expected}"),
                ));
            }
            drop(bytes);
            drop(file);
            work.release(reservation);
            work.check()?;
            Ok(
                json!({"kind":"artifact","artifact":{"path":path,"sha256":artifact.sha256},"pointer":pointer,"format":format,"verified_value":observed}),
            )
        }
    }
}

fn validate_pointer(pointer: &str) -> ModelResult<()> {
    if pointer.len() > 1024 || (!pointer.is_empty() && !pointer.starts_with('/')) {
        return Err(invalid(
            "parameter_sources.origin.pointer",
            "Use a JSON pointer of at most 1024 bytes",
        ));
    }
    let mut bytes = pointer.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return Err(invalid(
                "parameter_sources.origin.pointer",
                "Invalid JSON pointer escape",
            ));
        }
    }
    Ok(())
}

fn toml_pointer<'a>(mut value: &'a toml::Value, pointer: &str) -> Option<&'a toml::Value> {
    if pointer.is_empty() {
        return Some(value);
    }
    for piece in pointer.strip_prefix('/')?.split('/') {
        let key = piece.replace("~1", "/").replace("~0", "~");
        value = match value {
            toml::Value::Table(table) => table.get(&key)?,
            toml::Value::Array(array) => {
                if key.is_empty()
                    || !key.bytes().all(|b| b.is_ascii_digit())
                    || (key.len() > 1 && key.starts_with('0'))
                {
                    return None;
                }
                array.get(key.parse::<usize>().ok()?)?
            }
            _ => return None,
        };
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::measure::MeasureLimits;
    use std::fs;

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let base = std::env::var_os("FMODELLER_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("fmodeller-measure-tests"));
            let path = base.join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn source(path: &Path, bytes: &[u8], pointer: &str, format: ProfileFormat) -> ParameterOrigin {
        fs::write(path, bytes).unwrap();
        ParameterOrigin::Artifact {
            artifact: ProfileArtifact {
                path: path.to_path_buf(),
                sha256: crate::evidence::digest_bytes(bytes),
            },
            pointer: pointer.into(),
            format,
        }
    }
    #[test]
    fn exact_profile_bytes_and_values_are_both_required() {
        let dir = Directory::new();
        let p = dir.path().join("profile.json");
        let origin = source(
            &p,
            br#"{"wall":{"minimum_mm":1.2}}"#,
            "/wall/minimum_mm",
            ProfileFormat::Json,
        );
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        assert_eq!(
            verify_parameter(&origin, 1.2, Path::new("request.json"), &mut work).unwrap()["verified_value"],
            1.2
        );
        assert_eq!(work.resident_bytes(), 0);
        assert_eq!(
            verify_parameter(&origin, 1.3, Path::new("request.json"), &mut work)
                .unwrap_err()
                .code,
            "measure_profile_conflict"
        );
        fs::write(&p, br#"{"wall":{"minimum_mm":1.3}}"#).unwrap();
        let mut work = Work::new(&limits).unwrap();
        assert_eq!(
            verify_parameter(&origin, 1.3, Path::new("request.json"), &mut work)
                .unwrap_err()
                .exit_code,
            5
        );
    }
    #[test]
    fn toml_numeric_pointer_and_relative_source_are_verified() {
        let dir = Directory::new();
        let p = dir.path().join("profile.toml");
        let mut origin = source(
            &p,
            b"[material]\ndensity=1.24\nlimits=[2,3]\n",
            "/material/density",
            ProfileFormat::Toml,
        );
        if let ParameterOrigin::Artifact { artifact, .. } = &mut origin {
            artifact.path = PathBuf::from("profile.toml");
        }
        let limits = MeasureLimits::default();
        let mut work = Work::new(&limits).unwrap();
        let v =
            verify_parameter(&origin, 1.24, &dir.path().join("request.json"), &mut work).unwrap();
        assert_eq!(v["artifact"]["path"], p.display().to_string());
        assert_eq!(work.resident_bytes(), 0);
        let parsed: toml::Value = toml::from_str("[material]\nlimits=[2,3]\n").unwrap();
        assert_eq!(
            toml_pointer(&parsed, "/material/limits/1")
                .unwrap()
                .as_integer(),
            Some(3)
        );
        assert!(toml_pointer(&parsed, "/material/limits/01").is_none());
        assert!(toml_pointer(&parsed, "/material/limits/+1").is_none());
    }
    #[test]
    fn low_budget_refuses_before_parsing_and_sources_are_strict() {
        let dir = Directory::new();
        let origin = source(
            &dir.path().join("broken.json"),
            b"not json",
            "/x",
            ProfileFormat::Json,
        );
        let limits = MeasureLimits {
            max_bytes: 16,
            ..MeasureLimits::default()
        };
        let mut work = Work::new(&limits).unwrap();
        assert_eq!(
            verify_parameter(&origin, 1., Path::new("request.json"), &mut work)
                .unwrap_err()
                .code,
            "measure_budget_exceeded"
        );
        assert!(serde_json::from_str::<ParameterSource>(r#"{"query_id":"x","field":"min_thickness_mm","origin":{"kind":"declared_design","profile":"fit","extra":true}}"#).is_err());
        assert!(validate_pointer("/bad~2").is_err());
        assert!(validate_pointer("/a~1b/~0").is_ok());
    }
}
