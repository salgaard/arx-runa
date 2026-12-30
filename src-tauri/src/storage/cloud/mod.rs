//! Canonical cloud transport trait, errors, endpoint descriptor, and transport implementations.

use async_trait::async_trait;
use thiserror::Error;

use std::collections::HashMap;
use std::path::Path;

mod b2_versions;
pub(crate) mod backup;
pub(crate) mod chosen_storage;
pub(crate) mod confirmed_upload;
pub(crate) mod destination_session;
pub(crate) mod folder_check;
pub(crate) mod key_upload;
pub mod manifest_backup;
pub(crate) mod missing_files;
pub(crate) mod old_versions;
pub(crate) mod pull;
mod rclone;
pub(crate) mod rclone_subprocess;
pub(crate) mod remote_path;
pub(crate) mod stderr_sanitiser;
pub(crate) mod storage_folder;
pub mod sync;
mod sync_config;
pub mod vault_header;
pub mod vault_header_io;
mod wizard;

#[cfg(any(test, feature = "test-utils"))]
pub mod mock;
pub use destination_session::{DestinationSessionPublic, DestinationType};
pub use manifest_backup::{
    MANIFEST_BACKUP_BLOB_NAME, ManifestBackupSyncError, download_manifest_backup,
    upload_manifest_backup,
};
pub use rclone::RcloneTransport;
pub use sync::{
    CloudDeletionReport, PENDING_POST_RECOVERY_PUSH_META_KEY, PushReport, SyncConflict, SyncError,
    delete_vault_from_cloud, push_vault,
};
pub use sync_config::SyncConfig;
pub use vault_header_io::{
    VAULT_HEADER_BLOB_NAME, VAULT_HEADER_UPLOAD_STAGING_FILE_NAME, VaultHeaderSyncError,
    download_vault_header, read_cloud_vault_id, upload_vault_header,
};
pub use wizard::{
    DriveChoice, GoogleClient, GoogleClientError, OAuthConfigOutcome, OAuthProvider,
    OAuthSetupBegun, begin_oauth_setup, cancel_oauth_setup, complete_oauth_setup,
    drive_config_after_browser, resume_oauth_with_selected_drive,
};

/// Errors produced by [`CloudTransport`] implementations.
#[derive(Debug, Error)]
pub enum CloudTransportError {
    #[error("blob not found at remote path")]
    NotFound,
    #[error("bucket name is already taken by another account")]
    BucketNameTaken,
    #[error("cloud transport authentication failed")]
    AuthenticationFailed,
    #[error("cloud transport operation timed out")]
    Timeout,
    /// The upload gave no error, but the storage doesn't show the file.
    #[error("the storage doesn't show a file that was just uploaded")]
    UploadMissing,
    /// The user's Google project may not use Google Drive yet. The text is shown to the user.
    #[error(
        "Google Drive is not turned on for your client ID yet. Open {activation_url} and click \
         Enable. Then wait a few minutes and try again."
    )]
    GoogleDriveApiDisabled {
        /// Google's page for turning it on in the right project.
        activation_url: String,
    },
    /// The file in the cloud is larger than [`CloudTransport::download_blob_up_to`] was allowed to fetch.
    #[error("the file in the cloud is larger than allowed")]
    TooLarge,
    #[error("cloud transport local I/O error")]
    IoError(#[from] std::io::Error),
    #[error("rclone process failed with exit code {exit_code}")]
    RcloneProcessFailed {
        exit_code: i32,
        stderr_sanitised: String,
    },
    /// This cloud provider does not support the sharing protocol.
    ///
    /// # Safety invariant
    /// The message string MUST be a user-safe static string literal containing no runtime
    /// values from cloud provider responses, file paths, or API credentials.
    /// It is forwarded directly to the frontend as `IpcError::SharingNotSupported`.
    #[error("sharing is not supported by this cloud provider: {0}")]
    SharingNotSupported(String),
    #[error("cloud transport error: {0}")]
    Other(String),
}

/// Cloud transport contract used by ceremonies and cloud sync components.
#[async_trait]
pub trait CloudTransport: Send + Sync {
    /// Uploads a local file to a cloud-relative remote path, and replaces what is there. Always sends it, also
    /// if the storage has a file that looks the same.
    ///
    /// No error doesn't mean that others can see the file: see [`confirmed_upload`].
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError>;

