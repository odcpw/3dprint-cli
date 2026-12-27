//! Exact, bounded original brief/recipe bytes in a native model document.
//! The inventory is immutable across revisions; parsing here checks only the
//! source carrier, not whether any declared requirement is satisfied.
use super::intent::{IntentKind, IntentLimits, IntentSource, validate_source};
use super::mesh::{ModelError, ModelResult};
use crate::evidence::{Artifact, digest_bytes};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct IntentInput<'a> {
    pub kind: IntentKind,
    pub path: &'a Path,
}

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    let mut error = ModelError::new(code, message, exit);
    error.field = Some(field.into());
    error.hint = "Use unchanged original brief/recipe files and a larger explicit intent budget, or import into a new document.".into();
    error
}

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    fail("intent_invalid", field, message, 2)
}
fn changed(field: &str, message: impl Into<String>) -> ModelError {
    fail("intent_artifact_changed", field, message, 5)
}
fn budget(field: &str, actual: u64, requested: u64) -> ModelError {
    fail(
        "intent_budget_exceeded",
        field,
        format!("Intent {field}: {actual} exceeds requested bound {requested}."),
        2,
    )
}

fn validate_limits(limits: &IntentLimits) -> ModelResult<()> {
    for (field, value) in [
        ("max_documents", limits.max_documents as u64),
        ("max_features", limits.max_features as u64),
        ("max_requirements", limits.max_requirements as u64),
        ("max_total_bytes", limits.max_total_bytes),
        ("max_admitted_bytes", limits.max_admitted_bytes),
        ("max_elapsed_ms", limits.max_elapsed_ms),
    ] {
        if value == 0 {
            return Err(invalid(
                &format!("limits.{field}"),
                "Limit must be positive.",
            ));
        }
    }
    Ok(())
}

pub(crate) struct Guard<'a> {
    started: Instant,
    limits: &'a IntentLimits,
}
impl<'a> Guard<'a> {
    pub(crate) fn new(limits: &'a IntentLimits) -> ModelResult<Self> {
        validate_limits(limits)?;
        let guard = Guard {
            started: Instant::now(),
            limits,
        };
        guard.check()?;
        Ok(guard)
    }

    pub(crate) fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(fail(
                "intent_cancelled",
                "cancellation",
                "Intent I/O cancelled.",
                130,
            ));
        }
        let bound = Duration::from_millis(self.limits.max_elapsed_ms);
        if self.started.elapsed() >= bound {
            return Err(budget(
                "max_elapsed_ms",
                self.started.elapsed().as_millis() as u64,
                self.limits.max_elapsed_ms,
            ));
        }
        Ok(())
    }

    /// Sol3's parser has its own clock. Give it only this operation's remaining
    /// time, then recheck the outer clock after it returns.
    pub(crate) fn parser_limits(&self) -> ModelResult<IntentLimits> {
        self.check()?;
        let remaining = Duration::from_millis(self.limits.max_elapsed_ms)
            .saturating_sub(self.started.elapsed());
        let milliseconds =
            remaining.as_millis() + u128::from(remaining.subsec_nanos() % 1_000_000 != 0);
        if milliseconds == 0 {
            return Err(budget(
                "max_elapsed_ms",
                self.limits.max_elapsed_ms,
                self.limits.max_elapsed_ms,
            ));
        }
        let mut child = self.limits.clone();
        child.max_elapsed_ms = milliseconds.min(u128::from(self.limits.max_elapsed_ms)) as u64;
        Ok(child)
    }
}

fn extension(path: &Path) -> ModelResult<&str> {
    match path.extension().and_then(|value| value.to_str()) {
        Some(ext @ ("json" | "toml" | "md" | "markdown")) => Ok(ext),
        _ => Err(invalid(
            "intent.path",
            "Intent source extension must be json, toml, md or markdown.",
        )),
    }
}

