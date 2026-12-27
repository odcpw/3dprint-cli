//! Test-only requested-heap instrumentation for the pinned closed polygon engine.
//! Included only by polygon.rs under cfg(test); no production allocator changes.
//!
//! Each block carries an epoch header so a free/realloc of a pre-window block
//! cannot subtract from measured live bytes. TLS is const Cell storage with no
//! destructor or allocation; hooks neither format, panic, lock nor allocate.
//! The backend is synchronous: only the current thread's window is observed.
//! Instrumentation headers/padding are excluded, exactly as allocator metadata
//! is excluded from backend_bytes. Requested payloads, including all moving
//! realloc old+new overlap and std sort scratch, are counted without sampling.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::marker::PhantomData;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Counts {
    pub live_bytes: u64,
    pub peak_bytes: u64,
    pub allocations: u64,
    pub moving_reallocations: u64,
    pub invalid: bool,
}
#[derive(Clone, Copy)]
struct State {
    epoch: u64,
    active: bool,
    counts: Counts,
}
const IDLE: State = State {
    epoch: 0,
    active: false,
    counts: Counts {
        live_bytes: 0,
        peak_bytes: 0,
        allocations: 0,
        moving_reallocations: 0,
        invalid: false,
    },
};
thread_local! {
    static STATE: Cell<State> = const { Cell::new(IDLE) };
}
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct Header {
    epoch: u64,
}
fn combined(layout: Layout) -> Option<(Layout, usize)> {
    Layout::new::<Header>()
        .extend(layout)
        .ok()
        .map(|(layout, offset)| (layout.pad_to_align(), offset))
}
fn epoch() -> u64 {
    STATE
        .try_with(|s| {
            let s = s.get();
            if s.active { s.epoch } else { 0 }
        })
        .unwrap_or(0)
}
fn allocated(tag: u64, bytes: usize) {
    let _ = STATE.try_with(|slot| {
        let mut s = slot.get();
        if s.active && tag == s.epoch {
            match (
                s.counts.live_bytes.checked_add(bytes as u64),
                s.counts.allocations.checked_add(1),
            ) {
                (Some(live), Some(allocations)) => {
                    s.counts.live_bytes = live;
                    s.counts.peak_bytes = s.counts.peak_bytes.max(live);
                    s.counts.allocations = allocations;
                }
                _ => s.counts.invalid = true,
            }
            slot.set(s);
        }
    });
}
fn freed(tag: u64, bytes: usize) {
    let _ = STATE.try_with(|slot| {
        let mut s = slot.get();
        if s.active && tag == s.epoch {
            match s.counts.live_bytes.checked_sub(bytes as u64) {
                Some(live) => s.counts.live_bytes = live,
                None => s.counts.invalid = true,
            }
            slot.set(s);
        }
    });
}
fn moved() {
    let _ = STATE.try_with(|slot| {
        let mut s = slot.get();
        if s.active {
            match s.counts.moving_reallocations.checked_add(1) {
                Some(n) => s.counts.moving_reallocations = n,
                None => s.counts.invalid = true,
            }
            slot.set(s);
        }
    });
}

struct MovingCounter;
#[global_allocator]
static ALLOCATOR: MovingCounter = MovingCounter;

// SAFETY: each returned user pointer is derived from one System allocation with
// Layout::extend's alignment/offset. Header and user ranges are disjoint. Every
// dealloc reconstructs exactly that allocation's base/layout; realloc preserves
// alignment, copies at most min(old,new) payload bytes and frees the old block
// only after successful allocation/copy. Hooks are nonallocating and nonpanicking.
unsafe impl GlobalAlloc for MovingCounter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some((full, offset)) = combined(layout) else {
            return ptr::null_mut();
        };
        // SAFETY: full is a valid, nonzero layout, including the epoch header.
        let base = unsafe { System.alloc(full) };
        if base.is_null() {
            return base;
        }
        let tag = epoch();
        // SAFETY: full starts at Header alignment and has Header-sized storage;
        // offset locates the separately aligned requested user region within it.
        let user = unsafe {
            base.cast::<Header>().write(Header { epoch: tag });
            base.add(offset)
        };
        allocated(tag, layout.size());
        user
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let Some((full, offset)) = combined(layout) else {
            return ptr::null_mut();
        };
        // SAFETY: full is valid; zeroing it also zeroes the complete user region.
        let base = unsafe { System.alloc_zeroed(full) };
        if base.is_null() {
            return base;
        }
        let tag = epoch();
        // SAFETY: the header write is wholly before the aligned user region and
        // therefore preserves the requested region's zero initialization.
        let user = unsafe {
            base.cast::<Header>().write(Header { epoch: tag });
            base.add(offset)
        };
        allocated(tag, layout.size());
        user
    }

    unsafe fn dealloc(&self, user: *mut u8, layout: Layout) {
        // A valid block from this allocator necessarily has a valid full layout.
        // Abort, without unwinding/allocating, if that caller invariant is broken.
        let Some((full, offset)) = combined(layout) else {
            std::process::abort();
        };
        // SAFETY: GlobalAlloc's caller supplies a live block and original layout.
        // Subtracting its known offset recovers its aligned, initialized header.
        let (base, tag) = unsafe {
            let base = user.sub(offset);
            (base, base.cast::<Header>().read().epoch)
        };
        // SAFETY: this is precisely the base/layout passed to System.alloc.
        unsafe { System.dealloc(base, full) };
        freed(tag, layout.size());
    }

    unsafe fn realloc(&self, user: *mut u8, old: Layout, new_size: usize) -> *mut u8 {
        let Ok(new) = Layout::from_size_align(new_size, old.align()) else {
            return ptr::null_mut();
        };
        // SAFETY: new is valid and preserves the original required alignment.
        // Use our allocation path so the new payload is charged while the OLD
        // allocation is still live. Never delegate to an in-place System.realloc.
        let replacement = unsafe { self.alloc(new) };
        if replacement.is_null() {
            return replacement;
        } // old block stays valid
        moved();
        // SAFETY: distinct System allocations cannot overlap. Both payloads are
        // valid for min(old,new) bytes. Raw u8 copying preserves uninitialized
        // bytes without reading them as values; old is freed exactly once after.
        unsafe {
            ptr::copy_nonoverlapping(user, replacement, old.size().min(new_size));
            self.dealloc(user, old);
        }
        replacement
    }
}

