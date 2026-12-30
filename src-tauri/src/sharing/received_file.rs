//! Opens and saves a file that somebody else has shared.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use zeroize::Zeroizing;

use crate::crypto::{FileId, FileKey, KeyEncryptionKey, WrappedFileKey, unwrap_file_key};
use crate::sharing::cloud::{fetch_received_share_to_local, remove_fetched_blobs};
use crate::sharing::error::SharingError;
use crate::sharing::store::{ReceivedShare, SharingStore};
use crate::storage::CloudTransport;
use crate::storage::cloud::connection::Connector;
use crate::storage::error::StorageError;
use crate::storage::pipeline::{EncryptedChunk, EncryptedFile};

/// The largest file that can be opened in the window, because it is in memory as a whole.
const LARGEST_FILE_TO_OPEN_BYTES: u64 = 50 * 1024 * 1024;

/// What is needed to get a file that somebody else has shared with this vault.
///
/// It is used up by the download, and lets go of the vault's database then: "Pull latest" can't replace the
/// database while something uses it, and decrypting a large file can take minutes.
pub(crate) struct ReceivedFiles<'a> {
    pub(crate) sharing_store: Arc<dyn SharingStore>,
    /// Only used if the share package has no login that rclone knows.
    pub(crate) cloud: &'a dyn CloudTransport,
    pub(crate) key_encryption_key: &'a KeyEncryptionKey,
    /// Gets the encrypted chunks while they are needed.
    pub(crate) staging_directory: &'a Path,
    /// Connects to the sender's cloud. Without it, `cloud` is used for every share.
    pub(crate) connector: Option<Connector>,
}

impl<'a> ReceivedFiles<'a> {
    /// Returns the contents of a file. They are only in memory, never on disk.
    pub(crate) async fn open(
        self,
        share_id: &str,
        now_unix_seconds: i64,
    ) -> Result<Zeroizing<Vec<u8>>, SharingError> {
        let share = self.usable_share(share_id, now_unix_seconds).await?;
        if share.file_size() > LARGEST_FILE_TO_OPEN_BYTES {
            return Err(SharingError::FileTooLargeToOpen);
        }
        let file_key = self.file_key(&share)?;
        let blob_names = share.blob_names();
        let folder = self.folder_for_blobs();
        let file = encrypted_file(&share, &blob_names, &file_key, &folder)?;

        let blobs = self.fetch(&share, file.blob_length()).await?;
        let contents = file.decrypt_to_memory(None).await;
        remove_fetched_blobs(&blobs).await;
        contents.map_err(decryption_error)
    }

    /// Saves a file to the place that the user chose, and returns its share. `on_fetched` is called when the
    /// encrypted file is on this computer, and the database isn't needed any more. `on_progress` is called for each
    /// part that is saved after that.
    pub(crate) async fn save(
        self,
        share_id: &str,
        now_unix_seconds: i64,
        destination: &Path,
        on_fetched: impl FnOnce(),
        on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<ReceivedShare, SharingError> {
        let share = self.usable_share(share_id, now_unix_seconds).await?;
        let file_key = self.file_key(&share)?;
        let blob_names = share.blob_names();
        let folder = self.folder_for_blobs();
        let file = encrypted_file(&share, &blob_names, &file_key, &folder)?;

        let blobs = self.fetch(&share, file.blob_length()).await?;
        on_fetched();
        let saved = file.decrypt_to_file(destination, Some(on_progress)).await;
        remove_fetched_blobs(&blobs).await;
        saved.map_err(decryption_error)?;
        Ok(share)
    }

    /// Every lock empties the folder that this one is in. The sender chooses the names, so they are apart from the
    /// vault's own.
    fn folder_for_blobs(&self) -> PathBuf {
        self.staging_directory.join("cache").join("received")
    }

    /// Returns a share that hasn't expired.
    async fn usable_share(
        &self,
        share_id: &str,
        now_unix_seconds: i64,
    ) -> Result<ReceivedShare, SharingError> {
        let share = self.sharing_store.get_received_share(share_id).await?;
        if share.is_expired(now_unix_seconds) {
            return Err(SharingError::ShareExpired);
        }
        Ok(share)
    }

    fn file_key(&self, share: &ReceivedShare) -> Result<FileKey, SharingError> {
        unwrap_file_key(
            &WrappedFileKey::new(share.file_key_wrapped),
            &FileId::from_uuid(share.file_id),
            self.key_encryption_key,
        )
        .map_err(|_| SharingError::Backend("file key unwrap failed".to_owned()))
    }

    /// Downloads the encrypted chunks of a file, and lets go of the database.
    async fn fetch(
        self,
        share: &ReceivedShare,
        blob_length: u64,
    ) -> Result<Vec<PathBuf>, SharingError> {
        fetch_received_share_to_local(
            share,
            blob_length,
            self.cloud,
            &self.folder_for_blobs(),
            self.connector.as_ref(),
        )
        .await
    }
}

/// Describes the file. This also checks the sizes, before anything is fetched: they come from the sender, and
/// decide how much memory is used.
fn encrypted_file<'a>(
    share: &ReceivedShare,
    blob_names: &'a [String],
    file_key: &'a FileKey,
    staging_directory: &'a Path,
) -> Result<EncryptedFile<'a>, SharingError> {
    let chunks = blob_names
        .iter()
        .map(|blob_name| EncryptedChunk {
            blob_name,
            checksum: None,
        })
        .collect();
    EncryptedFile::new(
        share.file_id,
        file_key,
        share.file_size(),
        u64::from(share.chunk_size),
        chunks,
        staging_directory,
    )
    .map_err(|_| SharingError::InvalidSharePackage)
}

/// Tells a problem with the files on this computer, such as a full disk, from a damaged file.
fn decryption_error(error: StorageError) -> SharingError {
    match error {
        StorageError::Io(message) => SharingError::FileSystem(message),
        _ => SharingError::DecryptionFailed,
    }
}
