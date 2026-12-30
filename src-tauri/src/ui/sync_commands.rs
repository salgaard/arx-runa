//! Cloud sync commands.

use std::time::{SystemTime, UNIX_EPOCH};

use tauri::State;
use tauri::ipc::Channel;

use crate::auth::local_header::read_current_header;
use crate::auth::session::{OpenVault, VaultHandle};
use crate::crypto::VaultId;
use crate::storage::SqlCipherMetadataStore;
use crate::storage::cloud::backup::sync_to_destination;
use crate::storage::cloud::destination_session::{
    DestinationSession, DestinationType, list_destination_sessions,
};
use crate::storage::cloud::folder_check::check_folder_before_writing;
use crate::storage::cloud::key_upload::{FetchedManifest, download_manifest_to_pull};
use crate::storage::cloud::pull::{
    complete_pulled_database, discard_pulled_database, pulled_database_path,
    remove_pulled_database, reopen_after_failed_replacement, replace_database,
};
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::cloud::{
    CloudTransportError, PushReport, SyncConfig, VAULT_HEADER_BLOB_NAME, push_vault,
};
use crate::storage::device_id::get_or_create_device_id;
use crate::storage::metadata_store::MetadataStore;
use crate::ui::commands_common::{
    ProgressChannel, connected_storage, lock_out_sync, require_active_session,
};
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::types::{
    DestinationHealth, ReconcileResult, SyncProgressUpdate, SyncResult, SyncStatus,
};

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// Pushes the active vault to the primary cloud destination: flush the epoch
/// buffer, push staged blobs + manifest backup + header, and clear the
/// post-recovery repair flag on success.
///
/// Shared by [`sync_to_cloud`] and the post-phrase-recovery auto-repair so both
/// reconcile a stale cloud snapshot identically. The caller is responsible for
/// keeping other syncs out, and for reading the vault header.
pub(crate) async fn push_active_vault(
    vault: &OpenVault,
    vault_header: &VaultHeader,
    progress_fn: &(dyn Fn(u32, u32, Option<&str>) + Send + Sync),
) -> Result<PushReport, IpcError> {
    let store = vault.store()?;
    let keys = vault.keys();
    let storage = connected_storage(vault).await?;
    vault.pack_small_files().await?;
    push_vault(
        vault.database_path(),
        &keys.sqlcipher_key,
        &keys.manifest_key,
        &store,
        &*storage,
        vault_header,
        vault.staging_directory(),
        &SyncConfig::default(),
        Some(progress_fn),
    )
    .await
    .map_err(IpcError::from)
}

/// Formats the current instant as an ISO 8601 UTC timestamp string.
///
/// Uses Howard Hinnant's `civil_from_days` algorithm so we have no
/// dependency on `chrono`.
fn now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let hms = secs % 86400;
    let days = secs / 86400;
    let h = hms / 3600;
    let m = (hms % 3600) / 60;
    let s = hms % 60;

    // civil_from_days (days since 1970-01-01 UTC → Gregorian date)
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

// ---------------------------------------------------------------------------
// Tauri IPC commands
// ---------------------------------------------------------------------------

/// Push local staged vault blobs, manifest backup, and vault header to the
/// primary cloud destination.
///
/// Progress is streamed via `progress` channel.
#[tauri::command]
pub async fn sync_to_cloud(
    progress: Channel<SyncProgressUpdate>,
    vault: VaultHandle,
    state: State<'_, AppState>,
) -> Result<SyncResult, IpcError> {
    let _sync_guard = vault
        .lock_out_sync()
        .ok_or_else(|| IpcError::InternalError("Sync already in progress".into()))?;

    // Wrap the Tauri channel in a ProgressChannel to gracefully handle
    // closed connections (M3: Streaming Progress Channel Validation)
    let progress_ch = ProgressChannel::new(progress);
    let progress_fn = {
        let progress = progress_ch.clone();
        move |files_done: u32, files_total: u32, label: Option<&str>| {
            let percent = (files_done * 100 / files_total.max(1)) as u8;
            let _ = progress.try_send_if_open(SyncProgressUpdate {
                percent,
                current_file: label.map(str::to_owned),
                files_processed: files_done,
                files_total,
            });
        }
    };

    let push = vault.run(async |vault| {
        let vault_header = read_current_header(&vault.header_path()?).await?;
        let push_report = push_active_vault(vault, &vault_header, &progress_fn).await?;
        vault.note_sync(now_iso8601());
        Ok::<_, IpcError>(push_report)
    });
    let push_report = push.await??;

    crate::ui::events::emit_sync_status(&state).await;

    Ok(SyncResult {
        files_uploaded: push_report.blobs_uploaded as u32,
        files_downloaded: 0,
        files_deleted: 0,
        conflicts: vec![],
        backup_failures: 0,
    })
}

