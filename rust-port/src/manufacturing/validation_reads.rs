//! Bounded source-document reads during nested native semantic validation.
//! The caller reserves parser scratch first. This smaller child allowance does
//! not edit the frozen request or bypass any source/hash/semantic validation.
use std::{
    cell::Cell,
    io::{self, Read},
    path::Path,
};
#[derive(Clone, Copy)]
struct Allowance {
    initial: u64,
    remaining: u64,
    // Absolute floor in the ONE outer counter. Nested scopes may tighten this
    // floor but never mint read bytes. A stack-local guard restores only it.
    child_floor: u64,
    actual_read_bytes: u64,
    exhausted: bool,
    // None outside a source-only stage; this is not a fresh read allowance.
    arena_remaining: Option<u64>,
    require_arena: bool,
}
thread_local! { static ACTIVE: Cell<Option<Allowance>> = const { Cell::new(None) }; }

/// Child validators constrain this aggregate allowance, never reset or enlarge it.
/// Parser memory is separately reserved by each source-only stage.
pub(crate) fn is_active() -> bool {
    ACTIVE.with(|active| active.get().is_some())
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        ACTIVE.with(|s| s.set(None));
    }
}
fn exceeded() -> io::Error {
    ACTIVE.with(|s| {
        if let Some(mut a) = s.get() {
            a.exhausted = true;
            s.set(Some(a));
        }
    });
    io::Error::new(
        io::ErrorKind::OutOfMemory,
        "Nested semantic validation exhausted its reserved document bytes",
    )
}

pub(crate) fn with_limit<T>(limit: u64, action: impl FnOnce() -> T) -> io::Result<(T, u64)> {
    if limit == 0 {
        return Err(exceeded());
    }
    ACTIVE.with(|s| {
        if s.get().is_some() {
            return Err(io::Error::other("Nested document allowance scope"));
        }
        s.set(Some(Allowance {
            initial: limit,
            remaining: limit,
            child_floor: 0,
            actual_read_bytes: 0,
            exhausted: false,
            arena_remaining: None,
            require_arena: false,
        }));
        Ok(())
    })?;
    let _reset = Reset;
    let result = action();
    let state = ACTIVE.with(|s| s.get().unwrap());
    if state.exhausted {
        Err(exceeded())
    } else {
        Ok((result, state.initial - state.remaining))
    }
}

struct RestoreChildFloor(u64);
impl Drop for RestoreChildFloor {
    fn drop(&mut self) {
        ACTIVE.with(|s| {
            if let Some(mut a) = s.get() {
                // Byte consumption, actual-file observations and a swallowed
                // failure all survive leaving the child, including unwinding.
                a.child_floor = self.0;
                s.set(Some(a));
            }
        });
    }
}
fn child_limit(limit: u64) -> crate::planar::Result<RestoreChildFloor> {
    ACTIVE.with(|s| {
        let mut a = s.get().ok_or_else(|| {
            crate::planar::error(
                "resource_budget",
                "Child source limit requires its outer allowance",
            )
        })?;
        if limit == 0 || a.exhausted {
            let error = exceeded();
            return Err(crate::planar::error("resource_budget", error.to_string()));
        }
        let restore = RestoreChildFloor(a.child_floor);
        a.child_floor = a.child_floor.max(a.remaining.saturating_sub(limit));
        s.set(Some(a));
        Ok(restore)
    })
}

/// Hold one aggregate allowance across source validation and geometry replay.
/// The scope owns no parser arena: each source-only stage reserves its own peak
/// and drops it before geometric work. A nested call enforces its own original
/// ceiling on the same counter. Each reservation is charged once to the total
/// and must fit every active child; leaving a child never refunds its reads.
pub(crate) fn with_budget<T>(
    limit: u64,
    budget: &mut crate::planar::WorkBudget,
    action: impl FnOnce(&mut crate::planar::WorkBudget) -> crate::planar::Result<T>,
) -> crate::planar::Result<T> {
    budget.checkpoint()?;
    if is_active() {
        let _child = child_limit(limit)?;
        let result = action(budget);
        budget.checkpoint()?;
        if ACTIVE.with(|s| s.get().is_some_and(|a| a.exhausted)) {
            return Err(crate::planar::error(
                "resource_budget",
                "Aggregate source-document allowance exhausted",
            ));
        }
        return result;
    }
    let mut actual_read_bytes = 0;
    let scoped = with_limit(limit, || {
        ACTIVE.with(|s| {
            let mut a = s.get().unwrap();
            a.require_arena = true;
            s.set(Some(a));
        });
        let result = action(budget);
        actual_read_bytes = ACTIVE.with(|s| s.get().unwrap().actual_read_bytes);
        result
    });
    // Cancellation/deadline takes precedence even when the source parser also
    // failed. with_limit has already restored the thread-local scope here.
    budget.checkpoint()?;
    let (result, _) = scoped.map_err(|e| crate::planar::error("resource_budget", e.to_string()))?;
    budget.record_completed_source_documents(actual_read_bytes)?;
    result
}

