//! Cloud vault synchronisation flows.
//!
//! Implements push/pull/delete orchestration anchored to
//! `docs/architecture/designs/cloud-synchronisation/design.md`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::stream::{FuturesUnordered, StreamExt};
#[cfg(test)]
use rand::RngExt;
use rand::TryRng;
use serde::Serialize;
use thiserror::Error;
use tokio::io::AsyncReadExt;
use zeroize::Zeroizing;

use super::backup::queue_for_backups;
use super::folder_check::{
    FolderContents, ManifestContents, check_folder_before_writing, remember_seen_manifest,
};
use super::key_upload::{
    FetchedManifest, VaultToSend, download_manifest_for_header, remove_all_next_manifests,
    remove_next_manifests,
};
use super::manifest_backup::{
    MANIFEST_BACKUP_BLOB_NAME, ManifestBackupSyncError, download_manifest_backup,
};
use super::old_versions::{empty_trash_once_a_day, remove_old_lists};
use super::remote_path::validate_remote_path;
use super::vault_header::VaultHeader;
use super::vault_header_io::{VAULT_HEADER_BLOB_NAME, VaultHeaderSyncError, upload_vault_header};
use super::{CloudTransport, CloudTransportError, SyncConfig};
#[cfg(test)]
use crate::crypto::compute_checksum;
use crate::crypto::{ManifestKey, SqlcipherKey, VaultId};
use crate::storage::error::StorageError;
use crate::storage::list_history::ListHistory;
use crate::storage::metadata_store::MetadataStore;
use crate::storage::sqlcipher::{SqlCipherMetadataStore, read_snapshot_state_from_database};
use crate::storage::types::SyncChunkRecord;
use crate::storage::validation::validate_blob_name_uuid_v4;
use uuid::Uuid;

const CONFLICT_PROBE_DB_FILE_NAME: &str = "manifest-backup-conflict-probe.db";
const PENDING_DELETIONS_BATCH_LIMIT: usize = 128;

/// `manifest_meta` key flagging that a re-keyed vault still needs its first
/// push to the cloud.
///
/// Set to `"1"` in the transaction that changes the keys, by `unlock_vault` when it
/// finishes a key change that was interrupted, and by `push_vault` before it replaces
/// other keys in the cloud. Cleared to `"0"` when everything is there. Until then the cloud still
/// holds the old-key manifest/blobs, so a file read may surface [`StorageError::DecryptionFailed`].
pub const PENDING_POST_RECOVERY_PUSH_META_KEY: &str = "pending_post_recovery_push";

/// Cloud snapshot state used for local/cloud conflict detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloudSnapshotState {
    /// Cloud snapshot counter.
    pub snapshot_counter: u64,
    /// What happened to the list in the copy. `None` if it is from version 0.1.10 or older.
    pub history: Option<ListHistory>,
    /// Optional cloud `last_synced_at` metadata.
    pub last_synced_at: Option<i64>,
    /// The manifest backup that this was read from.
    pub manifest: FetchedManifest,
}

/// Conflict payload surfaced when local/cloud `snapshot_counter` diverges.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SyncConflict {
    /// Local manifest `snapshot_counter`.
    pub local_counter: u64,
    /// Cloud manifest `snapshot_counter`.
    pub cloud_counter: u64,
    /// Optional local `last_synced_at`.
    pub local_last_synced: Option<i64>,
    /// Optional cloud `last_synced_at`.
    pub cloud_last_synced: Option<i64>,
}

/// Push-flow completion report.
#[derive(Debug, Clone)]
pub struct PushReport {
    /// Number of uploaded blob staging files.
    pub blobs_uploaded: usize,
    /// Local snapshot counter after successful push.
    pub snapshot_counter_after: u64,
    /// Total push duration in seconds.
    pub duration_seconds: f64,
}

/// Pull-flow completion report.
#[derive(Debug, Clone)]
pub struct PullReport {
    /// Number of blobs downloaded and verified.
    pub blobs_downloaded: usize,
    /// Number of blobs skipped because they already existed in staging.
    pub blobs_skipped_present: usize,
    /// Total pull duration in seconds.
    pub duration_seconds: f64,
}

/// Best-effort cloud deletion report.
#[derive(Debug, Clone)]
pub struct CloudDeletionReport {
    /// Number of vault blobs deleted successfully.
    pub vault_blobs_deleted: usize,
    /// Vault blob paths that failed deletion or were rejected.
    pub vault_blobs_failed: Vec<String>,
    /// Whether deletion of the manifest backup succeeded, and of what key changes left beside it.
    pub manifest_backup_deleted: bool,
    /// Whether vault header deletion succeeded.
    pub vault_header_deleted: bool,
}

/// Errors produced by cloud sync flows.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SyncError {
    /// Cloud/local `snapshot_counter` mismatch.
    #[error("snapshot_counter conflict with cloud")]
    Conflict(SyncConflict),
    /// The cloud folder holds a different vault, which a push would overwrite.
    #[error("the cloud folder holds a different vault")]
    FolderHasAnotherVault,
    /// The cloud has this vault with keys that this device never had, so a push could overwrite a
    /// newer copy.
    #[error("the cloud has the vault with another password or key file")]
    KeysChangedElsewhere,
    /// The keys were changed on another device, but it hasn't sent everything to the cloud yet.
    #[error("another device has not finished changing the password or key file")]
    KeyChangeUnfinishedElsewhere,
    /// Another device has synced the vault with keys that this one has replaced. So the copy in the
    /// cloud can have files that this device doesn't know.
    #[error("another device has synced the vault with the old password or key file")]
    OldKeysSyncedElsewhere,
    /// A backup has this vault with keys that this device doesn't know.
    #[error("the backup has the vault with another password or key file")]
    BackupHasUnknownKeys,
    /// Cloud manifest backup exists but cannot be decrypted or integrity-checked.
    #[error("cloud manifest backup could not be decrypted or verified: {reason}")]
    CloudManifestUnreadable { reason: ManifestBackupSyncError },
    /// Push failed while uploading blob payloads.
    #[error("push failed during blob upload: {first_error}")]
    PushUploadFailed {
        /// First encountered upload error.
        first_error: Box<CloudTransportError>,
        /// Blob names uploaded successfully before failure.
        successful_uploads: Vec<String>,
    },
    /// Push failed while uploading manifest backup.
    #[error("push failed during manifest backup upload: {source}")]
    PushManifestBackupFailed { source: ManifestBackupSyncError },
    /// Snapshot rollback failed after manifest upload failure.
    #[error("snapshot_counter rollback failed after manifest-upload error")]
    RollbackFailed {
        /// Original manifest backup upload error.
        manifest_error: Box<ManifestBackupSyncError>,
        /// Rollback failure.
        rollback_error: Box<StorageError>,
    },
    /// Push failed while uploading the vault header.
    #[error("vault header upload failed: {source}")]
    VaultHeaderUploadFailed { source: VaultHeaderSyncError },
    /// Pull finished with one or more per-blob failures.
    #[error("pull completed with failures")]
    PullIncomplete {
        /// Blob names that failed checksum verification.
        verification_failures: Vec<String>,
        /// Transport failures keyed by blob name.
        transport_failures: Vec<(String, CloudTransportError)>,
    },
    /// Cloud transport failure.
    #[error("cloud transport operation failed: {source}")]
    Transport {
        /// Wrapped transport failure.
        #[from]
        source: CloudTransportError,
    },
    /// Manifest backup pipeline failure.
    #[error("manifest backup operation failed: {source}")]
    ManifestBackup {
        /// Wrapped manifest-backup failure.
        #[from]
        source: ManifestBackupSyncError,
    },
    /// Storage failure.
    #[error("storage error: {source}")]
    Storage {
        /// Wrapped storage failure.
        #[from]
        source: StorageError,
    },
    /// Local filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Returns the conflict between the vault on this device and a newer copy in the cloud.