/// Downloads the list of files in the cloud to the vault's staging folder.
async fn fetch_list(
    vault: &OpenVault,
    progress: &Channel<SyncProgressUpdate>,
) -> Result<FetchedManifest, IpcError> {
    let staging_dir = vault.staging_directory();
    let vault_header = read_current_header(&vault.header_path()?).await?;
    let keys = vault.keys();
    let cloud_transport = connected_storage(vault).await?;
    // Nothing is written here, but with other keys in the cloud nothing can be read either.
    let stored_copy = check_folder_before_writing(
        &*cloud_transport,
        staging_dir,
        &vault_header,
        &*vault.store()?,
        &keys.manifest_key,
        &keys.sqlcipher_key,
    )
    .await?;

    let _ = progress.send(SyncProgressUpdate {
        percent: 0,
        current_file: Some("Downloading cloud manifest".to_owned()),
        files_processed: 0,
        files_total: 1,
    });

    // One from a pull that was stopped halfway.
    remove_pulled_database(staging_dir).await?;
    let crypto_vault_id = uuid::Uuid::parse_str(vault.id())
        .map_err(|_| IpcError::InternalError("An error occurred".into()))
        .map(VaultId::from_uuid)?;
    download_manifest_to_pull(
        &stored_copy,
        &*cloud_transport,
        staging_dir,
        &keys.manifest_key,
        &crypto_vault_id,
        &vault_header.argon2_salt,
        &pulled_database_path(staging_dir),
        &keys.sqlcipher_key,
    )
    .await
    .map_err(|e| IpcError::CloudError(format!("manifest download: {e}")))
}

/// Gives the vault the list that was downloaded, together with the files that only this device has. Returns the files
/// that got another name.
///
/// A lock must wait for this, or it would come in the middle of the replacement.
async fn take_over_list(
    vault: &OpenVault,
    fetched: &FetchedManifest,
) -> Result<Vec<String>, IpcError> {
    let staging_dir = vault.staging_directory();
    let keys = vault.keys();
    // Before the replacement, so that a failure leaves the vault as it was.
    let completed = async {
        // A pull only brings along files that have blobs.
        vault.pack_small_files().await?;
        let store = vault.store()?;
        let completed =
            complete_pulled_database(fetched, &store, &keys.sqlcipher_key, staging_dir).await?;
        Ok::<_, IpcError>(completed)
    }
    .await;
    if completed.is_err() {
        discard_pulled_database(staging_dir).await;
    }
    let conflicts_renamed = completed?;

    // Replace the local vault DB with the downloaded cloud manifest so that
    // device2 adopts the authoritative cloud state (including its root node
    // UUID and complete file hierarchy) rather than attempting a partial merge
    // that fails when devices have divergent root UUIDs.
    // Others may still have the database for a moment, so the replacement tries it several times.
    vault.close_store();
    let database_path = vault.database_path();
    // A lock waits for this, but not until a virus scanner has closed the file.
    let lock_is_waiting = || vault.is_locking();
    if let Err(error) = replace_database(database_path, staging_dir, lock_is_waiting).await {
        match reopen_after_failed_replacement(database_path, &keys.sqlcipher_key, staging_dir).await
        {
            Ok(recovered) => vault.replace_store(recovered),
            Err(open_error) => {
                tracing::error!(?open_error, "the vault's database can't be opened any more");
            }
        }
        return Err(IpcError::InternalError(format!(
            "replace vault DB: {error}"
        )));
    }
    let store = SqlCipherMetadataStore::open(database_path, &keys.sqlcipher_key).await?;
    vault.replace_store(store);
    Ok(conflicts_renamed)
}