/// Runtime precondition for crate-private geometry-only entrypoints. This is
/// a guard check, not a substitute for the caller's same-operation verification.
pub(crate) fn require_zero_read_guard() -> crate::planar::Result<()> {
    if ACTIVE.with(|s| {
        s.get()
            .is_some_and(|a| !a.exhausted && a.require_arena && a.arena_remaining == Some(0))
    }) {
        Ok(())
    } else {
        Err(crate::planar::error(
            "source_validation_stage",
            "Verified geometry entry requires an active zero-source-read guard",
        ))
    }
}

struct RestoreArena(Option<u64>, bool);
impl Drop for RestoreArena {
    fn drop(&mut self) {
        ACTIVE.with(|s| {
            if let Some(mut a) = s.get() {
                a.arena_remaining = self.0;
                a.require_arena = self.1;
                s.set(Some(a));
            }
        });
    }
}

/// Replay may read meshes/profiles only through their explicit WorkBudget
/// readers; it cannot silently rerun any unbudgeted FS01 document parser.
/// Even a caller swallowing a read error cannot clear this sticky failure.
pub(crate) fn without_source_reads<T>(
    action: impl FnOnce() -> crate::planar::Result<T>,
) -> crate::planar::Result<T> {
    let previous = ACTIVE.with(|s| {
        let mut a = s.get().ok_or_else(|| {
            crate::planar::error(
                "resource_budget",
                "Replay requires an active aggregate source-read scope",
            )
        })?;
        if a.exhausted {
            return Err(crate::planar::error(
                "resource_budget",
                "Source-read allowance already exhausted",
            ));
        }
        let previous = RestoreArena(a.arena_remaining, a.require_arena);
        a.arena_remaining = Some(0);
        a.require_arena = true;
        s.set(Some(a));
        Ok(previous)
    })?;
    let _restore = previous;
    let result = action();
    if ACTIVE.with(|s| s.get().is_some_and(|a| a.exhausted)) {
        Err(crate::planar::error(
            "resource_budget",
            "Source-document read attempted during geometry-only replay",
        ))
    } else {
        result
    }
}

struct EndArena;
impl Drop for EndArena {
    fn drop(&mut self) {
        ACTIVE.with(|s| {
            if let Some(mut a) = s.get() {
                a.arena_remaining = None;
                s.set(Some(a));
            }
        });
    }
}

fn parser_remaining() -> crate::planar::Result<u64> {
    let remaining = ACTIVE
        .with(|s| {
            s.get().and_then(|a| {
                (!a.exhausted && a.arena_remaining.is_none())
                    .then_some(a.remaining.saturating_sub(a.child_floor))
            })
        })
        .ok_or_else(|| {
            crate::planar::error(
                "resource_budget",
                "Source stage requires an unexhausted aggregate scope and no active parser arena",
            )
        })?;
    if remaining == 0 {
        let error = exceeded();
        return Err(crate::planar::error("resource_budget", error.to_string()));
    }
    Ok(remaining)
}

