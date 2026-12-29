//! Copies of the vault in the backup destinations.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use super::destination_session::list_destination_sessions;
use super::folder_check::{FolderContents, check_backup_before_writing};
use super::key_upload::{VaultToSend, remove_next_manifests};
use super::manifest_backup::MANIFEST_BACKUP_BLOB_NAME;
use super::old_versions::{empty_trash_once_a_day, remove_old_lists};
use super::sync::{SyncError, pending_blob_path};
use super::vault_header::VaultHeader;
use super::vault_header_io::{VAULT_HEADER_BLOB_NAME, upload_vault_header};
use super::{CloudTransport, CloudTransportError};
use crate::crypto::{ManifestKey, SqlcipherKey, VaultId};
use crate::storage::error::StorageError;
use crate::storage::sqlcipher::SqlCipherMetadataStore;
use crate::storage::validation::validate_blob_name_uuid_v4;

/// Folder with the vault's blobs, relative to the vault's own folder in the cloud.
pub(super) const BLOB_FOLDER: &str = "vault/";
const LIST_BLOBS_MAX_ATTEMPTS: u32 = 3;
const LIST_BLOBS_RETRY_DELAY: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(5)
};

/// Path of a blob in the cloud, relative to the vault's folder.
pub(crate) fn blob_remote_path(blob_name: &str) -> String {
    format!("{BLOB_FOLDER}{blob_name}.blob")
}

/// Name of the blob at a path from [`blob_remote_path`], or `None` for any other file.
fn blob_name_at(remote_path: &str) -> Option<&str> {
    remote_path
        .strip_prefix(BLOB_FOLDER)?
        .strip_suffix(".blob")
        .filter(|name| !name.is_empty())
}

/// Notes for every backup destination that it needs these blobs.
///
/// Call it before the blobs are uploaded. An upload that stops halfway has already removed
/// some of them from the computer, and nothing else remembers that the backups need them.
pub(super) async fn queue_for_backups(
    metadata_store: &SqlCipherMetadataStore,
    blob_names: &[String],
) -> Result<(), StorageError> {
    if blob_names.is_empty() {
        return Ok(());
    }
    let destinations = list_destination_sessions(metadata_store).await?;
    for destination in destinations.iter().filter(|found| !found.is_primary) {
        metadata_store
            .bulk_insert_pending_backup(blob_names, &destination.destination_id)
            .await?;
    }
    Ok(())
}

/// What happened in one run of [`sync_to_destination`].
#[derive(Debug, Default)]
pub(crate) struct BackupCounts {
    /// Blobs copied to the backup.
    pub(crate) uploaded: u32,
    /// Blobs and other parts of the backup that failed. They are tried again next time.
    pub(crate) failed: u32,
    /// Blobs removed from the backup because the vault no longer has them.
    pub(crate) deleted: u32,
}

/// Saves whether one part of the backup worked, so a failure shows until that part works again.
async fn save_result(
    metadata_store: &SqlCipherMetadataStore,
    destination_id: &str,
    part: &str,
    result: Result<(), impl std::fmt::Display>,
    counts: &mut BackupCounts,
) -> Result<(), StorageError> {
    match result {
        Ok(()) => {
            metadata_store
                .clear_backup_failure(part, destination_id)
                .await
        }
        Err(error) => {
            tracing::warn!(destination_id, part, error = %error, "a part of the backup failed");
            counts.failed += 1;
            metadata_store
                .record_backup_failure(part, destination_id)
                .await
        }
    }
}

/// Lists the files in the backup's blob folder. Tries again when it fails.
async fn list_backup(
    destination_transport: &dyn CloudTransport,
) -> Result<Vec<String>, CloudTransportError> {
    let mut attempt = 1;
    loop {
        match destination_transport.list_blobs(BLOB_FOLDER).await {
            Err(error)
                if attempt < LIST_BLOBS_MAX_ATTEMPTS
                    && !matches!(error, CloudTransportError::NotFound) =>
            {
                tracing::warn!(attempt, error = %error, "could not list the backup; trying again");
                tokio::time::sleep(LIST_BLOBS_RETRY_DELAY).await;
                attempt += 1;
            }
            result => return result,
        }
    }
}

/// Copies one blob to the backup, from this computer if it still waits for the primary
/// storage, and otherwise from the primary storage.
///
/// Downloaded blobs stay in `download_dir`, so the next backup can use them too.
async fn copy_blob(
    blob_name: &str,
    destination_transport: &dyn CloudTransport,
    primary_transport: &dyn CloudTransport,
    staging_dir: &Path,
    download_dir: &Path,
) -> Result<(), CloudTransportError> {
    let remote_path = blob_remote_path(blob_name);
    let mut local_path = pending_blob_path(staging_dir, blob_name);
    if !tokio::fs::try_exists(&local_path).await? {
        local_path = download_dir.join(format!("{blob_name}.blob"));
        if !tokio::fs::try_exists(&local_path).await? {
            tokio::fs::create_dir_all(download_dir).await?;
            primary_transport
                .download_blob(&remote_path, &local_path)
                .await?;
        }
    }
    destination_transport
        .upload_blob(&local_path, &remote_path)
        .await
}