/// Replaces the list of files on this device with the one from the cloud, and adds the files that only
/// this device has. Blobs are downloaded later, when a file is opened. Call this after `sync_to_cloud`
/// returns a `Conflict` error, so that the next sync works again.
///
/// Progress is streamed via `progress` channel.
#[tauri::command]
pub async fn pull_and_reconcile(
    progress: Channel<SyncProgressUpdate>,
    vault: VaultHandle,
    state: State<'_, AppState>,
) -> Result<ReconcileResult, IpcError> {
    // This replaces the database, so what others write to it meanwhile would be lost.
    let _sync_guard = lock_out_sync(&vault)?;

    let fetch = vault.run(async |vault| fetch_list(vault, &progress).await);
    let fetched = fetch.await??;

    let _ = progress.send(SyncProgressUpdate {
        percent: 25,
        current_file: Some("Replacing local manifest".to_owned()),
        files_processed: 0,
        files_total: 1,
    });

    let replacement = vault.finish(async |vault| take_over_list(vault, &fetched).await);
    let conflicts_renamed = replacement.await??;

    let end = vault.run(async |vault| {
        // Read cloud_counter from the newly opened DB (it matches the manifest backup counter).
        // The queue of deletions waits for the next push. Until the cloud has a list with those deletions,
        // another device can add the files again.
        let cloud_counter = vault
            .store()?
            .get_meta("snapshot_counter")
            .await?
            .ok_or_else(|| {
                IpcError::InternalError("snapshot_counter missing from manifest".into())
            })?
            .parse::<u64>()
            .map_err(|_| {
                IpcError::InternalError("snapshot_counter is not a valid integer".into())
            })?;

        let _ = progress.send(SyncProgressUpdate {
            percent: 100,
            current_file: None,
            files_processed: 0,
            files_total: 0,
        });

        // Best-effort: revoke shares that have passed their expiry deadline.
        crate::ui::sharing_commands::sweep_expired_shares(vault).await;
        Ok::<_, IpcError>(cloud_counter)
    });
    let cloud_counter = end.await??;

    crate::ui::events::emit_sync_status(&state).await;

    Ok(ReconcileResult {
        cloud_counter,
        conflicts_renamed,
    })
}

/// Check the current sync status.
#[tauri::command]
pub async fn get_sync_status(state: State<'_, AppState>) -> Result<SyncStatus, IpcError> {
    state.session_manager.reset_timer().await;
    Ok(crate::ui::events::current_sync_status(&state).await)
}

/// Copies the vault to one or all backup destinations.
///
/// If `destination_id` is `None`, syncs to all configured backup destinations.
/// Progress is streamed via `progress` channel.
#[tauri::command]
pub async fn sync_backup(
    destination_id: Option<String>,
    progress: Channel<SyncProgressUpdate>,
    vault: VaultHandle,
) -> Result<SyncResult, IpcError> {
    let _sync_guard = vault
        .lock_out_sync()
        .ok_or_else(|| IpcError::InternalError("Sync already in progress".into()))?;
    let backup =
        vault.run(async |vault| back_up(vault, destination_id.as_deref(), &progress).await);
    backup.await?
}

