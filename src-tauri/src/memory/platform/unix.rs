//! POSIX `mmap` / `mlock` wrapper.
//!
//! Covers both Linux and macOS. The calls have identical signatures on both
//! targets.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::memory::error::MemoryLockError;

/// Gets zeroed memory pages with room for `length` bytes, which hold nothing else.
///
/// The caller must give them back with `free_pages`.
pub(crate) fn allocate_pages(length: usize) -> Result<NonNull<u8>, MemoryLockError> {
    // SAFETY: a new private mapping at a place that the system chooses touches no existing memory.
    let pointer = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if pointer == libc::MAP_FAILED {
        return Err(super::out_of_memory());
    }
    NonNull::new(pointer.cast()).ok_or_else(super::out_of_memory)
}

/// Gives pages back to the system.
///
/// # Safety
/// `pointer` and `length` must match a prior successful `allocate_pages` call, and nothing may use the
/// pages any more.
pub(crate) unsafe fn free_pages(pointer: NonNull<u8>, length: usize) {
    // SAFETY: caller guarantees that this is a whole mapping from `allocate_pages`.
    let result = unsafe { libc::munmap(pointer.as_ptr().cast(), length) };
    debug_assert_eq!(result, 0, "pages from `allocate_pages` can be freed");
}

/// Locks `length` bytes starting at `pointer` into physical memory.
///
/// # Safety
/// `pointer` must be the start of a live allocation of at least `length`
/// bytes. The caller retains ownership of the allocation for the lifetime
/// of the lock.
pub(crate) unsafe fn lock_memory(pointer: *mut u8, length: usize) -> Result<(), MemoryLockError> {
    // SAFETY: caller guarantees `pointer` starts a live allocation of at least
    // `length` bytes; `mlock` does not dereference the pointer as data.
    let result = unsafe { libc::mlock(pointer as *const c_void, length) };
    if result == 0 {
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
    // SAFETY: caller guarantees that the bytes are live. `munlock` does not touch their contents.
    let _ = unsafe { libc::munlock(pointer as *const c_void, length) };
}

/// Asks Linux if the page that `pointer` is on is locked.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn is_locked(pointer: *const u8) -> bool {
    let address = pointer as usize;
    let mappings = std::fs::read_to_string("/proc/self/smaps").expect("smaps must be readable");
    let mut is_in_mapping = false;
    for line in mappings.lines() {
        // Each mapping starts with a line such as `7f0c5a000000-7f0c5a001000 rw-p ...`, and the lines
        // after it describe it. `lo` in its flags means locked.
        let range = line
            .split(' ')
            .next()
            .and_then(|addresses| addresses.split_once('-'));
        if let Some((start, end)) = range
            && let Ok(start) = usize::from_str_radix(start, 16)
            && let Ok(end) = usize::from_str_radix(end, 16)
        {
            is_in_mapping = (start..end).contains(&address);
        } else if is_in_mapping && let Some(flags) = line.strip_prefix("VmFlags:") {
            return flags.split_whitespace().any(|flag| flag == "lo");
        }
    }
    panic!("the address must be in a mapping of this process");
}

#[cfg(target_os = "linux")]
pub(super) fn platform_failure_message() -> String {
    String::from(
        "Cannot lock memory. Increase the memory lock limit: `ulimit -l unlimited` or edit `/etc/security/limits.conf`.",
    )
}

#[cfg(target_os = "macos")]
pub(super) fn platform_failure_message() -> String {
    String::from("Cannot lock memory. Ensure sufficient physical RAM is available and try again.")
}