/// Deletes the blobs in the backup that the vault no longer has, and returns how many.
///
/// Blobs that can't be deleted are harmless, and the next backup tries again.
async fn delete_removed_blobs(
    destination_id: &str,
    destination_transport: &dyn CloudTransport,
    paths_in_backup: &[String],
    all_blob_names: &HashSet<String>,
) -> u32 {
    let mut deleted = 0;
    for remote_path in paths_in_backup {
        let Some(blob_name) = blob_name_at(remote_path) else {
            continue;
        };
        if all_blob_names.contains(blob_name) {
            continue;
        }
        if validate_blob_name_uuid_v4(blob_name).is_err() {
            tracing::warn!(destination_id, %remote_path, "skipping a file that isn't a blob");
            continue;
        }
        let mut result = destination_transport.move_to_trash(remote_path).await;
        if let Err(error) = &result {
            tracing::warn!(destination_id, %remote_path, error = %error, "could not delete a blob; trying again");
            tokio::time::sleep(Duration::from_secs(3)).await;
            result = destination_transport.move_to_trash(remote_path).await;
        }
        match result {
            Ok(()) => deleted += 1,
            Err(error) => {
                tracing::warn!(destination_id, %remote_path, error = %error, "could not delete a blob");
            }
        }
    }
    deleted
}

