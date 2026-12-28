//! Memory-locked, zero-on-drop byte buffer.
//!
//! `SecureBytes<N>` is the canonical container for Arx Runa session-key
//! bytes. Each instance has a place in memory that is locked before writes,
//! and zeroes it before giving it back on drop. `key_pages` explains why that
//! place isn't on the heap.

use std::ptr::NonNull;

use zeroize::Zeroize;

use crate::memory::error::MemoryLockError;
use crate::memory::key_pages::{self, SLOT_BYTES};

/// Fixed-size byte buffer that is locked into physical memory, and whose
/// contents are zeroed on drop.
pub(crate) struct SecureBytes<const N: usize> {
    buffer: NonNull<[u8; N]>,
}

// SAFETY: a `SecureBytes` is the only owner of its slot, like a `Box`, and only gives access to it
// through borrows of itself.
unsafe impl<const N: usize> Send for SecureBytes<N> {}
// SAFETY: as above. A shared borrow only allows reading.
unsafe impl<const N: usize> Sync for SecureBytes<N> {}

impl<const N: usize> SecureBytes<N> {
    /// Allocates and locks a zero-initialized buffer.
    pub(crate) fn new() -> Result<Self, MemoryLockError> {
        const { assert!(N <= SLOT_BYTES, "the buffer must fit in a slot") };
        Ok(Self {
            buffer: key_pages::take_slot()?.cast(),
        })
    }

    /// Returns a mutable view of the locked bytes.
    pub(crate) fn as_mut(&mut self) -> &mut [u8; N] {
        // SAFETY: the slot is ours until `drop`, holds at least `N` initialized bytes, and `self` is
        // borrowed for as long as the result.
        unsafe { self.buffer.as_mut() }
    }

    /// Returns a read-only view of the locked bytes.
    pub(crate) fn expose(&self) -> &[u8; N] {
        // SAFETY: as in `as_mut`.
        unsafe { self.buffer.as_ref() }
    }
}

impl<const N: usize> Zeroize for SecureBytes<N> {
    fn zeroize(&mut self) {
        self.as_mut().zeroize();
    }
}

impl<const N: usize> Drop for SecureBytes<N> {
    fn drop(&mut self) {
        self.zeroize();
        // SAFETY: the slot is from `take_slot` in `new`. It was just zeroed, and nothing uses it after
        // this.
        unsafe { key_pages::return_slot(self.buffer.cast()) };
    }
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroize;

    use super::SecureBytes;
    #[cfg(not(target_os = "macos"))]
    use crate::memory::platform::is_locked;
    use crate::memory::platform::{
        clear_last_release_snapshot, set_force_lock_failure, take_last_release_snapshot,
    };

    struct ForceLockFailureGuard;

    impl ForceLockFailureGuard {
        fn new() -> Self {
            set_force_lock_failure(true);
            Self
        }
    }

    impl Drop for ForceLockFailureGuard {
        fn drop(&mut self) {
            set_force_lock_failure(false);
        }
    }

    #[test]
    fn test_secure_bytes_new_zero_initializes_buffer() {
        let buffer = SecureBytes::<32>::new().expect("lock should succeed");
        assert_eq!(*buffer.expose(), [0u8; 32]);
    }

    #[test]
    fn test_secure_bytes_as_mut_writes_survive() {
        let mut buffer = SecureBytes::<32>::new().expect("lock should succeed");
        buffer.as_mut().copy_from_slice(&[0xABu8; 32]);
        assert_eq!(*buffer.expose(), [0xABu8; 32]);
    }

    #[test]
    fn test_secure_bytes_zeroize_trait_clears_buffer_in_place() {
        let mut buffer = SecureBytes::<32>::new().expect("lock should succeed");
        buffer.as_mut().copy_from_slice(&[0xEFu8; 32]);
        let pointer = buffer.expose().as_ptr();

        // SAFETY: `pointer` originates from a live allocation owned by `buffer`.
        let before = unsafe { std::slice::from_raw_parts(pointer, 32) };
        assert_eq!(before, &[0xEFu8; 32]);

        Zeroize::zeroize(&mut buffer);

        // SAFETY: same live allocation and length.
        let after = unsafe { std::slice::from_raw_parts(pointer, 32) };
        assert_eq!(after, &[0u8; 32]);
    }

    #[test]
    fn test_secure_bytes_drop_zeroizes_buffer_before_release() {
        clear_last_release_snapshot();

        let mut buffer = SecureBytes::<32>::new().expect("lock should succeed");
        buffer.as_mut().copy_from_slice(&[0xCDu8; 32]);
        drop(buffer);

        let snapshot =
            take_last_release_snapshot().expect("release snapshot should exist after drop");
        assert_eq!(snapshot, vec![0u8; 32]);
    }

    /// Nothing asks macOS, because it has no simple way to tell if a page is locked. There, the tests
    /// of `key_pages` have to do.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn test_secure_bytes_drop_keeps_the_other_buffers_locked() {
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        for _ in 0..16 {
            kept.push(SecureBytes::<32>::new().expect("lock should succeed"));
            dropped.push(SecureBytes::<32>::new().expect("lock should succeed"));
        }

        drop(dropped);

        let unlocked = kept
            .iter()
            .filter(|buffer| !is_locked(buffer.expose().as_ptr()))
            .count();
        assert_eq!(unlocked, 0, "of the {} kept buffers", kept.len());
    }

    #[test]
    fn test_secure_bytes_new_returns_platform_failure_when_lock_is_forced_to_fail() {
        let _guard = ForceLockFailureGuard::new();
        let result = SecureBytes::<32>::new();
        let error = match result {
            Ok(_) => panic!("forced lock failure should propagate"),
            Err(error) => error,
        };
        let crate::memory::error::MemoryLockError::PlatformFailure { platform_message } = error;
        assert!(!platform_message.is_empty());
    }
}
