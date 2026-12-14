//! The heap cap: every allocation of the program passes through here, and in the helper alone
//! it is counted against a cap the helper sets before it reads a file. Past the cap, or when the
//! system refuses memory, the helper ends at once with an exit code that says which. The cap is
//! sized from the machine's memory, which is asked of the system here too.
//!
//! Counted are the bytes asked for, not pages touched, so the cap holds before the system has
//! committed anything.
#![cfg_attr(
    any(
        test,
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "android"
    ),
    allow(dead_code)
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering::Relaxed};

use super::{EXIT_HEAP, EXIT_SYSTEM_MEMORY};

/// Zero everywhere but in a helper.
static CAP: AtomicUsize = AtomicUsize::new(0);
/// What the helper holds, counted from when the cap was set; what it held before and freed after
/// takes this below the truth by that little, never above it.
static HELD: AtomicIsize = AtomicIsize::new(0);

pub(crate) struct Capped;

// Not in this crate's own unit tests, which also link this crate built plainly, allocator and all.
#[cfg(not(any(
    test,
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "android"
)))]
#[global_allocator]
static HEAP: Capped = Capped;

/// Counts the heap of this process from now on, and ends it past `bytes`.
pub(crate) fn cap(bytes: u64) {
    HELD.store(0, Relaxed);
    CAP.store(usize::try_from(bytes).unwrap_or(usize::MAX).max(1), Relaxed);
}

fn counting() -> bool {
    CAP.load(Relaxed) != 0
}

fn charge(n: usize) {
    let cap = CAP.load(Relaxed);
    if cap == 0 {
        return;
    }
    let n = isize::try_from(n).unwrap_or(isize::MAX);
    let held = HELD.fetch_add(n, Relaxed).saturating_add(n);
    if held > isize::try_from(cap).unwrap_or(isize::MAX) {
        end(EXIT_HEAP);
    }
}

fn refund(n: usize) {
    if counting() {
        HELD.fetch_sub(isize::try_from(n).unwrap_or(isize::MAX), Relaxed);
    }
}

/// The machine's memory, where the system says it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn physical_memory() -> Option<u64> {
    use nix::libc::{_SC_PAGESIZE, _SC_PHYS_PAGES, sysconf};
    // SAFETY: `sysconf` takes and returns integers only.
    let (pages, size) = unsafe { (sysconf(_SC_PHYS_PAGES), sysconf(_SC_PAGESIZE)) };
    u64::try_from(pages)
        .ok()?
        .checked_mul(u64::try_from(size).ok()?)
}

/// The machine's memory, which this system is not asked.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn physical_memory() -> Option<u64> {
    None
}

/// Ends the process without running anything more: no destructor, handler or allocation, and no
/// abort, which some systems report as a crash.
pub(crate) fn end(code: i32) -> ! {
    // SAFETY: `_exit` takes no pointer and does not return.
    #[cfg(unix)]
    unsafe {
        nix::libc::_exit(code);
    }
    #[cfg(not(unix))]
    {
        let _ = code;
        std::process::abort();
    }
}

// SAFETY: every call is passed to `System` unchanged; this only counts sizes, and may end the
// process instead of returning.
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        charge(layout.size());
        // SAFETY: the caller's contract, passed on.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() && counting() {
            end(EXIT_SYSTEM_MEMORY);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        charge(layout.size());
        // SAFETY: the caller's contract, passed on.
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() && counting() {
            end(EXIT_SYSTEM_MEMORY);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) };
        refund(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old = layout.size();
        if new_size > old {
            charge(new_size - old);
        }
        // SAFETY: the caller's contract, passed on.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            if counting() {
                end(EXIT_SYSTEM_MEMORY);
            }
            if new_size > old {
                refund(new_size - old);
            }
        } else if new_size < old {
            refund(old - new_size);
        }
        p
    }
}