/// Stored paths are exactly one model-root-relative content-addressed file.
/// The same source bytes cannot be declared twice under different roles or names.
pub(crate) fn validate_inventory_shape(
    sources: &[IntentSource],
    limits: &IntentLimits,
) -> ModelResult<()> {
    validate_limits(limits)?;
    if sources.len() > limits.max_documents {
        return Err(budget(
            "max_documents",
            sources.len() as u64,
            limits.max_documents as u64,
        ));
    }
    let mut digests = BTreeSet::new();
    for source in sources {
        let sha = &source.artifact.sha256;
        if sha.len() != 64
            || !sha
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid(
                "intent_sources.sha256",
                "Expected lowercase SHA-256.",
            ));
        }
        let ext = extension(&source.artifact.path)?;
        if source.artifact.path != PathBuf::from(format!("intent/{sha}.{ext}")) {
            return Err(invalid(
                "intent_sources.path",
                "Intent reference must be intent/<sha256>.<ext>.",
            ));
        }
        if !digests.insert(sha) {
            return Err(invalid(
                "intent_sources",
                "Duplicate original intent bytes are ambiguous.",
            ));
        }
    }
    Ok(())
}

/// Existing published intent is never silently omitted by an edit revision.
pub(crate) fn ensure_intent_carried(
    parent: &super::document::RevisionRecord,
    next: &super::document::RevisionRecord,
) -> ModelResult<()> {
    if parent.intent_sources != next.intent_sources {
        return Err(fail(
            "intent_lost",
            "intent_sources",
            "Edit or metadata revision changed the immutable intent inventory.",
            1,
        ));
    }
    Ok(())
}

fn admit(total: &mut u64, size: u64, limits: &IntentLimits) -> ModelResult<()> {
    *total = total
        .checked_add(size)
        .ok_or_else(|| budget("max_total_bytes", u64::MAX, limits.max_total_bytes))?;
    if *total > limits.max_total_bytes {
        return Err(budget("max_total_bytes", *total, limits.max_total_bytes));
    }
    // `validate_source` pre-admits 64x the *current* encoded bytes for its
    // decoded tree. At this point `total` includes all retained earlier bytes
    // plus the current raw bytes. Both coexist during source validation.
    let admitted = size
        .checked_mul(64)
        .and_then(|decoded| total.checked_add(decoded))
        .ok_or_else(|| budget("max_admitted_bytes", u64::MAX, limits.max_admitted_bytes))?;
    if admitted > limits.max_admitted_bytes {
        return Err(budget(
            "max_admitted_bytes",
            admitted,
            limits.max_admitted_bytes,
        ));
    }
    Ok(())
}