async fn back_up(
    vault: &OpenVault,
    destination_id: Option<&str>,
    progress: &Channel<SyncProgressUpdate>,
) -> Result<SyncResult, IpcError> {
    let staging_dir = vault.staging_directory();

    // Parse header once before the destination loop so sensitive fields can be stripped.
    let vault_header = read_current_header(&vault.header_path()?).await?;

    let keys = vault.keys();
    let crypto_vault_id = uuid::Uuid::parse_str(vault.id())
        .map_err(|_| IpcError::InternalError("An error occurred".into()))
        .map(VaultId::from_uuid)?;

    let db_store = vault.store()?;
    let db = &*db_store;

    vault.pack_small_files().await?;

    // Collect backup destinations, optionally filtered by ID.
    let all_sessions = list_destination_sessions(db)
        .await
        .map_err(IpcError::from)?;
    let current_device_id = get_or_create_device_id().await.map_err(IpcError::from)?;

    let backup_dests: Vec<DestinationSession> = all_sessions
        .into_iter()
        .filter(|d| !d.is_primary)
        .filter(|d| destination_id.is_none_or(|id| d.destination_id == id))
        .filter(|d| {
            if d.destination_type == DestinationType::LocalPath {
                let owned = d.device_id.as_deref() == Some(current_device_id.as_str());
                if !owned {
                    tracing::debug!(
                        destination_id = %d.destination_id,
                        "skipping a folder — belongs to a different device"
                    );
                }
                owned
            } else {
                true
            }
        })
        .collect();

    if backup_dests.is_empty() {
        return Ok(SyncResult {
            files_uploaded: 0,
            files_downloaded: 0,
            files_deleted: 0,
            conflicts: vec![],
            backup_failures: 0,
        });
    }

    // All blob names currently referenced in the DB — used to find what to delete and for
    // failure-record cleanup.
    let chunks = db.list_sync_chunks().await.map_err(IpcError::from)?;
    let all_blob_names: std::collections::HashSet<String> =
        chunks.iter().map(|c| c.blob_name.clone()).collect();

    // Per-invocation temp directory — unique UUID prevents races with any concurrent call
    // that somehow bypasses the guard (belt-and-suspenders), and also lets downloaded
    // blobs be reused across multiple backups without re-downloading from primary.
    let mirror_temp_dir = staging_dir
        .join("mirror-temp")
        .join(uuid::Uuid::new_v4().to_string());

    let primary_transport = vault.storage();

    let mut total_uploaded: u32 = 0;
    let mut total_deleted: u32 = 0;
    let mut total_failed: u32 = 0;
    // One backup that fails must not stop the others, so the error is returned at the end.
    let mut first_error: Option<IpcError> = None;

    let report_progress = |done: u32, total: u32, label: Option<&str>| {
        let _ = progress.send(SyncProgressUpdate {
            percent: (done * 100 / total.max(1)) as u8,
            current_file: label.map(str::to_owned),
            files_processed: done,
            files_total: total,
        });
    };

    for dest in &backup_dests {
        let transport = match vault.connector().connect(dest) {
            Ok(transport) => transport,
            // The vault was locked, so there is nobody to copy the next one for.
            Err(error @ CloudTransportError::ConnectionClosed) => {
                first_error.get_or_insert(error.into());
                break;
            }
            Err(error) => {
                tracing::warn!(destination_id = %dest.destination_id, error = %error, "can't connect a backup");
                // Without this, the backup would be shown as in sync.
                db.record_backup_failure(VAULT_HEADER_BLOB_NAME, &dest.destination_id)
                    .await?;
                first_error.get_or_insert(IpcError::InvalidInput(format!(
                    "The backup \"{}\" can't be used any more, because of its folder or its login. \
                     Delete it on the Destinations page, and add it again.",
                    dest.label
                )));
                continue;
            }
        };

        let result = sync_to_destination(
            &dest.destination_id,
            &all_blob_names,
            &*transport,
            &*primary_transport,
            db,
            vault.database_path(),
            &keys.sqlcipher_key,
            &keys.manifest_key,
            &crypto_vault_id,
            &vault_header,
            staging_dir,
            &mirror_temp_dir,
            &report_progress,
        )
        .await;

        match result {
            Ok(counts) => {
                total_uploaded += counts.uploaded;
                total_failed += counts.failed;
                total_deleted += counts.deleted;
            }
            Err(error) => {
                tracing::warn!(destination_id = %dest.destination_id, error = %error, "backup failed");
                first_error.get_or_insert(error.into());
            }
        }
    }

    // Clean up the per-invocation temp directory (contains blobs downloaded from primary
    // that were not found in local staging). Errors here are non-fatal.
    let _ = tokio::fs::remove_dir_all(&mirror_temp_dir).await;

    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(SyncResult {
        files_uploaded: total_uploaded,
        files_downloaded: 0,
        files_deleted: total_deleted,
        conflicts: vec![],
        backup_failures: total_failed,
    })
}

/// Returns per-destination counts of backup blobs that have failed to upload
/// and are pending retry on the next `sync_backup` run.
#[tauri::command]
pub async fn get_backup_health(
    state: State<'_, AppState>,
) -> Result<Vec<DestinationHealth>, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    let failure_counts = db
        .get_backup_failure_counts()
        .await
        .map_err(IpcError::from)?;

    let pending_counts = db
        .get_pending_backup_counts()
        .await
        .map_err(IpcError::from)?;

    // Merge: collect all destination IDs from either table.
    let mut map: std::collections::HashMap<String, (u32, u32)> = std::collections::HashMap::new();
    for (dest_id, failures) in failure_counts {
        map.entry(dest_id).or_default().0 = failures;
    }
    for (dest_id, pending) in pending_counts {
        map.entry(dest_id).or_default().1 = pending;
    }

    Ok(map
        .into_iter()
        .map(
            |(destination_id, (pending_failure_blobs, pending_blobs))| DestinationHealth {
                destination_id,
                pending_failure_blobs,
                pending_blobs,
            },
        )
        .collect())
}