/// Brings one backup destination up to date: the blobs, the manifest backup and the vault
/// header, and removes the blobs that the vault no longer has.
///
/// Copies what is in the backup's queue and what the backup turns out to miss. Everything that
/// fails is counted and saved as a backup failure, and the rest goes on.
///
/// `all_blob_names` are the blobs of the vault. `progress` gets the copied blobs, the total and
/// a label.
///
/// # Errors
///
/// [`SyncError::FolderHasAnotherVault`] if the folder holds another vault,
/// [`SyncError::BackupHasUnknownKeys`] if it holds this vault with keys that this device doesn't
/// know, and [`SyncError::Storage`] if the queue can't be read or changed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_to_destination(
    destination_id: &str,
    all_blob_names: &HashSet<String>,
    destination_transport: &dyn CloudTransport,
    primary_transport: &dyn CloudTransport,
    metadata_store: &SqlCipherMetadataStore,
    db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
    manifest_key: &ManifestKey,
    vault_id: &VaultId,
    vault_header: &VaultHeader,
    staging_dir: &Path,
    download_dir: &Path,
    progress: &(dyn Fn(u32, u32, Option<&str>) + Send + Sync),
) -> Result<BackupCounts, SyncError> {
    let mut counts = BackupCounts::default();

    // Everything below writes to the folder, and also deletes what isn't in this
    // vault. So stop if the folder holds another vault, or newer keys from another device.
    let folder_contents = match check_backup_before_writing(
        destination_transport,
        staging_dir,
        vault_header,
        metadata_store,
    )
    .await
    {
        Err(error @ (SyncError::FolderHasAnotherVault | SyncError::BackupHasUnknownKeys)) => {
            // Without this, the backup would be shown as in sync.
            metadata_store
                .record_backup_failure(VAULT_HEADER_BLOB_NAME, destination_id)
                .await?;
            return Err(error);
        }
        Err(error) => {
            tracing::warn!(destination_id, error = %error, "could not check whose vault the backup folder holds");
            Err(error)
        }
        contents => contents,
    };
    // A folder that can't be checked only gets new blobs: nothing in it is replaced or deleted.
    // A damaged header is replaced, because that repairs the backup.
    let may_replace = folder_contents.is_ok();
    let is_this_vault =
        may_replace && !matches!(folder_contents, Ok(FolderContents::DamagedHeader));

    // An empty backup and a drive that isn't connected look the same. Only the backup takes the
    // header, and for the drive it would be wrong to download the whole vault.
    let first_header = match folder_contents {
        Ok(FolderContents::Empty) => {
            Some(upload_vault_header(vault_header, destination_transport, staging_dir).await)
        }
        _ => None,
    };
    let is_connected = !matches!(first_header, Some(Err(_)));

    let listed = if may_replace {
        match list_backup(destination_transport).await {
            Ok(paths) => Ok(Some(paths)),
            Err(CloudTransportError::NotFound) => Ok(is_connected.then(Vec::new)),
            Err(error) => Err(error),
        }
    } else {
        Ok(None)
    };
    if may_replace {
        save_result(
            metadata_store,
            destination_id,
            BLOB_FOLDER,
            listed.as_ref().map(|_| ()),
            &mut counts,
        )
        .await?;
    }
    let paths_in_backup = listed.unwrap_or(None);
    let present: HashSet<&str> = paths_in_backup
        .iter()
        .flatten()
        .filter_map(|path| blob_name_at(path))
        .collect();
    if paths_in_backup.is_some() {
        let missing: Vec<String> = all_blob_names
            .iter()
            .filter(|name| !present.contains(name.as_str()))
            .cloned()
            .collect();
        metadata_store
            .bulk_insert_pending_backup(&missing, destination_id)
            .await?;
    }

    // The queue can hold blobs that the vault no longer has, and blobs that another device has
    // copied since. rclone gives a file its name when it is complete, so what is there is whole.
    let (to_copy, done): (Vec<String>, Vec<String>) = metadata_store
        .list_pending_backups(destination_id)
        .await?
        .into_iter()
        .partition(|name| all_blob_names.contains(name) && !present.contains(name.as_str()));
    for blob_name in &done {
        metadata_store
            .clear_pending_backup(blob_name, destination_id)
            .await?;
        metadata_store
            .clear_backup_failure(blob_name, destination_id)
            .await?;
    }

    let blobs_total = to_copy.len() as u32;
    progress(0, blobs_total, Some(destination_id));
    for blob_name in &to_copy {
        let result = copy_blob(
            blob_name,
            destination_transport,
            primary_transport,
            staging_dir,
            download_dir,
        )
        .await;
        if result.is_ok() {
            counts.uploaded += 1;
            metadata_store
                .clear_pending_backup(blob_name, destination_id)
                .await?;
        }
        save_result(
            metadata_store,
            destination_id,
            blob_name,
            result,
            &mut counts,
        )
        .await?;
        progress(counts.uploaded, blobs_total, Some(blob_name));
    }

    // Both the manifest and the header are needed to recover the vault from this backup alone, and they
    // must have the same keys. If the new keys can't be sent first, the old pair stays.
    let vault_to_send = VaultToSend {
        vault_db_path: db_path,
        sqlcipher_key,
        manifest_key,
        vault_id,
        vault_header,
        staging_dir,
    };
    let replaced_keys = match folder_contents {
        Ok(FolderContents::ReplacedKeys) => vault_to_send
            .replace_keys_in_backup(destination_transport)
            .await
            .map_err(|error| error.to_string()),
        _ => Ok(()),
    };
    let mut has_manifest = false;
    if may_replace {
        let result = match &replaced_keys {
            Ok(()) => vault_to_send
                .send_manifest(destination_transport)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.clone()),
        };
        has_manifest = result.is_ok();
        save_result(
            metadata_store,
            destination_id,
            MANIFEST_BACKUP_BLOB_NAME,
            result,
            &mut counts,
        )
        .await?;
        if has_manifest {
            remove_next_manifests(destination_transport, vault_header, metadata_store).await;
        }
    }
    let header_result = match first_header {
        Some(result) => result.map_err(|error| error.to_string()),
        None if replaced_keys.is_err() => replaced_keys,
        None if may_replace => {
            upload_vault_header(vault_header, destination_transport, staging_dir)
                .await
                .map_err(|error| error.to_string())
        }
        None => folder_contents
            .map(|_| ())
            .map_err(|error| error.to_string()),
    };
    if has_manifest && header_result.is_ok() {
        remove_old_lists(destination_transport).await;
    }
    save_result(
        metadata_store,
        destination_id,
        VAULT_HEADER_BLOB_NAME,
        header_result,
        &mut counts,
    )
    .await?;

    if is_this_vault {
        // An old list still needs them, and it stays if the new one couldn't be sent.
        if has_manifest {
            counts.deleted = delete_removed_blobs(
                destination_id,
                destination_transport,
                paths_in_backup.as_deref().unwrap_or_default(),
                all_blob_names,
            )
            .await;
        }
        empty_trash_once_a_day(destination_transport, metadata_store).await;
    }
    Ok(counts)
}

/// Counts the files that would be lost if this backup became the primary storage and the old
/// one was emptied.
///
/// Files that still wait on this computer don't count, because the next sync uploads them to
/// whatever the primary storage is then.
///
/// Fails if the folder holds another vault, or this vault with keys that this device doesn't know.
pub(crate) async fn count_files_missing_from_backup(
    metadata_store: &SqlCipherMetadataStore,
    staging_dir: &Path,
    backup_transport: &dyn CloudTransport,
    vault_header: &VaultHeader,
) -> Result<u32, SyncError> {
    check_backup_before_writing(backup_transport, staging_dir, vault_header, metadata_store)
        .await?;
    let mut missing = HashSet::new();
    for blob in metadata_store.list_sync_chunks().await? {
        if !tokio::fs::try_exists(&pending_blob_path(staging_dir, &blob.blob_name)).await? {
            missing.insert(blob.blob_name);
        }
    }
    if missing.is_empty() {
        return Ok(0);
    }
    let paths_in_backup = match backup_transport.list_blobs(BLOB_FOLDER).await {
        Err(CloudTransportError::NotFound) => Vec::new(),
        result => result?,
    };
    for blob_name in paths_in_backup.iter().filter_map(|path| blob_name_at(path)) {
        missing.remove(blob_name);
    }
    Ok(metadata_store.count_files_with_blobs(missing).await?)
}
