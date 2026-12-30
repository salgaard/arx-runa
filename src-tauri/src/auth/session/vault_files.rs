//! Puts files on the list of the open vault, so that a lock can't lose their contents.
//!
//! Encrypted parts are saved first, and the file comes on the list at the end. Opening a vault removes all
//! parts that aren't on the list. The step that puts a file on the list runs on the thread of the database, and goes
//! on when the work that waits for it is stopped. But a lock waits for the database, so the vault can't be opened
//! again before that step is done.

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use super::open_vault::OpenVault;
use super::vault_handle::VaultHandle;
use crate::auth::error::AuthenticationError;
use crate::storage::StorageError;
use crate::storage::pipeline::read_chunk_size_bytes;
use crate::storage::vault_ops::{
    UploadedFile, encrypt_new_file, get_or_create_root, group_small_files, pack_into_blob,
};

/// Why files weren't added or packed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum VaultFilesError {
    /// The vault is locked, or was locked meanwhile.
    #[error(transparent)]
    Session(#[from] AuthenticationError),
    /// The files or the database couldn't be read or written.
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl VaultHandle {
    /// Encrypts a file from the computer and adds it to the vault, in `folder` or at the top.
    ///
    /// A lock stops the encryption at once, because that can take minutes. It only waits for the last step, which
    /// puts the file on the list, so that the user is told the truth. Each piece of the file that is read counts as
    /// activity, so the automatic lock only comes when no data arrives any more, for example because a network drive
    /// is gone.
    ///
    /// `progress` gets the bytes that are encrypted, and all bytes. It is also called when only data has arrived.
    pub(crate) async fn add_file(
        &self,
        source: &Path,
        folder: Option<Uuid>,
        name: &str,
        progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<UploadedFile, VaultFilesError> {
        let encryption = self.run(async |vault| {
            let store = vault.store()?;
            let keys = vault.keys();
            let pending = vault.pending_directory();
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let on_progress = |bytes_encrypted: u64, bytes_total: u64| {
                vault.note_activity();
                progress(bytes_encrypted, bytes_total);
            };
            let new_file = encrypt_new_file(
                source,
                Uuid::new_v4(),
                folder,
                name,
                now,
                now,
                &*store,
                &keys.key_encryption_key,
                &pending,
                Some(&on_progress),
            );
            let new_file = new_file.await?;
            Ok::<_, VaultFilesError>((new_file, keys))
        });
        let (mut new_file, keys) = encryption.await??;
        let saving = self.finish(async |vault| {
            // Both can be new since the encryption began: the keys after a key change, the top folder after a pull.
            let store = vault.store()?;
            let current_keys = vault.keys();
            if !Arc::ptr_eq(&keys, &current_keys) {
                let new_key = &current_keys.key_encryption_key;
                new_file.change_vault_key(&keys.key_encryption_key, new_key)?;
            }
            if folder.is_none() {
                new_file.put_in(get_or_create_root(&*store).await?);
            }
            Ok(new_file.save(&*store).await?)
        });
        saving.await?
    }
}

impl OpenVault {
    /// Packs the small files that are only in the database so far into blobs, so that they can be uploaded.
    ///
    /// Stops at a lock after the current blob. The other files stay in the database.
    pub(crate) async fn pack_small_files(&self) -> Result<(), VaultFilesError> {
        let store = self.store()?;
        let keys = self.keys();
        let pending = self.pending_directory();
        let chunk_size_bytes = read_chunk_size_bytes(&*store).await?;

        let _no_other_packing = self.packing.lock().await;
        for files in group_small_files(&*store, chunk_size_bytes).await? {
            if self.is_locking() {
                return Err(AuthenticationError::SessionNotActive.into());
            }
            pack_into_blob(
                files,
                &keys.key_encryption_key,
                &pending,
                chunk_size_bytes,
                &*store,
            )
            .await?;
            self.note_activity();
        }
        Ok(())
    }
}
