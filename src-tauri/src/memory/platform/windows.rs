//! Windows `VirtualAlloc` / `VirtualLock` wrapper.

use std::ffi::c_void;
use std::ptr::NonNull;

use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualLock,
    VirtualUnlock,
};

use crate::memory::error::MemoryLockError;

/// Gets zeroed memory pages with room for `length` bytes, which hold nothing else.
///
/// The caller must give them back with `free_pages`.
pub(crate) fn allocate_pages(length: usize) -> Result<NonNull<u8>, MemoryLockError> {
    // SAFETY: new pages at a place that the system chooses touch no existing memory.
    let pointer = unsafe { VirtualAlloc(None, length, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    NonNull::new(pointer.cast()).ok_or_else(super::out_of_memory)
}

/// Gives pages back to the system.
///
/// # Safety
/// `pointer` and `length` must match a prior successful `allocate_pages` call, and nothing may use the
/// pages any more.
pub(crate) unsafe fn free_pages(pointer: NonNull<u8>, _length: usize) {
    // SAFETY: caller guarantees that the pages are from `allocate_pages`. Windows knows how many they
    // are, and the size must be 0 to release them all.
    let result = unsafe { VirtualFree(pointer.as_ptr().cast(), 0, MEM_RELEASE) };
    debug_assert!(
        result.is_ok(),
        "pages from `allocate_pages` can be freed: {result:?}"
    );
}

/// Locks `length` bytes starting at `pointer` into physical memory via
/// `VirtualLock`.
///
/// # Safety
/// `pointer` must be the start of a live allocation of at least `length`
/// bytes.
pub(crate) unsafe fn lock_memory(pointer: *mut u8, length: usize) -> Result<(), MemoryLockError> {
    #[cfg(test)]
    allow_many_open_vaults();

    // SAFETY: caller guarantees `pointer` starts a live allocation of at
    // least `length` bytes. `VirtualLock` does not dereference it as data.
    let result = unsafe { VirtualLock(pointer as *const c_void, length) };
    if result.is_ok() {
        Ok(())
    } else {
        Err(super::lock_failure())
    }
}

/// Unlocks `length` bytes starting at `pointer`, and everything else on their pages. Does nothing if
/// they aren't locked.
///
/// # Safety
/// `pointer` must be the start of a live allocation of at least `length`
/// bytes.
pub(crate) unsafe fn unlock_memory(pointer: *mut u8, length: usize) {
    // SAFETY: caller guarantees that the bytes are live. `VirtualUnlock` does not touch their contents.
    let _ = unsafe { VirtualUnlock(pointer as *const c_void, length) };
}

/// Raises how much memory this process may lock.
///
/// Windows allows less than 200 KB, which is plenty for the one vault that the app has open. The
/// tests have a vault open on every processor core.
#[cfg(test)]
fn allow_many_open_vaults() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

    const MINIMUM_BYTES: usize = 16 * 1024 * 1024;
    const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
    static RAISE_LIMIT: std::sync::Once = std::sync::Once::new();

    RAISE_LIMIT.call_once(|| {
        // SAFETY: the handle always refers to this process, and the call only changes its limits.
        unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), MINIMUM_BYTES, MAXIMUM_BYTES) }
            .expect("the limit for locked memory must be raised");
    });
}

/// Asks Windows if the page that `pointer` is on is locked.
#[cfg(test)]
pub(crate) fn is_locked(pointer: *const u8) -> bool {
    use windows::Win32::System::ProcessStatus::{
        PSAPI_WORKING_SET_EX_INFORMATION, QueryWorkingSetEx,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    /// The place of `Locked` in the flags that Windows gives for a page.
    const LOCKED_BIT: usize = 1 << 22;

    let mut page = PSAPI_WORKING_SET_EX_INFORMATION {
        VirtualAddress: pointer as *mut c_void,
        ..Default::default()
    };
    // SAFETY: `page` is one entry of the given size, and the call only writes to that entry.
    unsafe {
        QueryWorkingSetEx(
            GetCurrentProcess(),
            &raw mut page as *mut c_void,
            size_of::<PSAPI_WORKING_SET_EX_INFORMATION>() as u32,
        )
    }
    .expect("Windows must tell about a page of this process");
    // SAFETY: every way to read these flags is a plain number, so all values are valid.
    let flags = unsafe { page.VirtualAttributes.Flags };
    flags & LOCKED_BIT != 0
}

pub(super) fn platform_failure_message() -> String {
    String::from(
        "Cannot lock session keys in memory (system working set quota exceeded). Try closing other applications or restarting Arx Runa.",
    )
}