pub(super) async fn conflict_with(
    cloud_state: &CloudSnapshotState,
    metadata_store: &SqlCipherMetadataStore,
) -> Result<SyncError, SyncError> {
    Ok(SyncError::Conflict(SyncConflict {
        local_counter: read_required_u64_meta(metadata_store, "snapshot_counter").await?,
        cloud_counter: cloud_state.snapshot_counter,
        local_last_synced: read_optional_i64_meta(metadata_store, "last_synced_at").await?,
        cloud_last_synced: cloud_state.last_synced_at,
    }))
}

/// Reads cloud `snapshot_counter` and optional `last_synced_at` via a temporary
/// manifest-backup probe database.
///
/// `header_salt` is the salt of the header in the cloud, if this device has its keys. Then the next
/// manifest of an unfinished key change is read when the usual one doesn't fit.
pub(crate) async fn read_cloud_snapshot_state(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    manifest_key: &ManifestKey,
    vault_id: &VaultId,
    header_salt: Option<&str>,
    sqlcipher_key: &SqlcipherKey,
) -> Result<Option<CloudSnapshotState>, SyncError> {
    let probe_path = staging_dir.join(CONFLICT_PROBE_DB_FILE_NAME);
    remove_file_if_present(&probe_path).await?;
    let manifest_key_bytes = Zeroizing::new(manifest_key.with_exposed(|bytes| *bytes));

    let download_result = match header_salt {
        Some(argon2_salt) => {
            download_manifest_for_header(
                cloud_transport,
                staging_dir,
                &manifest_key_bytes,
                vault_id,
                argon2_salt,
                &probe_path,
                sqlcipher_key,
            )
            .await
        }
        None => download_manifest_backup(
            cloud_transport,
            staging_dir,
            &manifest_key_bytes,
            vault_id,
            &probe_path,
            sqlcipher_key,
        )
        .await
        .map(|checksum| FetchedManifest::Usual { checksum }),
    };

    let state_result = match download_result {
        Ok(manifest) => {
            read_cloud_snapshot_from_probe_db(&probe_path, sqlcipher_key, manifest).await
        }
        Err(ManifestBackupSyncError::Transport(CloudTransportError::NotFound)) => Ok(None),
        Err(
            reason @ (ManifestBackupSyncError::CryptoFailed
            | ManifestBackupSyncError::IntegrityCheckFailed),
        ) => Err(SyncError::CloudManifestUnreadable { reason }),
        Err(source) => Err(SyncError::ManifestBackup { source }),
    };

    if let Err(cleanup_error) = remove_file_if_present(&probe_path).await {
        return Err(SyncError::Io(cleanup_error));
    }

    state_result
}

/// In-place Fisher-Yates shuffle using the provided random-number generator.
#[cfg(test)]
pub(crate) fn fisher_yates_shuffle<T, R: RngExt + ?Sized>(items: &mut [T], rng: &mut R) {
    if items.len() < 2 {
        return;
    }
    for i in (1..items.len()).rev() {
        let j = rng.random_range(0..=i);
        items.swap(i, j);
    }
}

fn fisher_yates_shuffle_with_system_rng<T>(items: &mut [T]) -> Result<(), SyncError> {
    if items.len() < 2 {
        return Ok(());
    }
    let mut rng = rand::rngs::SysRng;
    for i in (1..items.len()).rev() {
        let j = unbiased_index(&mut rng, i + 1)?;
        items.swap(i, j);
    }
    Ok(())
}

fn unbiased_index(
    rng: &mut rand::rngs::SysRng,
    upper_exclusive: usize,
) -> Result<usize, SyncError> {
    if upper_exclusive == 0 {
        return Ok(0);
    }
    let bound = upper_exclusive as u64;
    let zone = u64::MAX - (u64::MAX % bound);
    loop {
        let sample = rng.try_next_u64().map_err(|error| SyncError::Transport {
            source: CloudTransportError::Other(format!("system RNG failure: {error}")),
        })?;
        if sample < zone {
            return Ok((sample % bound) as usize);
        }
    }
}

enum DownloadTaskError {
    Verification(String),
    Transport(String, CloudTransportError),
}

async fn upload_blob_task(
    blob_name: String,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
) -> Result<String, CloudTransportError> {
    let remote_path = build_blob_remote_path(&blob_name).map_err(|error| {
        if let SyncError::Transport { source } = error {
            source
        } else {
            CloudTransportError::Other(error.to_string())
        }
    })?;
    let local_path = pending_blob_path(staging_dir, &blob_name);
    let upload_result = cloud_transport.upload_blob(&local_path, &remote_path).await;
    let upload_result = if matches!(upload_result, Err(CloudTransportError::Timeout)) {
        tracing::warn!(blob_name = %blob_name, "upload timed out; retrying");
        tokio::time::sleep(Duration::from_secs(3)).await;
        cloud_transport.upload_blob(&local_path, &remote_path).await
    } else {
        upload_result
    };
    upload_result?;
    remove_file_if_present(&local_path)
        .await
        .map_err(CloudTransportError::IoError)?;
    Ok(blob_name)
}

async fn download_blob_task(
    chunk: SyncChunkRecord,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
) -> Result<(), DownloadTaskError> {
    let blob_name = chunk.blob_name;
    let remote_path = build_blob_remote_path(&blob_name).map_err(|error| {
        DownloadTaskError::Transport(
            blob_name.clone(),
            CloudTransportError::Other(error.to_string()),
        )
    })?;
    let local_path = cache_blob_path(staging_dir, &blob_name);
    let download_result = cloud_transport
        .download_blob(&remote_path, &local_path)
        .await;
    let download_result = if matches!(download_result, Err(CloudTransportError::Timeout)) {
        tracing::warn!(blob_name = %blob_name, "download timed out; retrying");
        tokio::time::sleep(Duration::from_secs(3)).await;
        cloud_transport
            .download_blob(&remote_path, &local_path)
            .await
    } else {
        download_result
    };
    download_result.map_err(|error| DownloadTaskError::Transport(blob_name.clone(), error))?;
    let checksum_matches = verify_blob_checksum(&local_path, &chunk.blake3_checksum)
        .await
        .map_err(|error| {
            DownloadTaskError::Transport(blob_name.clone(), CloudTransportError::IoError(error))
        })?;
    if !checksum_matches {
        let _ = remove_file_if_present(&local_path).await;
        return Err(DownloadTaskError::Verification(blob_name));
    }
    Ok(())
}