    /// Downloads a cloud-relative remote path into a local file path.
    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<(), CloudTransportError>;

    /// Downloads a file that somebody else can have written, such as a shared file. Whatever is in the cloud,
    /// `local_path` becomes one file with at most `largest_size` bytes, so it can't fill the disk.
    ///
    /// The default refuses every file, so that a connection without this can't be used by mistake.
    ///
    /// # Errors
    /// [`CloudTransportError::TooLarge`] if the file is larger. An empty one counts as missing, because rclone
    /// can't always tell the difference. After an error, nothing of the file stays on this computer.
    async fn download_blob_up_to(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        let _ = (remote_path, local_path, largest_size);
        Err(CloudTransportError::Other(
            "this connection can't limit the size of a download".to_owned(),
        ))
    }

    /// Deletes a file so that nobody can read it again, also not from the provider's trash or from an
    /// older version.
    ///
    /// For lists of files and headers: a replaced password still opens those that are left somewhere.
    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError>;

    /// Deletes a file in the way that the provider can still bring back for a while, if it can do that.
    ///
    /// For blobs, as a safety net against mistakes in the app.
    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError>;

    /// Removes the replaced and deleted headers and lists that the provider would keep forever. Call it
    /// through [`old_versions`].
    ///
    /// The default does nothing. Only Backblaze B2 keeps them forever.
    async fn remove_old_lists(&self) -> Result<(), CloudTransportError> {
        Ok(())
    }

    /// Removes the blobs that were deleted 30 days ago, if the provider would keep them forever. Call it
    /// through [`old_versions`], because it reads the whole folder.
    ///
    /// `start` is what the last call has returned. Returns where the next one must go on, or `None` if the
    /// whole folder was read.
    ///
    /// The default does nothing. Other providers than Backblaze B2 empty their trash themselves.
    async fn empty_trash(
        &self,
        start: Option<&str>,
    ) -> Result<Option<String>, CloudTransportError> {
        let _ = start;
        Ok(None)
    }

    /// Looks up files, and returns the size of each one that is there. The size is `None` if the provider
    /// can't tell it. A file that isn't in the answer isn't in the storage.
    ///
    /// Always asks the provider, and never answers from memory: whoever calls this wants to know what
    /// other devices see.
    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError>;

    /// Lists cloud-relative remote paths under a prefix.
    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError>;

    /// Returns `true` when this transport is backed by a real cloud backend.
    ///
    /// The default implementation returns `true`. `NoOpCloudTransport` overrides
    /// this to return `false` so callers can skip cloud operations that are
    /// meaningless for local-only vaults without attempting a round-trip that
    /// will always fail.
    fn is_configured(&self) -> bool {
        true
    }

    /// Returns the ID of the destination that this connection was made for, if it has one.
    ///
    /// For notes about a storage. The database can't tell it: it can already name another storage as the
    /// primary one while this connection is still in use.
    fn destination_id(&self) -> Option<&str> {
        None
    }

    /// Creates the storage container (bucket/folder) if it does not already exist.
    ///
    /// The default implementation is a no-op for transports that do not support
    /// container creation (e.g., local or external-drive transports).
    async fn ensure_container(&self) -> Result<(), CloudTransportError> {
        Ok(())
    }

    /// Creates a sub-folder at `remote_prefix` inside the container before
    /// concurrent uploads begin.
    ///
    /// Google Drive creates duplicate folders when two `rclone copyto` processes
    /// race to mkdir the same parent concurrently.  Calling this once,
    /// sequentially, before any parallel uploads eliminates the race.
    ///
    /// The default implementation is a no-op; backends that need it (rclone)
    /// override it.
    async fn ensure_folder(&self, remote_prefix: &str) -> Result<(), CloudTransportError> {
        let _ = remote_prefix;
        Ok(())
    }

    /// Generates scoped credentials for a recipient to download a shared prefix.
    ///
    /// Returns `None` when the backend does not support credential generation
    /// (e.g., local-only transports).  Callers must treat `None` as "fall back
    /// to path-prefix-only endpoint".
    async fn generate_share_credentials(
        &self,
        path_prefix: &str,
        ttl_seconds: u32,
    ) -> Result<Option<serde_json::Value>, CloudTransportError> {
        let _ = (path_prefix, ttl_seconds);
        Ok(None)
    }
}