struct Window {
    previous: State,
    epoch: u64,
    armed: bool,
    // A measurement guard may never be moved to another thread's TLS.
    _thread: PhantomData<Rc<()>>,
}
impl Window {
    fn start() -> Self {
        let previous = STATE.with(Cell::get);
        assert!(
            !previous.active,
            "nested allocation measurement is unsupported"
        );
        let epoch = NEXT_EPOCH
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("allocation measurement epoch overflow");
        STATE.with(|s| {
            s.set(State {
                epoch,
                active: true,
                ..IDLE
            })
        });
        Self {
            previous,
            epoch,
            armed: true,
            _thread: PhantomData,
        }
    }
    fn finish(mut self) -> Counts {
        let state = STATE.with(Cell::get);
        assert!(state.active && state.epoch == self.epoch);
        STATE.with(|s| s.set(self.previous));
        self.armed = false;
        state.counts
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        if self.armed {
            // Also runs when a backend assertion/panic unwinds through measure.
            // No diagnostic allocation is made while restoring the prior state.
            let _ = STATE.try_with(|s| s.set(self.previous));
        }
    }
}
pub(super) fn measure<T>(operation: impl FnOnce() -> T) -> (T, Counts) {
    let window = Window::start();
    let output = operation();
    (output, window.finish())
}

#[test]
fn epoch_window_counts_moving_peak_alignment_zeroing_and_survivors_exactly() {
    let outside = vec![1u8; 123];
    let (block, counts) = measure(|| {
        drop(outside); // freeing a pre-window block must not debit this window
        let old = Layout::from_size_align(32, 64).unwrap();
        // SAFETY: valid layouts; both allocation results are checked before
        // pointer access. Ownership of the successful realloc result escapes
        // this closure, then is deallocated exactly once with its new layout.
        unsafe {
            let p = std::alloc::alloc_zeroed(old);
            assert!(!p.is_null());
            assert_eq!(p as usize % 64, 0);
            for i in 0..32 {
                assert_eq!(*p.add(i), 0);
            }
            p.write(77);
            let moved = std::alloc::realloc(p, old, 96);
            assert!(!moved.is_null());
            assert_ne!(moved, p);
            assert_eq!(moved as usize % 64, 0);
            assert_eq!(moved.read(), 77);
            moved
        }
    });
    assert!(!counts.invalid);
    assert_eq!(counts.allocations, 2);
    assert_eq!(counts.moving_reallocations, 1);
    assert_eq!(counts.peak_bytes, 32 + 96);
    assert_eq!(counts.live_bytes, 96);
    // SAFETY: block is the unique live 96-byte allocation returned above.
    unsafe { std::alloc::dealloc(block, Layout::from_size_align(96, 64).unwrap()) };
    let (_, next) = measure(|| ());
    assert_eq!(next.live_bytes, 0);
    assert_eq!(next.peak_bytes, 0);
}

#[test]
fn allocation_window_restores_after_unwind_and_ignores_other_threads() {
    let failed = std::panic::catch_unwind(|| measure(|| panic!("measurement unwind witness")));
    assert!(failed.is_err());
    assert!(!STATE.with(|s| s.get().active));
    // Prepare a second thread before enabling this thread's window. A constant
    // atomic handshake avoids measuring lazy parking/barrier initialization.
    let signal = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
    let other = signal.clone();
    let thread = std::thread::spawn(move || {
        while other.load(Ordering::Acquire) == 0 {
            std::hint::spin_loop();
        }
        let bytes = std::hint::black_box(vec![3u8; 4096]);
        std::hint::black_box(bytes.as_ptr());
        drop(bytes);
        other.store(2, Ordering::Release);
    });
    let (_, counts) = measure(|| {
        signal.store(1, Ordering::Release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while signal.load(Ordering::Acquire) != 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "measurement peer did not complete"
            );
            std::hint::spin_loop();
        }
    });
    thread.join().unwrap();
    assert!(!counts.invalid);
    assert_eq!(counts.peak_bytes, 0);
    assert_eq!(counts.allocations, 0);
}