fn read_exact_bounded(
    mut file: File,
    path: &Path,
    size: u64,
    guard: &Guard<'_>,
) -> ModelResult<Vec<u8>> {
    let length = usize::try_from(size)
        .map_err(|_| budget("max_total_bytes", size, guard.limits.max_total_bytes))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| {
        fail(
            "intent_allocation_failed",
            "intent.path",
            "Cannot reserve bounded original bytes.",
            4,
        )
    })?;
    let mut chunk = [0_u8; 64 * 1024];
    while bytes.len() < length {
        guard.check()?;
        let needed = (length - bytes.len()).min(chunk.len());
        let read = file.read(&mut chunk[..needed]).map_err(|e| {
            changed(
                "intent.path",
                format!("Cannot read {}: {e}", path.display()),
            )
        })?;
        if read == 0 {
            return Err(changed(
                "intent.path",
                format!("{} shrank during read.", path.display()),
            ));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    guard.check()?;
    if file.read(&mut chunk[..1]).map_err(|e| {
        changed(
            "intent.path",
            format!("Cannot finish {}: {e}", path.display()),
        )
    })? != 0
    {
        return Err(changed(
            "intent.path",
            format!("{} grew during read.", path.display()),
        ));
    }
    guard.check()?;
    Ok(bytes)
}

fn open_input(path: &Path) -> ModelResult<(File, u64)> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(invalid(
            "intent.path",
            "Intent input needs a local, non-traversing file path.",
        ));
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        let meta = fs::symlink_metadata(&prefix).map_err(|e| {
            invalid(
                "intent.path",
                format!("Cannot inspect {}: {e}", prefix.display()),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(invalid(
                "intent.path",
                format!("Symlink in intent input {}.", prefix.display()),
            ));
        }
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|e| {
        invalid(
            "intent.path",
            format!("Cannot open {}: {e}", path.display()),
        )
    })?;
    let meta = file.metadata().map_err(|e| {
        invalid(
            "intent.path",
            format!("Cannot stat {}: {e}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(invalid(
            "intent.path",
            "Intent input must be a regular file.",
        ));
    }
    Ok((file, meta.len()))
}

/// Copy validated exact bytes into the unpublished stage. The caller fsyncs the
/// stage before its NOREPLACE directory publication. The guard shares the import
/// clock with geometry writing and final publication.
pub(crate) fn preserve_initial_with_guard(
    stage: &Path,
    inputs: &[IntentInput<'_>],
    guard: &Guard<'_>,
) -> ModelResult<Vec<IntentSource>> {
    let limits = guard.limits;
    if inputs.len() > limits.max_documents {
        return Err(budget(
            "max_documents",
            inputs.len() as u64,
            limits.max_documents as u64,
        ));
    }
    let mut sources = Vec::new();
    sources.try_reserve_exact(inputs.len()).map_err(|_| {
        fail(
            "intent_allocation_failed",
            "intent",
            "Cannot reserve intent inventory.",
            4,
        )
    })?;
    let mut total = 0_u64;
    let mut durable_total = 0_u64;
    let mut seen = BTreeSet::new();
    if !inputs.is_empty() {
        let dir = stage.join("intent");
        fs::create_dir(&dir).map_err(|e| {
            fail(
                "intent_io_error",
                "intent",
                format!("Cannot create {}: {e}", dir.display()),
                4,
            )
        })?;
    }
    for input in inputs {
        guard.check()?;
        let ext = extension(input.path)?;
        let (file, size) = open_input(input.path)?;
        admit(&mut total, size, limits)?;
        admit(&mut durable_total, size, &IntentLimits::default())?;
        let bytes = read_exact_bounded(file, input.path, size, guard)?;
        let digest = digest_bytes(&bytes);
        if !seen.insert(digest.clone()) {
            return Err(invalid(
                "intent",
                "Duplicate original intent bytes are ambiguous.",
            ));
        }
        let relative = PathBuf::from(format!("intent/{digest}.{ext}"));
        validate_source(input.kind, &relative, &bytes, &guard.parser_limits()?)?;
        guard.check()?;
        super::store::write_new_file(&stage.join(&relative), &bytes)?;
        sources.push(IntentSource {
            artifact: Artifact {
                path: relative,
                sha256: digest,
            },
            kind: input.kind,
        });
    }
    validate_inventory_shape(&sources, limits)?;
    // Durable-format hard ceilings must also admit a future default reopen.
    validate_inventory_shape(&sources, &IntentLimits::default())?;
    if !inputs.is_empty() {
        super::store::sync_directory(&stage.join("intent"))?;
    }
    guard.check()?;
    Ok(sources)
}

/// Return exact original bytes in inventory order. Each file is a regular,
/// non-symlink model-relative reference, size checked before allocation, and
/// both its SHA and declared brief/recipe syntax are verified. The caller must
/// charge retained vectors as well as any subsequent parsed-tree estimate.
pub fn read_sources(
    document: &Path,
    sources: &[IntentSource],
    limits: &IntentLimits,
) -> ModelResult<Vec<Vec<u8>>> {
    let guard = Guard::new(limits)?;
    validate_inventory_shape(sources, limits)?;
    let mut result = Vec::new();
    result.try_reserve_exact(sources.len()).map_err(|_| {
        fail(
            "intent_allocation_failed",
            "intent",
            "Cannot reserve source array.",
            4,
        )
    })?;
    let mut total = 0_u64;
    for source in sources {
        guard.check()?;
        let relative = source
            .artifact
            .path
            .to_str()
            .ok_or_else(|| invalid("intent_sources.path", "Intent path is not UTF-8."))?;
        let file = super::store::open_document_file(document, relative)?;
        let size = file
            .metadata()
            .map_err(|e| {
                changed(
                    "intent_sources.path",
                    format!("Cannot stat {relative}: {e}"),
                )
            })?
            .len();
        admit(&mut total, size, limits)?;
        let bytes = read_exact_bounded(file, &source.artifact.path, size, &guard)?;
        if digest_bytes(&bytes) != source.artifact.sha256 {
            return Err(changed(
                "intent_sources.sha256",
                format!("Original intent {relative} changed."),
            ));
        }
        validate_source(
            source.kind,
            &source.artifact.path,
            &bytes,
            &guard.parser_limits()?,
        )?;
        guard.check()?;
        result.push(bytes);
    }
    Ok(result)
}

pub(crate) fn verify_inventory(
    document: &Path,
    sources: &[IntentSource],
    limits: &IntentLimits,
) -> ModelResult<()> {
    let guard = Guard::new(limits)?;
    validate_inventory_shape(sources, limits)?;
    let mut encoded = 0_u64;
    let mut chunk = [0_u8; 64 * 1024];
    for source in sources {
        guard.check()?;
        let relative = source
            .artifact
            .path
            .to_str()
            .ok_or_else(|| invalid("intent_sources.path", "Intent path is not UTF-8."))?;
        let mut file = super::store::open_document_file(document, relative)?;
        let size = file
            .metadata()
            .map_err(|e| {
                changed(
                    "intent_sources.path",
                    format!("Cannot stat {relative}: {e}"),
                )
            })?
            .len();
        encoded = encoded
            .checked_add(size)
            .ok_or_else(|| budget("max_total_bytes", u64::MAX, limits.max_total_bytes))?;
        if encoded > limits.max_total_bytes {
            return Err(budget("max_total_bytes", encoded, limits.max_total_bytes));
        }
        let mut remaining = size;
        let mut hash = Sha256::new();
        while remaining != 0 {
            guard.check()?;
            let take =
                usize::try_from(remaining.min(chunk.len() as u64)).expect("chunk fits usize");
            let read = file.read(&mut chunk[..take]).map_err(|e| {
                changed(
                    "intent_sources.path",
                    format!("Cannot read {relative}: {e}"),
                )
            })?;
            if read == 0 {
                return Err(changed(
                    "intent_sources.path",
                    format!("{relative} shrank during read."),
                ));
            }
            hash.update(&chunk[..read]);
            remaining -= read as u64;
        }
        guard.check()?;
        if file.read(&mut chunk[..1]).map_err(|e| {
            changed(
                "intent_sources.path",
                format!("Cannot finish {relative}: {e}"),
            )
        })? != 0
        {
            return Err(changed(
                "intent_sources.path",
                format!("{relative} grew during read."),
            ));
        }
        if crate::evidence::hex_lower(&hash.finalize()) != source.artifact.sha256 {
            return Err(changed(
                "intent_sources.sha256",
                format!("Original intent {relative} changed."),
            ));
        }
    }
    guard.check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_limits_refuse_even_without_an_intent_file() {
        let mut limits = IntentLimits::default();
        limits.max_documents = 0;
        let error = read_sources(Path::new("unread"), &[], &limits).unwrap_err();
        assert_eq!(error.code, "intent_invalid");
        assert_eq!(error.field.as_deref(), Some("limits.max_documents"));
        let error = Guard::new(&limits)
            .and_then(|guard| preserve_initial_with_guard(Path::new("unwritten"), &[], &guard))
            .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("limits.max_documents"));
        let mut limits = IntentLimits::default();
        limits.max_admitted_bytes = 0;
        assert_eq!(
            read_sources(Path::new("unread"), &[], &limits)
                .unwrap_err()
                .field
                .as_deref(),
            Some("limits.max_admitted_bytes")
        );
    }

    #[test]
    fn parser_receives_only_remaining_outer_deadline() {
        let mut limits = IntentLimits::default();
        limits.max_elapsed_ms = 10_000;
        let mut guard = Guard::new(&limits).unwrap();
        guard.started -= Duration::from_millis(8_000);
        let child = guard.parser_limits().unwrap();
        assert!(child.max_elapsed_ms > 0);
        assert!(child.max_elapsed_ms <= 2_000);
        guard.started -= Duration::from_millis(2_001);
        let error = guard.parser_limits().unwrap_err();
        assert_eq!(error.code, "intent_budget_exceeded");
        assert_eq!(error.exit_code, 2);
        assert_eq!(error.field.as_deref(), Some("max_elapsed_ms"));
        let error = preserve_initial_with_guard(Path::new("unwritten"), &[], &guard).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("max_elapsed_ms"));
    }
}