/// Drives push upload operations for staged blobs.
pub(crate) async fn drive_blob_uploads(
    blobs: Vec<String>,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    max_concurrent: usize,
) -> Result<Vec<String>, (Box<CloudTransportError>, Vec<String>)> {
    let concurrency_limit = max_concurrent.max(1);
    let mut pending = blobs.into_iter();
    let mut in_flight = FuturesUnordered::new();
    let mut successful_uploads = Vec::new();
    let mut first_error: Option<Box<CloudTransportError>> = None;

    for _ in 0..concurrency_limit {
        if let Some(blob_name) = pending.next() {
            in_flight.push(upload_blob_task(blob_name, cloud_transport, staging_dir));
        }
    }

    while let Some(result) = in_flight.next().await {
        match result {
            Ok(blob_name) => {
                successful_uploads.push(blob_name);
                if first_error.is_none()
                    && let Some(blob_name) = pending.next()
                {
                    in_flight.push(upload_blob_task(blob_name, cloud_transport, staging_dir));
                }
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(Box::new(error));
                }
            }
        }
    }

    if let Some(first_error) = first_error {
        Err((first_error, successful_uploads))
    } else {
        Ok(successful_uploads)
    }
}

/// Drives pull download operations, collecting verification and transport
/// failures.
pub(crate) async fn drive_blob_downloads(
    chunks_to_fetch: Vec<SyncChunkRecord>,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    max_concurrent: usize,
) -> Result<usize, (Vec<String>, Vec<(String, CloudTransportError)>)> {
    let concurrency_limit = max_concurrent.max(1);
    let mut pending = chunks_to_fetch.into_iter();
    let mut in_flight = FuturesUnordered::new();
    let mut downloaded = 0usize;
    let mut verification_failures = Vec::new();
    let mut transport_failures = Vec::new();

    for _ in 0..concurrency_limit {
        if let Some(chunk) = pending.next() {
            in_flight.push(download_blob_task(chunk, cloud_transport, staging_dir));
        }
    }

    while let Some(result) = in_flight.next().await {
        match result {
            Ok(()) => {
                downloaded += 1;
            }
            Err(DownloadTaskError::Verification(blob_name)) => {
                verification_failures.push(blob_name);
            }
            Err(DownloadTaskError::Transport(blob_name, error)) => {
                transport_failures.push((blob_name, error));
            }
        }
        if let Some(chunk) = pending.next() {
            in_flight.push(download_blob_task(chunk, cloud_transport, staging_dir));
        }
    }

    if verification_failures.is_empty() && transport_failures.is_empty() {
        Ok(downloaded)
    } else {
        Err((verification_failures, transport_failures))
    }
}

/// Downloads any blobs required to decrypt `node_id` that are missing from `staging_dir`.
///
/// After a push sync the local blob files are removed; this restores only the
/// blobs needed for the requested file rather than pulling the entire vault.
/// Handles both regular multi-chunk files and epoch-packed files.
/// No-ops when all required blobs are already present locally.
pub(crate) async fn fetch_missing_file_blobs(
    node_id: Uuid,
    db: &dyn MetadataStore,
    staging_dir: &Path,
    cloud_transport: &dyn CloudTransport,
    on_blob_downloaded: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<(), SyncError> {
    use std::collections::HashMap;

    let chunks = db.get_chunks(node_id).await?;
    let mut needed: HashMap<String, [u8; 32]> = HashMap::new();

    for chunk in &chunks {
        let (blob_name, checksum) = if let Some(epoch_id) = chunk.epoch_blob_id {
            let epoch = db.get_epoch_blob(epoch_id).await?;
            (epoch.blob_name, epoch.blake3_checksum)
        } else {
            (chunk.blob_name.clone(), chunk.blake3_checksum)
        };
        needed.entry(blob_name).or_insert(checksum);
    }

    let total = needed.len() as u64;
    let mut done: u64 = 0;

    for (blob_name, blake3_checksum) in needed {
        // Skip if blob is already present in either pending/ or cache/.
        if tokio::fs::try_exists(&pending_blob_path(staging_dir, &blob_name)).await?
            || tokio::fs::try_exists(&cache_blob_path(staging_dir, &blob_name)).await?
        {
            done += 1;
            if let Some(cb) = on_blob_downloaded {
                cb(done, total);
            }
            continue;
        }
        download_blob_task(
            SyncChunkRecord {
                blob_name,
                blake3_checksum,
            },
            cloud_transport,
            staging_dir,
        )
        .await
        .map_err(|e| match e {
            DownloadTaskError::Transport(_, err) => SyncError::Transport { source: err },
            DownloadTaskError::Verification(name) => SyncError::Transport {
                source: CloudTransportError::Other(format!(
                    "Blob checksum mismatch after download: {name}"
                )),
            },
        })?;
        done += 1;
        if let Some(cb) = on_blob_downloaded {
            cb(done, total);
        }
    }

    Ok(())
}

/// Pushes staged vault blobs, then uploads manifest backup and vault header.
///
/// Stops before anything is replaced if the cloud has another vault, or if another device has synced or
/// changed the keys. Checks that again when the blobs are uploaded.
///
/// The blobs are also queued for every backup destination, before the first one is uploaded.
///
/// The optional `progress` callback is invoked with
/// `(blobs_done, blobs_total, None)` immediately before blob uploads begin
/// (with `blobs_done = 0`) and again after all uploads complete
/// (with `blobs_done = successful_count`).  Pass `None` to suppress progress
/// reporting.  The callback MUST NOT import or depend on `tauri::`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub async fn push_vault(
    vault_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
    manifest_key: &ManifestKey,
    metadata_store: &SqlCipherMetadataStore,
    cloud_transport: &dyn CloudTransport,
    vault_header: &VaultHeader,
    staging_dir: &Path,
    sync_config: &SyncConfig,
    progress: Option<&(dyn Fn(u32, u32, Option<&str>) + Send + Sync)>,
) -> Result<PushReport, SyncError> {
    sync_config
        .validate()
        .map_err(|source| SyncError::Transport { source })?;
    let vault_uuid = Uuid::parse_str(&vault_header.vault_id).map_err(|_| SyncError::Storage {
        source: StorageError::Database("invalid vault_id in vault header".to_owned()),
    })?;
    let vault_id = VaultId::from_uuid(vault_uuid);
    let started = Instant::now();
    let local_counter = read_required_u64_meta(metadata_store, "snapshot_counter").await?;
    let previous_last_synced_raw = metadata_store.get_meta("last_synced_at").await?;
    let vault_to_send = VaultToSend {
        vault_db_path,
        sqlcipher_key,
        manifest_key,
        vault_id: &vault_id,
        vault_header,
        staging_dir,
    };

    let stored_copy = check_folder_before_writing(
        cloud_transport,
        staging_dir,
        vault_header,
        metadata_store,
        manifest_key,
        sqlcipher_key,
    )
    .await?;
    match &stored_copy.manifest {
        ManifestContents::Newer(cloud_state) => {
            return Err(conflict_with(cloud_state, metadata_store).await?);
        }
        // The check has ruled out a copy with something that this device doesn't know, unless the user
        // has deleted its header. So the push may replace it.
        ManifestContents::Unreadable => {
            tracing::warn!("The manifest in the cloud can't be read; replacing it");
        }
        ManifestContents::Missing | ManifestContents::Known => {}
    }
    if !stored_copy.fits_current_keys() {
        // Before the files, because their upload can take hours. Devices with other keys are stopped from
        // now on.
        vault_to_send
            .replace_keys(cloud_transport, metadata_store)
            .await?;
    }

    let chunks = metadata_store.list_sync_chunks().await?;
    let mut upload_blobs = Vec::new();
    for chunk in chunks {
        validate_blob_name_uuid_v4(&chunk.blob_name)?;
        let local_path = pending_blob_path(staging_dir, &chunk.blob_name);
        if tokio::fs::try_exists(&local_path).await? {
            upload_blobs.push(chunk.blob_name);
        }
    }

    queue_for_backups(metadata_store, &upload_blobs).await?;
    fisher_yates_shuffle_with_system_rng(&mut upload_blobs)?;
    let total_upload_blobs = upload_blobs.len();
    if !upload_blobs.is_empty() {
        cloud_transport
            .ensure_folder("vault")
            .await
            .map_err(|source| SyncError::Transport { source })?;
    }
    if let Some(cb) = progress {
        cb(0, total_upload_blobs as u32, None);
    }
    let successful_uploads = drive_blob_uploads(
        upload_blobs,
        cloud_transport,
        staging_dir,
        sync_config.max_concurrent as usize,
    )
    .await
    .map_err(
        |(first_error, successful_uploads)| SyncError::PushUploadFailed {
            first_error,
            successful_uploads,
        },
    )?;
    if let Some(cb) = progress {
        cb(
            successful_uploads.len() as u32,
            total_upload_blobs as u32,
            None,
        );
    }

    if !successful_uploads.is_empty() {
        // The upload can take hours, so another device can have synced or changed the keys meanwhile.
        let stored_copy = check_folder_before_writing(
            cloud_transport,
            staging_dir,
            vault_header,
            metadata_store,
            manifest_key,
            sqlcipher_key,
        )
        .await?;
        if stored_copy.header == FolderContents::ReplacedKeys {
            // They weren't there before the upload, so a device with those keys has synced since.
            return Err(SyncError::OldKeysSyncedElsewhere);
        }
        if let ManifestContents::Newer(cloud_state) = &stored_copy.manifest {
            // The files that were just sent no longer wait here, but a pull keeps them: the other list
            // doesn't say that they were deleted.
            return Err(conflict_with(cloud_state, metadata_store).await?);
        }
    }

    let new_counter = metadata_store.increment_snapshot_counter().await?;
    metadata_store
        .set_meta("last_synced_at", &now_unix_seconds().to_string())
        .await?;

    let manifest_checksum = match vault_to_send.send_manifest(cloud_transport).await {
        Ok(checksum) => checksum,
        Err(source) => {
            let rollback_result = metadata_store
                .rollback_snapshot_counter(local_counter)
                .await;
            let restore_result =
                restore_last_synced_at(metadata_store, previous_last_synced_raw).await;
            return match (rollback_result, restore_result) {
                (Ok(()), Ok(())) => Err(SyncError::PushManifestBackupFailed { source }),
                (Err(rollback_error), _) | (_, Err(rollback_error)) => {
                    Err(SyncError::RollbackFailed {
                        manifest_error: Box::new(source),
                        rollback_error: Box::new(rollback_error),
                    })
                }
            };
        }
    };
    remember_seen_manifest(metadata_store, &manifest_checksum).await;

    upload_vault_header(vault_header, cloud_transport, staging_dir)
        .await
        .map_err(|source| SyncError::VaultHeaderUploadFailed { source })?;
    // The cloud now has everything with the current keys.
    if let Err(error) = metadata_store
        .set_meta(PENDING_POST_RECOVERY_PUSH_META_KEY, "0")
        .await
    {
        tracing::warn!(?error, "Failed to note that the cloud has the new keys");
    }
    remove_next_manifests(cloud_transport, vault_header, metadata_store).await;
    remove_old_lists(cloud_transport).await;
    drain_pending_deletions(metadata_store, cloud_transport).await?;
    empty_trash_once_a_day(cloud_transport, metadata_store).await;

    Ok(PushReport {
        blobs_uploaded: successful_uploads.len(),
        snapshot_counter_after: new_counter,
        duration_seconds: started.elapsed().as_secs_f64(),
    })
}