/// The closure returns no source-derived heap storage. Its decoded documents,
/// hashes and parser data must all be dropped before return. The frozen value
/// is borrowed; bindings subsequently built from it are charged by their owner.
/// Work and aggregate reads survive this temporary allocation scope, on errors
/// and cancellation too. An exhausted sub-stage poisons the aggregate scope.
pub(crate) fn source_stage(
    source: &impl serde::Serialize,
    budget: &mut crate::planar::WorkBudget,
    action: impl FnOnce() -> crate::planar::Result<()>,
) -> crate::planar::Result<()> {
    budget.temporary(|budget| {
        budget.canonical_json_scratch(source)?;
        budget.metadata(source)?;
        let remaining = parser_remaining()?;
        let docs = remaining.min(budget.available_bytes()? / 128);
        if docs == 0 {
            return Err(crate::planar::error(
                "resource_budget",
                "No source parser arena fits the remaining budget",
            ));
        }
        budget.charge(docs.saturating_mul(128), docs)?;
        ACTIVE.with(|s| {
            let mut a = s.get().unwrap();
            a.arena_remaining = Some(docs);
            s.set(Some(a));
        });
        let _arena = EndArena;
        let result = action();
        budget.checkpoint()?;
        if ACTIVE.with(|s| s.get().is_some_and(|a| a.exhausted)) {
            return Err(crate::planar::error(
                "resource_budget",
                "Source reads exhausted their reserved parser arena",
            ));
        }
        result?;
        Ok(((), 0))
    })
}

/// Source adaptation which returns owned typed data. The caller supplies every
/// already-owned input used by the action in `source`; its clones/canonical
/// operations are reserved before the action, as in source_stage. Source-derived
/// storage is covered by the bounded parser arena while live. Count the actual
/// typed result before releasing that arena; retain its full metadata reservation.
/// Crate-private: actions must not allocate unrelated/unbounded output.
pub(crate) fn source_stage_retained<T: serde::Serialize>(
    source: &impl serde::Serialize,
    budget: &mut crate::planar::WorkBudget,
    action: impl FnOnce() -> crate::planar::Result<T>,
) -> crate::planar::Result<T> {
    budget.temporary(|budget| {
        budget.canonical_json_scratch(source)?;
        budget.metadata(source)?;
        let remaining = parser_remaining()?;
        let docs = remaining.min(budget.available_bytes()? / 128);
        if docs == 0 {
            return Err(crate::planar::error(
                "resource_budget",
                "No source parser arena fits the remaining budget",
            ));
        }
        budget.charge(docs.saturating_mul(128), docs)?;
        ACTIVE.with(|s| {
            let mut a = s.get().unwrap();
            a.arena_remaining = Some(docs);
            s.set(Some(a));
        });
        let _arena = EndArena;
        let output = action()?;
        budget.checkpoint()?;
        if ACTIVE.with(|s| s.get().is_some_and(|a| a.exhausted)) {
            return Err(crate::planar::error(
                "resource_budget",
                "Source reads exhausted their reserved parser arena",
            ));
        }
        // The typed product is not serialized a second time to size it: the
        // budget reports rather than bounds allocation (planar::budget).
        Ok((output, 0))
    })
}

/// Charge non-file document expansion (e.g. compressed XML) before allocation.
pub(crate) fn reserve(capacity: u64) -> io::Result<()> {
    ACTIVE.with(|s| {
        if let Some(mut a) = s.get() {
            if a.exhausted
                || capacity > a.remaining.saturating_sub(a.child_floor)
                || a.arena_remaining.is_some_and(|n| capacity > n)
                || (a.require_arena && a.arena_remaining.is_none())
            {
                a.exhausted = true;
                s.set(Some(a));
                return Err(exceeded());
            }
            a.remaining -= capacity;
            if let Some(left) = &mut a.arena_remaining {
                *left -= capacity;
            }
            s.set(Some(a));
        }
        Ok(())
    })
}

