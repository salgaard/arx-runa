//! The keys of an open vault. They are only in locked memory, and are shared and never copied.

use std::sync::{Arc, OnceLock};

use crate::memory::{Marker, MemoryLockError, SecureBytes};

/// The bytes of a key. They are wiped when the last one who shares them drops them.
struct SharedBytes {
    bytes: SecureBytes<32>,
    /// After the bytes, so that they are gone when a lock goes on.
    marker: OnceLock<Marker>,
}

macro_rules! vault_key {
    ($(#[$documentation:meta])* $name:ident) => {
        $(#[$documentation])*
        pub struct $name(Arc<SharedBytes>);

        impl $name {
            /// Makes a key in locked memory. `fill` writes it straight into that.
            ///
            /// # Errors
            /// If the memory can't be locked, or an error of `fill`.
            pub(crate) fn new<E: From<MemoryLockError>>(
                fill: impl FnOnce(&mut [u8; 32]) -> Result<(), E>,
            ) -> Result<Self, E> {
                let mut bytes = SecureBytes::new()?;
                fill(bytes.as_mut())?;
                let marker = OnceLock::new();
                Ok(Self(Arc::new(SharedBytes { bytes, marker })))
            }

            /// Returns the same key for somebody else, for example for another thread. Nothing is copied.
            #[allow(dead_code)]
            pub(crate) fn share(&self) -> Self {
                Self(Arc::clone(&self.0))
            }

            /// Lets the lock of a vault wait until nobody has this key any more.
            pub(crate) fn hold_back_lock(&self, marker: Marker) {
                // Only the first one counts: a key belongs to one vault.
                let _ = self.0.marker.set(marker);
            }

            /// Invokes `callback` with the key bytes for immediate cryptographic use.
            pub(crate) fn with_exposed<R>(&self, callback: impl FnOnce(&[u8; 32]) -> R) -> R {
                callback(self.0.bytes.expose())
            }

            /// Exposes the key bytes for cryptographic operations.
            #[allow(dead_code)]
            #[cfg(not(test))]
            pub(in crate::crypto) fn expose(&self) -> &[u8; 32] {
                self.0.bytes.expose()
            }

            /// Test-only raw key view helper.
            #[cfg(test)]
            pub(crate) fn expose(&self) -> &[u8; 32] {
                self.0.bytes.expose()
            }

            #[cfg(test)]
            pub(crate) fn from_bytes(key: [u8; 32]) -> Self {
                let fill = |bytes: &mut [u8; 32]| {
                    *bytes = key;
                    Ok::<_, MemoryLockError>(())
                };
                Self::new(fill).expect("the memory must be locked")
            }

            #[allow(dead_code)]
            #[cfg(test)]
            pub(crate) fn from_slice(key: &[u8; 32]) -> Self {
                Self::from_bytes(*key)
            }
        }
    };
}

vault_key! {
    /// 256-bit key-encryption key used to wrap file keys.
    KeyEncryptionKey
}
vault_key! {
    /// 256-bit SQLCipher database encryption key.
    SqlcipherKey
}
vault_key! {
    /// 256-bit manifest-backup encryption key.
    ManifestKey
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::InUse;
    #[cfg(not(target_os = "macos"))]
    use crate::memory::platform::is_locked;
    use crate::memory::platform::{clear_last_release_snapshot, take_last_release_snapshot};

    #[test]
    fn test_vault_keys_from_bytes_preserve_input() {
        assert_eq!(KeyEncryptionKey::from_bytes([1; 32]).expose(), &[1; 32]);
        assert_eq!(SqlcipherKey::from_bytes([2; 32]).expose(), &[2; 32]);
        assert_eq!(ManifestKey::from_bytes([3; 32]).expose(), &[3; 32]);
    }

    /// The system could write a copy in ordinary memory to its swap file.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn test_shared_key_is_in_the_same_locked_memory() {
        let key = SqlcipherKey::from_bytes([0x33; 32]);
        let shared = key.share();
        assert_eq!(key.expose().as_ptr(), shared.expose().as_ptr());
        assert!(is_locked(shared.expose().as_ptr()));
    }

    #[test]
    fn test_key_is_wiped_when_the_last_one_drops_it() {
        clear_last_release_snapshot();
        let key = ManifestKey::from_bytes([0x44; 32]);
        let shared = key.share();
        drop(key);
        assert!(take_last_release_snapshot().is_none());
        assert_eq!(shared.expose(), &[0x44; 32]);
        drop(shared);
        let released = take_last_release_snapshot().expect("the memory must be given back");
        assert!(released.iter().all(|byte| *byte == 0));
    }

    #[tokio::test]
    async fn test_shared_key_on_another_thread_holds_back_the_lock() {
        let in_use = InUse::default();
        let key = KeyEncryptionKey::from_bytes([5; 32]);
        key.hold_back_lock(in_use.marker());
        let shared = key.share();
        drop(key);
        let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = may_go_on.recv();
            drop(shared);
        });
        let mut unused = std::pin::pin!(in_use.until_unused());
        let waited = tokio::time::timeout(std::time::Duration::from_millis(50), &mut unused).await;
        assert!(waited.is_err());
        drop(go_on);
        unused.await;
        thread.join().unwrap();
    }
}