/// Pulls vault blobs described by an already-imported local manifest.
///
/// The optional `progress` callback is invoked with
/// `(blobs_done, blobs_total, None)` immediately before blob downloads begin
/// (with `blobs_done = 0`) and again after all downloads complete.
/// Pass `None` to suppress progress reporting.  The callback MUST NOT import
/// or depend on `tauri::`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub async fn pull_vault(
    _vault_db_path: &Path,
    _sqlcipher_key: &SqlcipherKey,
    _manifest_key: &ManifestKey,
    metadata_store_after_import: &SqlCipherMetadataStore,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    sync_config: &SyncConfig,
    progress: Option<&(dyn Fn(u32, u32, Option<&str>) + Send + Sync)>,
) -> Result<PullReport, SyncError> {
    sync_config
        .validate()
        .map_err(|source| SyncError::Transport { source })?;
    let started = Instant::now();
    let chunks = metadata_store_after_import.list_sync_chunks().await?;
    let mut chunks_to_fetch = Vec::new();
    let mut blobs_skipped_present = 0usize;

    for chunk in chunks {
        validate_blob_name_uuid_v4(&chunk.blob_name)?;
        let cache_path = cache_blob_path(staging_dir, &chunk.blob_name);
        if tokio::fs::try_exists(&cache_path).await? {
            if verify_blob_checksum(&cache_path, &chunk.blake3_checksum).await? {
                blobs_skipped_present += 1;
            } else {
                remove_file_if_present(&cache_path).await?;
                chunks_to_fetch.push(chunk);
            }
            continue;
        }
        // Also check the pending directory: blobs staged locally for upload but not yet on
        // cloud (e.g. device B's changes after a conflict). If the checksum matches they are
        // already correct on-disk and don't need to be downloaded.
        let pending_path = pending_blob_path(staging_dir, &chunk.blob_name);
        if tokio::fs::try_exists(&pending_path).await?
            && let Ok(true) = verify_blob_checksum(&pending_path, &chunk.blake3_checksum).await
        {
            blobs_skipped_present += 1;
            continue;
        }
        chunks_to_fetch.push(chunk);
    }

    let total_to_fetch = chunks_to_fetch.len();
    if let Some(cb) = progress {
        cb(0, total_to_fetch as u32, None);
    }
    let blobs_downloaded = drive_blob_downloads(
        chunks_to_fetch,
        cloud_transport,
        staging_dir,
        sync_config.max_concurrent as usize,
    )
    .await
    .map_err(
        |(verification_failures, transport_failures)| SyncError::PullIncomplete {
            verification_failures,
            transport_failures,
        },
    )?;
    if let Some(cb) = progress {
        cb(blobs_downloaded as u32, total_to_fetch as u32, None);
    }
    drain_pending_deletions(metadata_store_after_import, cloud_transport).await?;

    Ok(PullReport {
        blobs_downloaded,
        blobs_skipped_present,
        duration_seconds: started.elapsed().as_secs_f64(),
    })
}