/// Metadata bounds allocation before reading. A file that grows is refused;
/// duplicate reads each consume the allowance because their parsed copies can
/// coexist. Reads outside a reserved scope keep the caller's normal bound.
pub(crate) fn read(path: &Path, maximum: u64) -> io::Result<Vec<u8>> {
    let file = crate::native_slice::resolver::open(path)?;
    let size = file.metadata()?.len();
    if size > maximum {
        return Err(exceeded());
    }
    let capacity = size.checked_add(1).ok_or_else(exceeded)?;
    reserve(capacity)?;
    let capacity_usize = usize::try_from(capacity).map_err(|_| exceeded())?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity_usize)
        .map_err(|_| exceeded())?;
    file.take(capacity).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Source document changed length during bounded read",
        ));
    }
    ACTIVE.with(|s| {
        if let Some(mut a) = s.get() {
            a.actual_read_bytes = a.actual_read_bytes.checked_add(size).ok_or_else(exceeded)?;
            s.set(Some(a));
        }
        Ok::<(), io::Error>(())
    })?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    fn file() -> Temp {
        let p =
            std::env::temp_dir().join(format!("fslicer-document-budget-{}", uuid::Uuid::new_v4()));
        fs::write(&p, b"{\"name\":\"source\"}").unwrap();
        Temp(p)
    }
    fn work_budget(bytes: u64) -> crate::planar::WorkBudget {
        crate::planar::WorkBudget::with_work_limit(
            &super::super::ResourceBudget {
                memory_bytes: bytes,
                max_input_bytes: 1024 * 1024,
                wall_time_seconds: 10,
                max_candidates: 1,
            },
            10_000_000,
        )
        .unwrap()
    }
    fn parse_file(path: &Path) -> crate::planar::Result<()> {
        let bytes =
            read(path, 1024).map_err(|e| crate::planar::error("resource_budget", e.to_string()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| crate::planar::error("source_json", e.to_string()))?;
        assert_eq!(value["name"], "source");
        Ok(())
    }
    fn frozen_example() -> super::super::FrozenPlan {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example");
        let declaration =
            serde_json::from_slice(&std::fs::read(dir.join("request.json")).unwrap()).unwrap();
        super::super::freeze(&dir, declaration).unwrap()
    }
    #[test]
    fn retained_freeze_keeps_actual_product_and_releases_the_read_scope() {
        let frozen = frozen_example();
        let workspace =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example");
        let mut b = work_budget(64 * 1024 * 1024);
        let created = with_budget(1024 * 1024, &mut b, |b| {
            source_stage_retained(&frozen, b, || {
                super::super::freeze(&workspace, frozen.request().declaration().clone())
                    .map_err(|e| crate::planar::error(&e.code, e.message))
            })
        })
        .unwrap();
        assert_eq!(created, frozen);
        assert!(!is_active());
        with_budget(1024 * 1024, &mut b, |b| {
            source_stage(&created, b, || {
                created
                    .verify()
                    .map_err(|e| crate::planar::error(&e.code, e.message))
            })
        })
        .unwrap();
        assert_eq!(created.request_sha256(), frozen.request_sha256());
        assert!(!is_active());
    }
    #[test]
    fn retained_freeze_charges_repeated_reads_and_observes_mid_freeze_cancellation() {
        let frozen = frozen_example();
        let workspace =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example");
        let mut b = work_budget(64 * 1024 * 1024);
        let mut first_read_cost = 0;
        with_budget(1024 * 1024, &mut b, |b| {
            let initial = ACTIVE.with(|s| s.get().unwrap().remaining);
            let product = source_stage_retained(&frozen, b, || {
                super::super::freeze(&workspace, frozen.request().declaration().clone())
                    .map_err(|e| crate::planar::error(&e.code, e.message))
            })?;
            first_read_cost = initial - ACTIVE.with(|s| s.get().unwrap().remaining);
            drop(product);
            Ok(())
        })
        .unwrap();
        assert!(first_read_cost > 0);
        let before = b.available_bytes().unwrap();
        let err = with_budget(first_read_cost - 1, &mut b, |b| {
            source_stage_retained(&frozen, b, || {
                super::super::freeze(&workspace, frozen.request().declaration().clone())
                    .map_err(|e| crate::planar::error(&e.code, e.message))
            })
        })
        .unwrap_err();
        assert_eq!(err.code, "resource_budget");
        assert_eq!(before, b.available_bytes().unwrap());
        assert!(!is_active());
        let flag = b.cancellation_handle();
        let err = with_budget(1024 * 1024, &mut b, |b| {
            source_stage_retained(&frozen, b, || {
                let actual =
                    super::super::freeze(&workspace, frozen.request().declaration().clone())
                        .map_err(|e| crate::planar::error(&e.code, e.message))?;
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(actual)
            })
        })
        .unwrap_err();
        assert_eq!(err.code, "cancelled");
        assert!(!is_active());
    }
    #[test]
    fn partial_fs01_read_budget_precedes_source_failure_and_cancellation_precedes_both() {
        let frozen = frozen_example();
        let super::super::WorkspaceSource::Engineered { brief, .. } =
            &frozen.request().declaration().source
        else {
            panic!("retained engineered example")
        };
        // Actual adapters::adapt reads the brief then CAD. Admit the whole first
        // document exactly, then refuse CAD before allocation. No fake parser.
        let first = std::fs::metadata(&brief.path).unwrap().len() + 1;
        let mut b = work_budget(64 * 1024 * 1024);
        let error = with_budget(first, &mut b, |b| {
            let error = source_stage(&frozen, b, || {
                frozen
                    .verify()
                    .map_err(|e| crate::planar::error("retained_source_failure", e.message))
            })
            .unwrap_err();
            assert_eq!(error.code, "resource_budget");
            let a = ACTIVE.with(|s| s.get().unwrap());
            assert_eq!(a.initial - a.remaining, first);
            assert_eq!(a.remaining, 0);
            assert!(a.exhausted);
            Err::<(), _>(error)
        })
        .unwrap_err();
        assert_eq!(error.code, "resource_budget");
        assert!(!is_active());
        let mut b = work_budget(64 * 1024 * 1024);
        let flag = b.cancellation_handle();
        let error = with_budget(first, &mut b, |b| {
            source_stage(&frozen, b, || {
                let failure = frozen.verify().unwrap_err();
                assert!(ACTIVE.with(|s| s.get().unwrap().exhausted));
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(crate::planar::error(
                    "retained_source_failure",
                    failure.message,
                ))
            })
        })
        .unwrap_err();
        assert_eq!(error.code, "cancelled");
        assert!(!is_active());
    }
    #[test]
    fn verified_entry_guard_requires_geometry_phase_and_drops_after_return() {
        let file = file();
        let mut b = work_budget(64 * 1024 * 1024);
        assert_eq!(
            require_zero_read_guard().unwrap_err().code,
            "source_validation_stage"
        );
        with_budget(1024 * 1024, &mut b, |b| {
            source_stage(&(), b, || {
                assert!(require_zero_read_guard().is_err());
                parse_file(&file.0)
            })?;
            assert!(require_zero_read_guard().is_err());
            without_source_reads(require_zero_read_guard)?;
            assert!(require_zero_read_guard().is_err());
            Ok(())
        })
        .unwrap();
        assert!(require_zero_read_guard().is_err());
        assert!(!is_active());
    }
    #[test]
    fn source_arena_ends_before_retained_polygon_allocation() {
        use crate::planar::{self as p, Point, Ring};
        let file = file();
        let mut b = work_budget(64 * 1024 * 1024);
        let geometry = with_budget(1024 * 1024, &mut b, |b| {
            source_stage(&serde_json::json!({"source": "retained"}), b, || {
                parse_file(&file.0)
            })?;
            // Almost all available memory WAS reserved for parsing; this real
            // polygon now succeeds after that arena ends, with no refunded work.
            without_source_reads(|| {
                p::PolygonSet::from_rings(
                    vec![Ring {
                        points: vec![
                            Point { x: 0, y: 0 },
                            Point { x: 10_000, y: 0 },
                            Point {
                                x: 10_000,
                                y: 20_000,
                            },
                            Point { x: 0, y: 20_000 },
                        ],
                    }],
                    &p::AccuracyPolicy::default(),
                    b,
                )
            })
        })
        .unwrap();
        assert_eq!(geometry.regions.len(), 1);
        assert_eq!(geometry.regions[0].outer.points.len(), 4);
        with_budget(1024 * 1024, &mut b, |b| {
            source_stage(&(), b, || parse_file(&file.0))
        })
        .unwrap();
        assert_eq!(
            geometry.regions[0].outer.points[2],
            Point {
                x: 10_000,
                y: 20_000
            }
        );
    }
    #[test]
    fn stage_reads_are_aggregate_sticky_and_replay_cannot_reopen_documents() {
        let file = file();
        let cap = std::fs::metadata(&file.0).unwrap().len() + 1;
        let mut b = work_budget(64 * 1024 * 1024);
        let error = with_budget(2 * cap - 1, &mut b, |b| {
            source_stage(&(), b, || parse_file(&file.0))?;
            // A nested scope cannot replenish the aggregate read allowance.
            with_budget(1024 * 1024, b, |b| {
                source_stage(&(), b, || parse_file(&file.0))
            })
        })
        .unwrap_err();
        assert_eq!(error.code, "resource_budget");
        assert!(!is_active());
        let error = with_budget(1024 * 1024, &mut b, |b| {
            source_stage(&(), b, || parse_file(&file.0))?;
            without_source_reads(|| {
                assert!(read(&file.0, 1024).is_err());
                Ok(()) // Deliberately swallowed IO error cannot create success.
            })
        })
        .unwrap_err();
        assert_eq!(error.code, "resource_budget");
        assert!(!is_active());
        assert_eq!(b.completed_source_document_bytes(), 0);
        // A separate explicit operation can read again after the guard drops.
        with_budget(1024 * 1024, &mut b, |b| {
            source_stage(&(), b, || parse_file(&file.0))
        })
        .unwrap();
        assert_eq!(b.completed_source_document_bytes(), cap - 1);
        with_budget(2 * cap, &mut b, |b| {
            source_stage(&(), b, || parse_file(&file.0))?;
            with_budget(1024 * 1024, b, |b| {
                source_stage(&(), b, || parse_file(&file.0))
            })
        })
        .unwrap();
        assert_eq!(b.completed_source_document_bytes(), 3 * (cap - 1));
    }
    #[test]
    fn child_ceilings_share_one_total_and_bound_parser_arenas() {
        let file = file();
        let bytes = fs::metadata(&file.0).unwrap().len();
        let one = bytes + 1; // unchanged bounded-reader EOF reservation
        let mut b = work_budget(64 * 1024 * 1024);
        with_budget(3 * one, &mut b, |b| {
            with_budget(one, b, |b| {
                source_stage(&(), b, || {
                    assert_eq!(ACTIVE.with(|s| s.get().unwrap().arena_remaining), Some(one));
                    parse_file(&file.0)
                })
            })?;
            assert_eq!(ACTIVE.with(|s| s.get().unwrap().remaining), 2 * one);
            // Different original child ceiling. A larger nested request cannot
            // replenish its parent's remaining allowance.
            with_budget(2 * one, b, |b| {
                source_stage(&(), b, || parse_file(&file.0))?;
                with_budget(100 * one, b, |b| {
                    source_stage(&(), b, || parse_file(&file.0))
                })
            })?;
            let state = ACTIVE.with(|s| s.get().unwrap());
            assert_eq!(state.remaining, 0);
            assert_eq!(state.child_floor, 0);
            assert_eq!(state.actual_read_bytes, 3 * bytes);
            Ok(())
        })
        .unwrap();
        assert_eq!(b.completed_source_document_bytes(), 3 * bytes);
        assert!(!is_active());

        for (total, child, expected_successes) in [
            (3 * one, one - 1, 0),
            (3 * one, one, 1),
            (3 * one - 1, 3 * one, 2),
        ] {
            let mut b = work_budget(64 * 1024 * 1024);
            let mut successes = 0;
            let err = with_budget(total, &mut b, |b| {
                let child_error = with_budget(child, b, |b| {
                    for _ in 0..3 {
                        source_stage(&(), b, || parse_file(&file.0))?;
                        successes += 1;
                    }
                    Ok(())
                })
                .unwrap_err();
                assert_eq!(child_error.code, "resource_budget");
                // An exhausted child poisons the total even if its caller
                // swallows the error and its floor has already been restored.
                assert_eq!(ACTIVE.with(|s| s.get().unwrap().child_floor), 0);
                Ok(())
            })
            .unwrap_err();
            assert_eq!(err.code, "resource_budget");
            assert_eq!(successes, expected_successes);
            assert!(!is_active());
        }
    }

    #[test]
    fn child_floor_unwind_restores_no_bytes_and_keeps_zero_read_guard() {
        let file = file();
        let one = fs::metadata(&file.0).unwrap().len() + 1;
        let mut b = work_budget(64 * 1024 * 1024);
        with_budget(3 * one, &mut b, |b| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = with_budget(one, b, |b| -> crate::planar::Result<()> {
                    source_stage(&(), b, || parse_file(&file.0))?;
                    panic!("unwind after one real source read");
                });
            }));
            assert!(result.is_err());
            let state = ACTIVE.with(|s| s.get().unwrap());
            assert_eq!(state.child_floor, 0);
            assert_eq!(state.remaining, 2 * one);
            assert!(state.arena_remaining.is_none());
            source_stage(&(), b, || parse_file(&file.0))?;
            without_source_reads(|| {
                assert!(read(&file.0, 1024).is_err());
                Ok(())
            })
        })
        .unwrap_err();
        assert!(!is_active());
    }

    #[test]
    fn real_fs01_child_limit_is_not_replaced_by_a_larger_parent() {
        let frozen = frozen_example();
        let original = serde_json::to_vec(&frozen).unwrap();
        let mut measured = work_budget(64 * 1024 * 1024);
        let mut cost = 0;
        with_budget(
            frozen.request().declaration().resources.max_input_bytes,
            &mut measured,
            |b| {
                let before = ACTIVE.with(|s| s.get().unwrap().remaining);
                source_stage(&frozen, b, || {
                    frozen
                        .verify()
                        .map_err(|e| crate::planar::error(&e.code, e.message))
                })?;
                cost = before - ACTIVE.with(|s| s.get().unwrap().remaining);
                Ok(())
            },
        )
        .unwrap();
        assert!(cost > 1);
        let actual = measured.completed_source_document_bytes();
        assert!(actual > 0 && actual < cost);
        let mut b = work_budget(64 * 1024 * 1024);
        with_budget(2 * cost, &mut b, |b| {
            for _ in 0..2 {
                with_budget(cost, b, |b| {
                    source_stage(&frozen, b, || {
                        assert_eq!(
                            ACTIVE.with(|s| s.get().unwrap().arena_remaining),
                            Some(cost)
                        );
                        frozen
                            .verify()
                            .map_err(|e| crate::planar::error(&e.code, e.message))
                    })
                })?;
            }
            assert_eq!(ACTIVE.with(|s| s.get().unwrap().remaining), 0);
            Ok(())
        })
        .unwrap();
        assert_eq!(b.completed_source_document_bytes(), 2 * actual);
        let mut b = work_budget(64 * 1024 * 1024);
        let err = with_budget(2 * cost, &mut b, |b| {
            with_budget(cost - 1, b, |b| {
                source_stage(&frozen, b, || {
                    frozen
                        .verify()
                        .map_err(|e| crate::planar::error(&e.code, e.message))
                })
            })
        })
        .unwrap_err();
        assert_eq!(err.code, "resource_budget");
        assert_eq!(serde_json::to_vec(&frozen).unwrap(), original);
        assert!(!is_active());
    }

    #[test]
    fn source_stage_keeps_work_cancellation_and_primary_source_errors() {
        let file = file();
        let mut cancelled = work_budget(64 * 1024 * 1024);
        cancelled.cancel();
        let error = with_budget(1024 * 1024, &mut cancelled, |b| {
            source_stage(&(), b, || parse_file(&file.0))
        })
        .unwrap_err();
        assert_eq!(error.code, "cancelled");
        let mut interrupted = work_budget(64 * 1024 * 1024);
        let flag = interrupted.cancellation_handle();
        let error = with_budget(1024 * 1024, &mut interrupted, |b| {
            source_stage(&(), b, || {
                parse_file(&file.0)?;
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            })
        })
        .unwrap_err();
        assert_eq!(error.code, "cancelled");
        assert!(!is_active());
        std::fs::write(&file.0, b"{").unwrap();
        let mut b = work_budget(64 * 1024 * 1024);
        assert_eq!(
            with_budget(1024 * 1024, &mut b, |b| source_stage(
                &(),
                b,
                || parse_file(&file.0)
            ))
            .unwrap_err()
            .code,
            "source_json"
        );
        assert!(!is_active());
    }
    #[test]
    fn repeated_documents_consume_reserved_bytes_and_limit_never_changes_source() {
        let p = file();
        let original = fs::read(&p.0).unwrap();
        let cap = original.len() as u64 + 1;
        let (rows, used) = with_limit(2 * cap, || {
            (read(&p.0, 100).unwrap(), read(&p.0, 100).unwrap())
        })
        .unwrap();
        assert_eq!(used, 2 * cap);
        assert_eq!(rows, (original.clone(), original.clone()));
        let error = with_limit(2 * cap - 1, || {
            read(&p.0, 100).unwrap();
            assert!(read(&p.0, 100).is_err());
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
        assert_eq!(fs::read(&p.0).unwrap(), original);
        assert_eq!(read(&p.0, 100).unwrap(), original);
    }
    #[test]
    fn unwinding_clears_scope_and_nested_or_oversized_reads_stay_refused() {
        let p = file();
        let result = std::panic::catch_unwind(|| {
            let _ = with_limit(100, || {
                assert!(with_limit(100, || ()).is_err());
                panic!("controlled unwind");
            });
        });
        assert!(result.is_err());
        assert!(with_limit(100, || read(&p.0, 100)).unwrap().0.is_ok());
        assert!(read(&p.0, 1).is_err());
        assert!(with_limit(1, || read(&p.0, 100)).is_err());
    }
    #[test]
    fn cad_export_report_read_cannot_escape_reserved_document_allowance() {
        use serde_json::{Value, json};
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/manufacturing/example/cad");
        let mut cad: Value =
            serde_json::from_slice(&fs::read(root.join("opening.cad-part.json")).unwrap()).unwrap();
        fn absolute(value: &mut Value, root: &Path) {
            if value.get("path").is_some() && value.get("sha256").is_some() {
                value["path"] = json!(
                    root.join(value["path"].as_str().unwrap())
                        .canonicalize()
                        .unwrap()
                );
            } else if let Some(rows) = value.as_object_mut() {
                for v in rows.values_mut() {
                    absolute(v, root);
                }
            } else if let Some(rows) = value.as_array_mut() {
                for v in rows {
                    absolute(v, root);
                }
            }
        }
        absolute(&mut cad, &root);
        let report = file();
        let bytes=serde_json::to_vec(&json!({"ok":true,"intersections":{"status":"clear","complete":true},
            "gates":{"watertight":true,"outward_winding":true,"finite":true,"nondegenerate":true,"duplicate_faces":true,"self_intersections":true},
            "source_sha256":cad["exports"][0]["file"]["sha256"],"padding":"x".repeat(4096)})).unwrap();
        fs::write(&report.0, &bytes).unwrap();
        cad["checks"]["export_check"] =
            serde_json::to_value(crate::evidence::artifact(&report.0).unwrap()).unwrap();
        let record = file();
        let doc = serde_json::to_vec(&cad).unwrap();
        fs::write(&record.0, &doc).unwrap();
        assert!(
            with_limit((doc.len() + bytes.len() + 2) as u64, || {
                crate::docs_cad::validate(&record.0, true)
            })
            .unwrap()
            .0
            .is_ok()
        );
        let error = with_limit(doc.len() as u64 + 1, || {
            crate::docs_cad::validate(&record.0, true).map(|_| ())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
    }
    #[test]
    fn compressed_model_xml_is_charged_before_expansion_and_repeated_reads() {
        use crate::manufacturing::{Geometry, IDENTITY, ResourceBudget};
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/fslicer/planar/fixtures/designed-pins.3mf");
        let g = Geometry {
            artifact: crate::evidence::artifact(&path).unwrap(),
            units: "mm".into(),
            source_to_part: IDENTITY,
            part_to_plate: IDENTITY,
        };
        let r = ResourceBudget {
            memory_bytes: 1_000_000,
            max_input_bytes: 1_000_000,
            wall_time_seconds: 10,
            max_candidates: 1,
        };
        let (ok, used) =
            with_limit(1_000_000, || super::super::geometry_input::units(&g, &r)).unwrap();
        assert!(ok.is_ok());
        assert!(used > fs::metadata(&path).unwrap().len());
        assert_eq!(
            with_limit(used - 1, || super::super::geometry_input::units(&g, &r))
                .unwrap_err()
                .kind(),
            io::ErrorKind::OutOfMemory
        );
        assert_eq!(
            with_limit(2 * used - 1, || {
                super::super::geometry_input::units(&g, &r).unwrap();
                let _ = super::super::geometry_input::units(&g, &r);
            })
            .unwrap_err()
            .kind(),
            io::ErrorKind::OutOfMemory
        );
    }
}
