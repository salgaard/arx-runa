//! Platform-specific memory locking primitives.
//!
//! All unsafe code touching `mlock` / `VirtualLock` lives in inner
//! submodules. This module only re-exports the functions consumed by
//! `key_pages`.

use crate::memory::error::MemoryLockError;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(test)]
pub(crate) use fault_injection::{
    clear_last_release_snapshot, is_force_lock_failure, record_release_snapshot,
    set_force_lock_failure, take_last_release_snapshot,
};
#[cfg(all(test, not(target_os = "macos")))]
pub(crate) use system::is_locked;
pub(crate) use system::{allocate_pages, free_pages, lock_memory, unlock_memory};
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub(crate) fn lock_failure() -> MemoryLockError {
    MemoryLockError::PlatformFailure {
        platform_message: system::platform_failure_message(),
    }
}

fn out_of_memory() -> MemoryLockError {
    MemoryLockError::PlatformFailure {
        platform_message: String::from(
            "Cannot get memory for the session keys. Close other applications and try again.",
        ),
    }
}

#[cfg(test)]
mod fault_injection {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static FORCE_LOCK_FAILURE: Cell<bool> = const { Cell::new(false) };
        static LAST_RELEASE_SNAPSHOT: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    }

    pub(crate) fn set_force_lock_failure(value: bool) {
        FORCE_LOCK_FAILURE.with(|cell| cell.set(value));
    }

    pub(crate) fn is_force_lock_failure() -> bool {
        FORCE_LOCK_FAILURE.with(|cell| cell.get())
    }

    pub(crate) fn clear_last_release_snapshot() {
        LAST_RELEASE_SNAPSHOT.with(|snapshot| snapshot.replace(None));
    }

    pub(crate) fn take_last_release_snapshot() -> Option<Vec<u8>> {
        LAST_RELEASE_SNAPSHOT.with(|snapshot| snapshot.borrow_mut().take())
    }

    pub(crate) unsafe fn record_release_snapshot(pointer: *const u8, length: usize) {
        // SAFETY: caller guarantees pointer points to a live allocation with
        // at least `length` bytes while this snapshot is taken.
        let bytes = unsafe { std::slice::from_raw_parts(pointer, length).to_vec() };
        LAST_RELEASE_SNAPSHOT.with(|snapshot| snapshot.replace(Some(bytes)));
    }
}