/// Deletes cloud-side vault blobs plus manifest backup and vault header.
///
/// The blobs go to the trash like all others, but on Backblaze B2 only a later sync would empty that.
pub async fn delete_vault_from_cloud(
    cloud_transport: &dyn CloudTransport,
) -> Result<CloudDeletionReport, SyncError> {
    validate_remote_path("vault/")?;
    let blob_paths = cloud_transport.list_blobs("vault/").await?;
    let mut report = CloudDeletionReport {
        vault_blobs_deleted: 0,
        vault_blobs_failed: Vec::new(),
        manifest_backup_deleted: false,
        vault_header_deleted: false,
    };

    for blob_path in blob_paths {
        if validate_vault_blob_remote_path(&blob_path).is_err() {
            report.vault_blobs_failed.push(blob_path);
            continue;
        }
        match cloud_transport.move_to_trash(&blob_path).await {
            Ok(()) => report.vault_blobs_deleted += 1,
            Err(_) => report.vault_blobs_failed.push(blob_path),
        }
    }

    let next_manifests_deleted = remove_all_next_manifests(cloud_transport).await;
    report.manifest_backup_deleted = cloud_transport
        .delete_for_good(MANIFEST_BACKUP_BLOB_NAME)
        .await
        .is_ok()
        && next_manifests_deleted;
    report.vault_header_deleted = cloud_transport
        .delete_for_good(VAULT_HEADER_BLOB_NAME)
        .await
        .is_ok();
    Ok(report)
}

/// Returns the path for a locally-encrypted blob awaiting upload.
pub(super) fn pending_blob_path(staging_dir: &Path, blob_name: &str) -> PathBuf {
    staging_dir
        .join("pending")
        .join(format!("{blob_name}.blob"))
}

/// Returns the path for a blob fetched from cloud for local viewing/decryption.
fn cache_blob_path(staging_dir: &Path, blob_name: &str) -> PathBuf {
    staging_dir.join("cache").join(format!("{blob_name}.blob"))
}

fn build_blob_remote_path(blob_name: &str) -> Result<String, SyncError> {
    if blob_name.contains('/') {
        // Full path stored by non-vault callers (e.g. shared blobs from strong revocation).
        validate_remote_path(blob_name)?;
        return Ok(blob_name.to_owned());
    }
    validate_blob_name_uuid_v4(blob_name)?;
    let remote_path = format!("vault/{blob_name}.blob");
    validate_remote_path(&remote_path)?;
    Ok(remote_path)
}

pub(super) fn validate_vault_blob_remote_path(path: &str) -> Result<(), SyncError> {
    validate_remote_path(path)?;
    if !path.starts_with("vault/") || !path.ends_with(".blob") {
        return Err(SyncError::Transport {
            source: CloudTransportError::Other("invalid vault blob path".to_owned()),
        });
    }
    let blob_name = &path["vault/".len()..path.len() - ".blob".len()];
    validate_blob_name_uuid_v4(blob_name)?;
    Ok(())
}

async fn read_cloud_snapshot_from_probe_db(
    probe_path: &Path,
    sqlcipher_key: &SqlcipherKey,
    manifest: FetchedManifest,
) -> Result<Option<CloudSnapshotState>, SyncError> {
    let probe_path = probe_path.to_path_buf();
    let sqlcipher_key = sqlcipher_key.with_exposed(SqlcipherKey::from_slice);
    tokio::task::spawn_blocking(move || -> Result<Option<CloudSnapshotState>, SyncError> {
        let found = read_snapshot_state_from_database(&probe_path, &sqlcipher_key)?;
        Ok(Some(CloudSnapshotState {
            snapshot_counter: found.snapshot_counter,
            history: found.history,
            last_synced_at: found.last_synced_at,
            manifest,
        }))
    })
    .await
    .map_err(|error| SyncError::Storage {
        source: StorageError::Database(error.to_string()),
    })?
}

pub(super) async fn remove_file_if_present(path: &Path) -> Result<(), std::io::Error> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Returns whether the blob at `path` is the one with this checksum on the list of files.
pub(crate) async fn verify_blob_checksum(
    path: &Path,
    expected_checksum: &[u8; 32],
) -> Result<bool, std::io::Error> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 8 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let checksum = hasher.finalize();
    Ok(checksum.as_bytes() == expected_checksum)
}

pub(crate) async fn drain_pending_deletions(
    metadata_store: &SqlCipherMetadataStore,
    cloud_transport: &dyn CloudTransport,
) -> Result<usize, SyncError> {
    let mut completed = 0usize;
    loop {
        let pending = metadata_store
            .list_pending_deletions(PENDING_DELETIONS_BATCH_LIMIT)
            .await?;
        if pending.is_empty() {
            break;
        }

        let mut batch_completed = 0usize;
        for blob_name in pending {
            let remote_path = match build_blob_remote_path(&blob_name) {
                Ok(path) => path,
                Err(error) => {
                    tracing::warn!(
                        blob_name = %blob_name,
                        error = %error,
                        "failed to validate pending deletion blob name; leaving row queued"
                    );
                    continue;
                }
            };

            match cloud_transport.move_to_trash(&remote_path).await {
                Ok(()) => {
                    metadata_store.mark_deletion_complete(&blob_name).await?;
                    completed += 1;
                    batch_completed += 1;
                }
                Err(CloudTransportError::NotFound) => {
                    // Blob was never uploaded to the cloud (e.g. deleted locally
                    // before the first sync). The desired state is already achieved.
                    tracing::debug!(
                        blob_name = %blob_name,
                        remote_path = %remote_path,
                        "blob not found in cloud during pending deletion drain; \
                         treating as already deleted"
                    );
                    metadata_store.mark_deletion_complete(&blob_name).await?;
                    completed += 1;
                    batch_completed += 1;
                }
                Err(error) => {
                    tracing::warn!(
                        blob_name = %blob_name,
                        remote_path = %remote_path,
                        error = %error,
                        "cloud delete failed for pending deletion; leaving row queued"
                    );
                }
            }
        }

        if batch_completed == 0 {
            tracing::warn!("stopping pending deletion drain after zero-progress batch");
            break;
        }
    }

    Ok(completed)
}

async fn restore_last_synced_at(
    metadata_store: &SqlCipherMetadataStore,
    previous_last_synced_raw: Option<String>,
) -> Result<(), StorageError> {
    match previous_last_synced_raw {
        Some(previous_value) => {
            metadata_store
                .set_meta("last_synced_at", &previous_value)
                .await
        }
        None => metadata_store.clear_last_synced_at().await,
    }
}

pub(super) async fn read_required_u64_meta(
    metadata_store: &SqlCipherMetadataStore,
    key: &str,
) -> Result<u64, SyncError> {
    let raw = metadata_store
        .get_meta(key)
        .await?
        .ok_or_else(|| SyncError::Storage {
            source: StorageError::Database(format!("missing manifest_meta key: {key}")),
        })?;
    raw.parse::<u64>().map_err(|_| SyncError::Storage {
        source: StorageError::Database(format!("invalid {key}: not an unsigned integer")),
    })
}

async fn read_optional_i64_meta(
    metadata_store: &SqlCipherMetadataStore,
    key: &str,
) -> Result<Option<i64>, SyncError> {
    let raw = metadata_store.get_meta(key).await?;
    Ok(raw.and_then(|value| value.parse::<i64>().ok()))
}

