//! Puts files on the list of the open vault, so that a lock can't lose their contents.
//!
//! Encrypted parts are saved first, and the file comes on the list at the end. Opening a vault removes all
//! parts that aren't on the list. So what puts a file on the list must be done before the vault is locked,
//! because after that it can be opened again.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use secrecy::SecretBox;
use tokio::sync::Notify;
use uuid::Uuid;

use super::manager::{SessionManager, VaultOperation};
use crate::auth::error::AuthenticationError;
use crate::crypto::KeyEncryptionKey;
use crate::storage::StorageError;
use crate::storage::pipeline::read_chunk_size_bytes;
use crate::storage::vault_ops::{
    UploadedFile, encrypt_new_file, get_or_create_root, group_small_files, pack_into_blob,
};
use crate::ui::vault_paths::vault_staging_dir;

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

impl SessionManager {
    /// Encrypts a file from the computer and adds it to the open vault, in `folder` or at the top.
    ///
    /// A lock stops the encryption at once, because that can take minutes. It only waits for the last step, which
    /// puts the file on the list. Each piece of the file that is read counts as activity, so the automatic
    /// lock only comes when no data arrives any more, for example because a network drive is gone.
    ///
    /// `progress` gets the bytes that are encrypted, and all bytes. It is also called when only data has arrived.
    pub(crate) async fn add_file(
        &self,
        source: &Path,
        folder: Option<Uuid>,
        name: &str,
        progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<UploadedFile, VaultFilesError> {
        let (vault_id, operation) = self.begin_work_on_files().await?;
        let key = self.copy_key_encryption_key().await?;
        let folder = match folder {
            Some(folder) => folder,
            None => get_or_create_root(operation.store()).await?,
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let pending = vault_staging_dir(&vault_id).join("pending");
        let data_has_arrived = Notify::new();
        let on_progress = |bytes_encrypted: u64, bytes_total: u64| {
            data_has_arrived.notify_one();
            progress(bytes_encrypted, bytes_total);
        };

        let encryption = async {
            // `run_until_locked` has begun, so from here on a lock stops this instead of waiting for it.
            let store = operation.into_store();
            let new_file = encrypt_new_file(
                source,
                Uuid::new_v4(),
                Some(folder),
                name,
                now,
                now,
                &*store,
                &key,
                &pending,
                Some(&on_progress),
            )
            .await?;
            // Before `run_until_locked` ends, so that no lock fits in between.
            let guard = self.begin_operation()?;
            Ok::<_, VaultFilesError>((guard, store, new_file))
        };
        let encryption = async {
            let mut encryption = std::pin::pin!(encryption);
            loop {
                tokio::select! {
                    result = &mut encryption => return result,
                    // Not in the condition, where it could be dropped halfway and leave no timer.
                    () = data_has_arrived.notified() => self.reset_timer().await,
                }
            }
        };
        let (_guard, store, new_file) = self.run_until_locked(encryption).await??;
        // Not in `run_until_locked`: the database works on another thread, so this step would go on when it is
        // dropped, and could put the file on the list after its parts have been removed.
        Ok(new_file.save(&*store).await?)
    }

    /// Packs the small files that are only in the database so far into blobs, so that they can be uploaded and
    /// opened.
    ///
    /// The lock waits for this, but it stops after the current blob. The other files stay in the database.
    pub(crate) async fn pack_small_files(&self) -> Result<(), VaultFilesError> {
        let (vault_id, operation) = self.begin_work_on_files().await?;
        let store = operation.store();
        let key = self.copy_key_encryption_key().await?;
        let pending = vault_staging_dir(&vault_id).join("pending");
        let chunk_size_bytes = read_chunk_size_bytes(store).await?;

        let _no_other_packing = self.packing.lock().await;
        for files in group_small_files(store, chunk_size_bytes).await? {
            if self.is_locking() {
                return Err(AuthenticationError::SessionNotActive.into());
            }
            pack_into_blob(files, &key, &pending, chunk_size_bytes, store).await?;
        }
        Ok(())
    }

    /// The vault stays the same until the operation is dropped, because the lock waits for that.
    async fn begin_work_on_files(&self) -> Result<(String, VaultOperation), AuthenticationError> {
        let vault_id = self.active_vault_id().await;
        let vault_id = vault_id.ok_or(AuthenticationError::SessionNotActive)?;
        let operation = self.begin_vault_operation(&vault_id).await?;
        Ok((vault_id, operation))
    }

    async fn copy_key_encryption_key(&self) -> Result<KeyEncryptionKey, AuthenticationError> {
        self.with_key_encryption_key(|key| {
            let mut copy = Box::new([0u8; 32]);
            copy.copy_from_slice(key);
            KeyEncryptionKey::from_secret_box(SecretBox::new(copy))
        })
        .await
    }
}