fn now_unix_seconds() -> i64 {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH).ok();
    duration
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use rand::SeedableRng;
    use tempfile::tempdir;
    use uuid::Uuid;

    use crate::crypto::{ManifestKey, SqlcipherKey, VaultId};
    use crate::storage::MetadataStore;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
    use crate::storage::cloud::vault_header::{Argon2ParametersJson, VaultHeader};
    use crate::storage::cloud::{CloudTransport, upload_manifest_backup};
    use crate::storage::types::{ChunkRecord, Node, NodeType};

    const SAMPLE_VAULT_UUID: &str = "00000000-0000-4000-8000-000000000001";

    fn sample_header() -> VaultHeader {
        VaultHeader {
            vault_id: SAMPLE_VAULT_UUID.to_owned(),
            schema_version: VaultHeader::SCHEMA_VERSION,
            tier: 1,
            argon2_salt: base64::engine::general_purpose::STANDARD.encode([0x11u8; 32]),
            argon2_params: Argon2ParametersJson {
                memory_cost: 65_536,
                time_cost: 3,
                parallelism: 4,
            },
            key_file_blake3: None,
            recovery_slots: Vec::new(),
            name: None,
        }
    }

    async fn setup_store(
        db_path: &Path,
        key_bytes: &[u8; 32],
    ) -> Result<SqlCipherMetadataStore, StorageError> {
        SqlCipherMetadataStore::create(db_path, key_bytes, Uuid::new_v4(), 4_194_304, false).await
    }

    async fn insert_single_chunk(
        store: &SqlCipherMetadataStore,
        blob_name: &str,
        payload: &[u8],
    ) -> Result<Uuid, StorageError> {
        let file_id = Uuid::new_v4();
        let node = Node::new(
            file_id,
            None,
            NodeType::File,
            "file.txt".to_owned(),
            1,
            1,
            payload.len() as u64,
            Some([9; 72]),
        );
        store.insert_node(&node).await?;
        let chunk = ChunkRecord {
            chunk_id: Uuid::new_v4(),
            node_id: file_id.into(),
            chunk_index: 0,
            blob_name: blob_name.to_owned(),
            size_padded: 4_194_304,
            blake3_checksum: compute_checksum(payload).0,
            epoch_blob_id: None,
            byte_offset: None,
            byte_length: None,
        };
        store.insert_chunks(&[chunk]).await?;
        Ok(file_id)
    }

    #[test]
    fn test_fisher_yates_shuffle_preserves_length_and_elements() {
        let mut values = vec![1, 2, 3, 4, 5];
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let before = values.clone();
        fisher_yates_shuffle(&mut values, &mut rng);
        assert_eq!(values.len(), before.len());
        let mut sorted_before = before;
        let mut sorted_after = values.clone();
        sorted_before.sort_unstable();
        sorted_after.sort_unstable();
        assert_eq!(sorted_before, sorted_after);
    }

    #[test]
    fn test_fisher_yates_shuffle_deterministic_with_seeded_rng() {
        let mut first = vec![1, 2, 3, 4, 5];
        let mut second = vec![1, 2, 3, 4, 5];
        let mut rng_a = rand::rngs::StdRng::seed_from_u64(99);
        let mut rng_b = rand::rngs::StdRng::seed_from_u64(99);
        fisher_yates_shuffle(&mut first, &mut rng_a);
        fisher_yates_shuffle(&mut second, &mut rng_b);
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn test_read_cloud_snapshot_state_returns_none_on_not_found() {
        let temp = tempdir().expect("tempdir should be created");
        let cloud = MockCloudTransport::new();
        let manifest_key = ManifestKey::from_bytes([2; 32]);
        let sqlcipher_key = SqlcipherKey::from_bytes([3; 32]);
        let vault_id = VaultId::new([0x02u8; 16]);

        let result = read_cloud_snapshot_state(
            &cloud,
            temp.path(),
            &manifest_key,
            &vault_id,
            None,
            &sqlcipher_key,
        )
        .await
        .expect("state lookup should succeed");
        assert!(result.is_none());
        assert!(!temp.path().join(CONFLICT_PROBE_DB_FILE_NAME).exists());
    }

    #[tokio::test]
    async fn test_read_cloud_snapshot_state_returns_state_on_present_manifest() {
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [4u8; 32];
        let sqlcipher_key = SqlcipherKey::from_bytes(key_bytes);
        let manifest_key = ManifestKey::from_bytes([9u8; 32]);
        let cloud = MockCloudTransport::new();
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let _ = store
            .increment_snapshot_counter()
            .await
            .expect("counter increment should succeed");
        store
            .set_meta("last_synced_at", "123")
            .await
            .expect("set_meta should succeed");
        let vault_id = VaultId::new([0x09u8; 16]);
        upload_manifest_backup(
            &db_path,
            &sqlcipher_key,
            manifest_key.expose(),
            &vault_id,
            &cloud,
            temp.path(),
        )
        .await
        .expect("manifest upload should succeed");

        let state = read_cloud_snapshot_state(
            &cloud,
            temp.path(),
            &manifest_key,
            &vault_id,
            None,
            &sqlcipher_key,
        )
        .await
        .expect("state lookup should succeed")
        .expect("manifest should exist");
        assert_eq!(state.snapshot_counter, 1);
        assert_eq!(state.last_synced_at, Some(123));
        assert!(!temp.path().join(CONFLICT_PROBE_DB_FILE_NAME).exists());
    }

    #[tokio::test]
    async fn test_read_cloud_snapshot_state_returns_unreadable_on_wrong_manifest_key() {
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [4u8; 32];
        let sqlcipher_key = SqlcipherKey::from_bytes(key_bytes);
        let manifest_key = ManifestKey::from_bytes([9u8; 32]);
        let wrong_manifest_key = ManifestKey::from_bytes([10u8; 32]);
        let cloud = MockCloudTransport::new();
        let _store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let vault_id = VaultId::new([0x09u8; 16]);
        upload_manifest_backup(
            &db_path,
            &sqlcipher_key,
            manifest_key.expose(),
            &vault_id,
            &cloud,
            temp.path(),
        )
        .await
        .expect("manifest upload should succeed");

        let result = read_cloud_snapshot_state(
            &cloud,
            temp.path(),
            &wrong_manifest_key,
            &vault_id,
            None,
            &sqlcipher_key,
        )
        .await;
        assert!(matches!(
            result,
            Err(SyncError::CloudManifestUnreadable { .. })
        ));
        assert!(!temp.path().join(CONFLICT_PROBE_DB_FILE_NAME).exists());
    }

    #[tokio::test]
    async fn test_push_vault_first_push_with_no_cloud_manifest_skips_conflict_check_and_succeeds() {
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [7u8; 32];
        let sqlcipher_key = SqlcipherKey::from_bytes(key_bytes);
        let manifest_key = ManifestKey::from_bytes([8u8; 32]);
        let cloud = MockCloudTransport::new();
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let _uploaded_file_id = insert_single_chunk(
            &store,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            b"encrypted-payload",
        )
        .await
        .expect("chunk insert should succeed");
        let deleted_file_id = insert_single_chunk(
            &store,
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            b"queued-delete",
        )
        .await
        .expect("delete candidate insert should succeed");
        store
            .delete_node(deleted_file_id)
            .await
            .expect("delete should enqueue pending deletion");
        tokio::fs::create_dir_all(temp.path().join("pending"))
            .await
            .expect("pending dir should be created");
        tokio::fs::write(
            pending_blob_path(temp.path(), "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"),
            b"encrypted-payload",
        )
        .await
        .expect("staging blob should be written");

        let report = push_vault(
            &db_path,
            &sqlcipher_key,
            &manifest_key,
            &store,
            &cloud,
            &sample_header(),
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("push should succeed");

        assert_eq!(report.blobs_uploaded, 1);
        assert_eq!(report.snapshot_counter_after, 1);
        assert!(
            store
                .list_pending_deletions(10)
                .await
                .expect("pending deletions should load")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_push_vault_replaces_a_manifest_it_cannot_read_when_there_is_no_header() {
        // With a header, the salt in it decides: see the scenario tests for two devices. Without
        // one, nobody can open what is in the cloud, so the push repairs it.
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let old_key_bytes = [1u8; 32];
        let new_key_bytes = [7u8; 32];
        let old_manifest_key = ManifestKey::from_bytes([2u8; 32]);
        let new_manifest_key = ManifestKey::from_bytes([8u8; 32]);
        let old_sqlcipher_key = SqlcipherKey::from_bytes(old_key_bytes);
        let new_sqlcipher_key = SqlcipherKey::from_bytes(new_key_bytes);
        let cloud = MockCloudTransport::new();
        let staging_dir = temp.path();

        // A manifest with other keys.
        let old_db_path = temp.path().join("old_manifest.db");
        let old_store = setup_store(&old_db_path, &old_key_bytes)
            .await
            .expect("old store should be created");
        let old_manifest_key_bytes = Zeroizing::new(old_manifest_key.with_exposed(|bytes| *bytes));
        let old_vault_id = VaultId::new([0x01u8; 16]);
        upload_manifest_backup(
            &old_db_path,
            &old_sqlcipher_key,
            &old_manifest_key_bytes,
            &old_vault_id,
            &cloud,
            staging_dir,
        )
        .await
        .expect("old manifest upload should succeed");
        drop(old_store);

        let store = setup_store(&db_path, &new_key_bytes)
            .await
            .expect("new store should be created");
        insert_single_chunk(
            &store,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            b"encrypted-payload",
        )
        .await
        .expect("chunk insert should succeed");
        tokio::fs::create_dir_all(staging_dir.join("pending"))
            .await
            .expect("pending dir should be created");
        tokio::fs::write(
            pending_blob_path(staging_dir, "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"),
            b"encrypted-payload",
        )
        .await
        .expect("staging blob should be written");

        let report = push_vault(
            &db_path,
            &new_sqlcipher_key,
            &new_manifest_key,
            &store,
            &cloud,
            &sample_header(),
            staging_dir,
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("push should replace the manifest");

        assert_eq!(report.blobs_uploaded, 1);
        assert_eq!(report.snapshot_counter_after, 1);
    }

    #[tokio::test]
    async fn test_push_vault_aborts_when_cloud_counter_differs_with_conflict_error() {
        let temp = tempdir().expect("tempdir should be created");
        let local_db = temp.path().join("local.db");
        let cloud_db = temp.path().join("cloud.db");
        let key_bytes = [11u8; 32];
        let sqlcipher_key = SqlcipherKey::from_bytes(key_bytes);
        let manifest_key = ManifestKey::from_bytes([12u8; 32]);
        let cloud = MockCloudTransport::new();
        let local_store = setup_store(&local_db, &key_bytes)
            .await
            .expect("local store should be created");
        let cloud_store = setup_store(&cloud_db, &key_bytes)
            .await
            .expect("cloud store should be created");
        let _ = cloud_store
            .increment_snapshot_counter()
            .await
            .expect("counter increment should succeed");
        let sample_vault_id = VaultId::from_uuid(Uuid::parse_str(SAMPLE_VAULT_UUID).unwrap());
        upload_manifest_backup(
            &cloud_db,
            &sqlcipher_key,
            manifest_key.expose(),
            &sample_vault_id,
            &cloud,
            temp.path(),
        )
        .await
        .expect("manifest upload should succeed");

        let result = push_vault(
            &local_db,
            &sqlcipher_key,
            &manifest_key,
            &local_store,
            &cloud,
            &sample_header(),
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await;

        assert!(matches!(result, Err(SyncError::Conflict(_))));
    }

    #[tokio::test]
    async fn test_push_vault_leaves_another_vaults_folder_alone() {
        let temp = tempdir().unwrap();
        let db_path = temp.path().join("local.db");
        let key_bytes = [11u8; 32];
        let store = setup_store(&db_path, &key_bytes).await.unwrap();
        let cloud = MockCloudTransport::new();
        let mut other_header = sample_header();
        other_header.vault_id = Uuid::new_v4().to_string();
        upload_vault_header(&other_header, &cloud, temp.path())
            .await
            .unwrap();

        let result = push_vault(
            &db_path,
            &SqlcipherKey::from_bytes(key_bytes),
            &ManifestKey::from_bytes([12u8; 32]),
            &store,
            &cloud,
            &sample_header(),
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await;

        assert!(result.is_err(), "the sync must be refused");
        assert_eq!(
            crate::storage::cloud::read_cloud_vault_id(&cloud, temp.path())
                .await
                .unwrap(),
            Some(other_header.vault_id),
            "the other vault's header must still be there"
        );
        assert_eq!(
            cloud.list_blobs("").await.unwrap().len(),
            1,
            "nothing may be added to the other vault's folder"
        );
    }

    #[tokio::test]
    async fn test_push_vault_rolls_back_snapshot_counter_on_manifest_upload_failure() {
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [17u8; 32];
        let wrong_sqlcipher_key = SqlcipherKey::from_bytes([19u8; 32]);
        let manifest_key = ManifestKey::from_bytes([18u8; 32]);
        let cloud = MockCloudTransport::new();
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");

        let result = push_vault(
            &db_path,
            &wrong_sqlcipher_key,
            &manifest_key,
            &store,
            &cloud,
            &sample_header(),
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await;

        assert!(matches!(
            result,
            Err(SyncError::PushManifestBackupFailed { .. })
        ));
        assert_eq!(
            store
                .get_meta("snapshot_counter")
                .await
                .expect("meta should load"),
            Some("0".to_owned())
        );
    }

    #[tokio::test]
    async fn test_drive_blob_downloads_records_verification_failure_and_deletes_file() {
        let temp = tempdir().expect("tempdir should be created");
        let cloud = MockCloudTransport::new();
        let blob_name = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned();
        let remote_path = format!("vault/{blob_name}.blob");
        let upload_path = temp.path().join("upload.blob");
        tokio::fs::write(&upload_path, b"payload-a")
            .await
            .expect("upload path should write");
        cloud
            .upload_blob(&upload_path, &remote_path)
            .await
            .expect("mock upload should succeed");
        tokio::fs::create_dir_all(temp.path().join("cache"))
            .await
            .expect("cache dir should be created");

        let result = drive_blob_downloads(
            vec![SyncChunkRecord {
                blob_name: blob_name.clone(),
                blake3_checksum: [0xCD; 32],
            }],
            &cloud,
            temp.path(),
            1,
        )
        .await;

        assert!(matches!(result, Err((verification, _)) if verification == vec![blob_name]));
        assert!(!cache_blob_path(temp.path(), "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").exists());
    }

    #[tokio::test]
    async fn test_delete_vault_from_cloud_partial_failure_records_failed_blobs() {
        let temp = tempdir().expect("tempdir should be created");
        let cloud = MockCloudTransport::new();
        let source = temp.path().join("blob.bin");
        tokio::fs::write(&source, b"x")
            .await
            .expect("source should be created");
        let ok_blob = "vault/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.blob";
        let fail_blob = "vault/bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb.blob";
        cloud
            .upload_blob(&source, ok_blob)
            .await
            .expect("upload should work");
        cloud
            .upload_blob(&source, fail_blob)
            .await
            .expect("upload should work");
        cloud
            .upload_blob(&source, MANIFEST_BACKUP_BLOB_NAME)
            .await
            .expect("manifest should upload");
        cloud
            .upload_blob(&source, VAULT_HEADER_BLOB_NAME)
            .await
            .expect("header should upload");
        cloud
            .inject_failure(fail_blob, CloudTransportErrorKind::Timeout)
            .await;

        let report = delete_vault_from_cloud(&cloud)
            .await
            .expect("delete should return report");
        assert_eq!(report.vault_blobs_deleted, 1);
        assert_eq!(report.vault_blobs_failed, vec![fail_blob.to_owned()]);
        assert!(report.manifest_backup_deleted);
        assert!(report.vault_header_deleted);
    }

    #[tokio::test]
    async fn test_pull_vault_pending_deletion_delete_failure_preserves_queue_for_retry() {
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [21u8; 32];
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let cloud = MockCloudTransport::new();
        let file_id = insert_single_chunk(
            &store,
            "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
            b"pending-delete",
        )
        .await
        .expect("chunk insert should succeed");
        store
            .delete_node(file_id)
            .await
            .expect("delete should enqueue pending deletion");
        cloud
            .inject_failure(
                "vault/cccccccc-cccc-4ccc-8ccc-cccccccccccc.blob",
                CloudTransportErrorKind::Timeout,
            )
            .await;

        pull_vault(
            temp.path(),
            &SqlcipherKey::from_bytes([1; 32]),
            &ManifestKey::from_bytes([2; 32]),
            &store,
            &cloud,
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("pull should succeed");

        assert_eq!(
            store
                .list_pending_deletions(10)
                .await
                .expect("pending deletions should load"),
            vec!["cccccccc-cccc-4ccc-8ccc-cccccccccccc".to_owned()]
        );
    }

    #[tokio::test]
    async fn test_pull_vault_pending_deletion_retries_eventually_clear_queue() {
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [22u8; 32];
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let cloud = MockCloudTransport::new();
        let file_id = insert_single_chunk(
            &store,
            "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
            b"pending-delete",
        )
        .await
        .expect("chunk insert should succeed");
        store
            .delete_node(file_id)
            .await
            .expect("delete should enqueue pending deletion");
        cloud
            .inject_failure(
                "vault/dddddddd-dddd-4ddd-8ddd-dddddddddddd.blob",
                CloudTransportErrorKind::Timeout,
            )
            .await;

        pull_vault(
            temp.path(),
            &SqlcipherKey::from_bytes([1; 32]),
            &ManifestKey::from_bytes([2; 32]),
            &store,
            &cloud,
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("first pull should succeed");
        assert_eq!(
            store
                .list_pending_deletions(10)
                .await
                .expect("pending deletions should load"),
            vec!["dddddddd-dddd-4ddd-8ddd-dddddddddddd".to_owned()]
        );

        pull_vault(
            temp.path(),
            &SqlcipherKey::from_bytes([1; 32]),
            &ManifestKey::from_bytes([2; 32]),
            &store,
            &cloud,
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("second pull should succeed");
        assert!(
            store
                .list_pending_deletions(10)
                .await
                .expect("pending deletions should load")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_pull_vault_pending_deletion_not_found_in_cloud_clears_queue() {
        // Scenario: file deleted locally before first sync. The blob was never
        // uploaded, so the cloud returns NotFound. drain_pending_deletions must
        // treat this as idempotent success and clear the row.
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [23u8; 32];
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let cloud = MockCloudTransport::new();
        let file_id = insert_single_chunk(
            &store,
            "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee",
            b"never-uploaded",
        )
        .await
        .expect("chunk insert should succeed");
        store
            .delete_node(file_id)
            .await
            .expect("delete should enqueue pending deletion");
        cloud
            .inject_failure(
                "vault/eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee.blob",
                CloudTransportErrorKind::NotFound,
            )
            .await;

        pull_vault(
            temp.path(),
            &SqlcipherKey::from_bytes([1; 32]),
            &ManifestKey::from_bytes([2; 32]),
            &store,
            &cloud,
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("pull should succeed");

        assert!(
            store
                .list_pending_deletions(10)
                .await
                .expect("pending deletions should load")
                .is_empty(),
            "NotFound from cloud should clear the pending deletion row"
        );
    }

    #[tokio::test]
    async fn test_pull_vault_skips_cloud_download_for_blob_present_in_pending_directory() {
        // Scenario: device B has a locally-staged blob in pending/ that was never uploaded
        // (conflict detected before push). After a pull both device B's and
        // device A's chunk records coexist in the DB. pull_vault must recognise device B's
        // own pending blob by falling back to pending_blob_path so it does not attempt a
        // cloud download that would fail (the blob has never been uploaded).
        let temp = tempdir().expect("tempdir should be created");
        let db_path = temp.path().join("manifest.db");
        let key_bytes = [30u8; 32];
        let store = setup_store(&db_path, &key_bytes)
            .await
            .expect("store should be created");
        let cloud = MockCloudTransport::new();
        let payload = b"locally-staged-blob";
        let blob_name = "ffffffff-ffff-4fff-8fff-ffffffffffff";
        let _file_id = insert_single_chunk(&store, blob_name, payload)
            .await
            .expect("chunk insert should succeed");

        tokio::fs::create_dir_all(temp.path().join("pending"))
            .await
            .expect("pending dir should be created");
        tokio::fs::write(pending_blob_path(temp.path(), blob_name), payload)
            .await
            .expect("pending blob should be written");

        let report = pull_vault(
            &db_path,
            &SqlcipherKey::from_bytes([1; 32]),
            &ManifestKey::from_bytes([2; 32]),
            &store,
            &cloud,
            temp.path(),
            &SyncConfig::default(),
            None,
        )
        .await
        .expect("pull should succeed without attempting cloud download for pending blob");

        assert_eq!(
            report.blobs_downloaded, 0,
            "pending blob should not be downloaded from cloud"
        );
        assert_eq!(
            report.blobs_skipped_present, 1,
            "pending blob should be counted as already present"
        );
    }

    #[test]
    fn test_build_blob_remote_path_constructs_vault_path_for_uuid() {
        let uuid = uuid::Uuid::new_v4().hyphenated().to_string();
        let result =
            super::build_blob_remote_path(&uuid).expect("should succeed for valid UUID v4");
        assert_eq!(result, format!("vault/{uuid}.blob"));
    }

    #[test]
    fn test_build_blob_remote_path_passes_through_full_shared_path() {
        let path = "shared/some-file-share-id/some-blob-uuid.blob";
        let result = super::build_blob_remote_path(path).expect("should succeed for full path");
        assert_eq!(result, path);
    }
}
