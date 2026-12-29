//! Cloud sync commands.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use secrecy::SecretBox;
use tauri::State;
use tauri::ipc::Channel;
use zeroize::Zeroizing;

use crate::auth::OperationGuard;
use crate::auth::local_header::read_current_header;
use crate::crypto::{ManifestKey, SqlcipherKey, VaultId};
use crate::storage::SqlCipherMetadataStore;
use crate::storage::cloud::backup::{blob_remote_path, sync_to_destination};
use crate::storage::cloud::destination_session::{
    BackupSyncMode, DestinationSession, DestinationType, build_session_rclone_conf,
    connection_config, destroy_session_rclone_conf, get_primary_destination,
    list_destination_sessions, set_primary_destination,
};
use crate::storage::cloud::folder_check::{
    check_backup_before_writing, check_folder_before_writing, note_fetched_copy,
};
use crate::storage::cloud::key_upload::{
    FetchedManifest, VaultToSend, download_manifest_for_header, download_manifest_to_pull,
};
use crate::storage::cloud::pull::{
    complete_pulled_database, discard_pulled_database, pulled_database_path,
    remove_pulled_database, reopen_after_failed_replacement, replace_database,
};
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::cloud::{
    CloudEndpoint, CloudTransport, DestinationSessionPublic, PushReport, RcloneTransport,
    SyncConfig, SyncError, VAULT_HEADER_BLOB_NAME, pull_vault, push_vault,
};
use crate::storage::device_id::get_or_create_device_id;
use crate::storage::metadata_store::MetadataStore;
use crate::storage::staging::write_owner_only;
use crate::ui::commands_common::{
    ProgressChannel, connected_storage, extract_kek, lock_out_sync, rclone_binary_path,
    require_active_session,
};
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::types::{
    DestinationHealth, MigrationProgress, ReconcileResult, SyncProgressUpdate, SyncResult,
    SyncStatus,
};
use crate::ui::vault_paths::{resolve_vault_by_id, vault_db_path, vault_staging_dir};

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// Pushes the active vault to the primary cloud destination: flush the epoch
/// buffer, push staged blobs + manifest backup + header, and clear the
/// post-recovery repair flag on success.
///
/// Shared by [`sync_to_cloud`] and the post-phrase-recovery auto-repair so both
/// reconcile a stale cloud snapshot identically. The caller is responsible for
/// session/`sync_mutex` guarding and for reading the vault header.
pub(crate) async fn push_active_vault(
    state: &AppState,
    vault_id: &str,
    db_path: &std::path::Path,
    vault_header: &VaultHeader,
    progress_fn: &(dyn Fn(u32, u32, Option<&str>) + Send + Sync),
) -> Result<PushReport, IpcError> {
    let staging_dir = vault_staging_dir(vault_id);

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;
    let cloud_transport = connected_storage(state).await?;

    let sqlcipher_key = extract_sqlcipher_key(&state.session_manager).await?;
    let manifest_key = extract_manifest_key(&state.session_manager).await?;

    pack_small_files(state, db, &staging_dir).await?;

    push_vault(
        db_path,
        &sqlcipher_key,
        &manifest_key,
        db,
        &*cloud_transport,
        vault_header,
        &staging_dir,
        &SyncConfig::default(),
        Some(progress_fn),
    )
    .await
    .map_err(IpcError::from)
}

/// Packs the small files that are only in the database so far into blobs, so that they can be uploaded.
async fn pack_small_files(
    state: &AppState,
    db: &SqlCipherMetadataStore,
    staging_dir: &std::path::Path,
) -> Result<(), IpcError> {
    let kek = extract_kek(state).await?;
    let chunk_size_bytes = crate::storage::pipeline::read_chunk_size_bytes(db)
        .await
        .map_err(IpcError::from)?;
    let _flush_guard = state.flush_mutex.lock().await;
    crate::storage::vault_ops::flush_epoch_buffer(
        db,
        &kek,
        &staging_dir.join("pending"),
        chunk_size_bytes,
        None,
    )
    .await
    .map_err(IpcError::from)?;
    Ok(())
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

/// Builds `SqlcipherKey` inside the session closure — raw bytes never escape.
async fn extract_sqlcipher_key(
    session_manager: &crate::auth::SessionManager,
) -> Result<SqlcipherKey, IpcError> {
    session_manager
        .with_sqlcipher_key(|k| {
            let mut boxed = Box::new([0u8; 32]);
            boxed.copy_from_slice(k);
            SqlcipherKey::from_secret_box(SecretBox::new(boxed))
        })
        .await
        .map_err(IpcError::from)
}

/// Builds `ManifestKey` inside the session closure — raw bytes never escape.
async fn extract_manifest_key(
    session_manager: &crate::auth::SessionManager,
) -> Result<ManifestKey, IpcError> {
    session_manager
        .with_manifest_key(|k| {
            let mut boxed = Box::new([0u8; 32]);
            boxed.copy_from_slice(k);
            ManifestKey::from_secret_box(SecretBox::new(boxed))
        })
        .await
        .map_err(IpcError::from)
}

/// Writes a single-remote rclone config blob to `config_path` with
/// owner-only permissions, then constructs a [`RcloneTransport`] for that
/// destination.  Caller is responsible for calling
/// [`destroy_session_rclone_conf`] to wipe the file after use.
pub(crate) async fn build_destination_transport(
    binary_path: PathBuf,
    config_path: &std::path::Path,
    dest: &DestinationSession,
) -> Result<RcloneTransport, IpcError> {
    // Ensure the staging directory exists before writing the config file.
    if let Some(parent) = config_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| IpcError::InternalError(format!("staging dir creation failed: {e}")))?;
    }

    let config_blob = connection_config(dest).map_err(|e| IpcError::CloudError(e.to_string()))?;
    write_owner_only(config_path, config_blob.as_bytes())
        .await
        .map_err(IpcError::from)?;

    let dest_public = DestinationSessionPublic::from(dest);
    // CloudEndpoint is unused by RcloneTransport::new (parameter is `_endpoint`),
    // so we provide a best-effort value derived from the session fields.
    let endpoint = CloudEndpoint {
        provider: String::new(),
        bucket: dest.bucket.clone(),
        region: String::new(),
        endpoint: String::new(),
        path_prefix: dest.path_prefix.clone(),
    };

    RcloneTransport::new(
        binary_path,
        config_path.to_path_buf(),
        &endpoint,
        &dest_public,
        SyncConfig::default(),
    )
    .map_err(|e| IpcError::CloudError(e.to_string()))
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
    state: State<'_, AppState>,
) -> Result<SyncResult, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    let _sync_guard = state
        .sync_mutex
        .try_lock()
        .map_err(|_| IpcError::InternalError("Sync already in progress".into()))?;

    let vault_id = state
        .session_manager
        .active_vault_id()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let (vault_id, db_path, header_path) = resolve_vault_by_id(&vault_id)?;

    let vault_header = read_current_header(&header_path).await?;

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

    let push_report =
        push_active_vault(&state, &vault_id, &db_path, &vault_header, &progress_fn).await?;

    // Update cached sync status.
    *state.sync_status.write().await = SyncStatus {
        syncing: false,
        last_synced_at: Some(now_iso8601()),
        pending_changes: 0,
    };

    crate::ui::events::emit_sync_status(&state).await;

    Ok(SyncResult {
        files_uploaded: push_report.blobs_uploaded as u32,
        files_downloaded: 0,
        files_deleted: 0,
        conflicts: vec![],
        backup_failures: 0,
    })
}

/// Download the cloud manifest backup into a fresh local database, then pull
/// all vault blobs referenced by that manifest.  Replaces the in-memory store
/// with the newly-recovered one.
///
/// `vault_header_path` must point to the vault header JSON obtained from the
/// cloud (e.g. downloaded via `list_remote` / direct rclone).  The vault ID
/// embedded in the header is used to derive the local DB and staging paths.
///
/// Progress is streamed via `progress` channel.
#[tauri::command]
pub async fn recover_from_cloud(
    vault_header_path: PathBuf,
    progress: Channel<SyncProgressUpdate>,
    state: State<'_, AppState>,
) -> Result<(), IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    let header_bytes = tokio::fs::read(&vault_header_path)
        .await
        .map_err(|_| IpcError::NotFound("Vault header not found".into()))?;
    let vault_header: VaultHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| IpcError::InternalError("An error occurred".into()))?;
    vault_header
        .validate_structure()
        .map_err(|_| IpcError::InternalError("An error occurred".into()))?;
    let VaultHeader {
        vault_id,
        argon2_salt,
        ..
    } = vault_header;

    let db_path = vault_db_path(&vault_id);
    let staging_dir = vault_staging_dir(&vault_id);

    if let Some(parent) = db_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|_| IpcError::InternalError("An error occurred".into()))?;
    }

    let cloud_transport = state.cloud_transport.read().await.clone();
    let sqlcipher_key = extract_sqlcipher_key(&state.session_manager).await?;
    let manifest_key = extract_manifest_key(&state.session_manager).await?;

    let manifest_key_bytes = Zeroizing::new(manifest_key.with_exposed(|bytes| *bytes));
    let crypto_vault_id = uuid::Uuid::parse_str(&vault_id)
        .map_err(|_| IpcError::InternalError("An error occurred".into()))
        .map(VaultId::from_uuid)?;

    let fetched = download_manifest_for_header(
        &*cloud_transport,
        &staging_dir,
        &manifest_key_bytes,
        &crypto_vault_id,
        &argon2_salt,
        &db_path,
        &sqlcipher_key,
    )
    .await
    .map_err(|e| {
        tracing::error!("manifest backup download failed: {:?}", e);
        IpcError::CloudError("Failed to restore vault from cloud".into())
    })?;

    let key_bytes = Zeroizing::new(sqlcipher_key.with_exposed(|bytes| *bytes));
    let new_store = SqlCipherMetadataStore::open(&db_path, &key_bytes)
        .await
        .map_err(IpcError::from)?;
    note_fetched_copy(&new_store, &fetched).await;

    let progress_fn = {
        let progress = progress.clone();
        move |files_done: u32, files_total: u32, label: Option<&str>| {
            let percent = (files_done * 100 / files_total.max(1)) as u8;
            let _ = progress.send(SyncProgressUpdate {
                percent,
                current_file: label.map(str::to_owned),
                files_processed: files_done,
                files_total,
            });
        }
    };

    pull_vault(
        &db_path,
        &sqlcipher_key,
        &manifest_key,
        &new_store,
        &*cloud_transport,
        &staging_dir,
        &SyncConfig::default(),
        Some(&progress_fn),
    )
    .await
    .map_err(|e| {
        tracing::error!("pull_vault failed during recover_from_cloud: {:?}", e);
        IpcError::CloudError("Cloud operation failed".into())
    })?;

    state
        .session_manager
        .replace_metadata_store(Some(Arc::new(new_store)))
        .await
        .map_err(IpcError::from)?;

    Ok(())
}

/// Adds the files that only this device has to the list that was downloaded.
///
/// Returns the files that got another name, and a guard: the lock waits for it, so that it doesn't come in
/// the middle of the replacement.
///
/// The user can have opened another vault during the download, or have given this one new keys with a
/// recovery. Both must fail here. So this uses the key that the vault has now, which doesn't open a list
/// with the old one.
async fn complete_pull(
    state: &AppState,
    vault_id: &str,
    fetched: &FetchedManifest,
    staging_dir: &std::path::Path,
) -> Result<(Vec<String>, OperationGuard), IpcError> {
    let operation = state.session_manager.begin_vault_operation(vault_id);
    let operation = operation.await?;
    let sqlcipher_key = extract_sqlcipher_key(&state.session_manager).await?;
    let sqlcipher_key = Zeroizing::new(sqlcipher_key.with_exposed(|bytes| *bytes));
    // A pull only brings along files that have blobs.
    pack_small_files(state, operation.store(), staging_dir).await?;
    let conflicts_renamed =
        complete_pulled_database(fetched, operation.store(), &sqlcipher_key, staging_dir).await?;
    Ok((conflicts_renamed, operation.close_store()))
}

/// Replaces the list of files on this device with the one from the cloud, and adds the files that only
/// this device has. Blobs are downloaded later, when a file is opened. Call this after `sync_to_cloud`
/// returns a `Conflict` error, so that the next sync works again.
///
/// Progress is streamed via `progress` channel.
#[tauri::command]
pub async fn pull_and_reconcile(
    progress: Channel<SyncProgressUpdate>,
    state: State<'_, AppState>,
) -> Result<ReconcileResult, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    // This replaces the database, so what others write to it meanwhile would be lost.
    let _sync_guard = lock_out_sync(&state)?;

    let vault_id = state
        .session_manager
        .active_vault_id()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let (vault_id, vault_db_path, header_path) = resolve_vault_by_id(&vault_id)?;

    let staging_dir = vault_staging_dir(&vault_id);
    let probe_path = pulled_database_path(&staging_dir);

    let vault_header = read_current_header(&header_path).await?;
    let sqlcipher_key = extract_sqlcipher_key(&state.session_manager).await?;
    let manifest_key = extract_manifest_key(&state.session_manager).await?;
    let cloud_transport = connected_storage(&state).await?;
    let stored_copy = {
        let operation = state.session_manager.begin_vault_operation(&vault_id);
        let db_store = operation.await?.into_store();
        // Nothing is written here, but with other keys in the cloud nothing can be read either.
        check_folder_before_writing(
            &*cloud_transport,
            &staging_dir,
            &vault_header,
            &db_store,
            &manifest_key,
            &sqlcipher_key,
        )
        .await?
    };

    let manifest_key_bytes = Zeroizing::new(manifest_key.with_exposed(|bytes| *bytes));

    let _ = progress.send(SyncProgressUpdate {
        percent: 0,
        current_file: Some("Downloading cloud manifest".to_owned()),
        files_processed: 0,
        files_total: 1,
    });

    // One from a pull that was stopped halfway.
    remove_pulled_database(&staging_dir).await?;
    let crypto_vault_id = uuid::Uuid::parse_str(&vault_id)
        .map_err(|_| IpcError::InternalError("An error occurred".into()))
        .map(VaultId::from_uuid)?;

    let fetched = download_manifest_to_pull(
        &stored_copy,
        &*cloud_transport,
        &staging_dir,
        &manifest_key_bytes,
        &crypto_vault_id,
        &vault_header.argon2_salt,
        &probe_path,
        &sqlcipher_key,
    )
    .await
    .map_err(|e| IpcError::CloudError(format!("manifest download: {e}")))?;

    let _ = progress.send(SyncProgressUpdate {
        percent: 25,
        current_file: Some("Replacing local manifest".to_owned()),
        files_processed: 0,
        files_total: 1,
    });

    // Before the replacement, so that a failure leaves the vault as it was.
    let completed = complete_pull(&state, &vault_id, &fetched, &staging_dir).await;
    if completed.is_err() {
        discard_pulled_database(&staging_dir).await;
    }
    let (conflicts_renamed, replacement_guard) = completed?;
    let sqlcipher_key_bytes = Zeroizing::new(sqlcipher_key.with_exposed(|bytes| *bytes));

    // Replace the local vault DB with the downloaded cloud manifest so that
    // device2 adopts the authoritative cloud state (including its root node
    // UUID and complete file hierarchy) rather than attempting a partial merge
    // that fails when devices have divergent root UUIDs.
    // Drop the existing store — signals WAL checkpoint intent; outstanding Arc
    // clones release naturally as handlers complete their in-flight ops.
    state
        .session_manager
        .replace_metadata_store(None)
        .await
        .map_err(IpcError::from)?;

    // A lock waits for the guard, but not until a virus scanner has closed the file.
    let lock_is_waiting = || state.session_manager.begin_operation().is_err();
    if let Err(error) = replace_database(&vault_db_path, &staging_dir, lock_is_waiting).await {
        match reopen_after_failed_replacement(&vault_db_path, &sqlcipher_key_bytes, &staging_dir)
            .await
        {
            Ok(recovered) => {
                let _ = state
                    .session_manager
                    .replace_metadata_store(Some(Arc::new(recovered)))
                    .await;
            }
            Err(open_error) => {
                tracing::error!(?open_error, "the vault's database can't be opened any more");
            }
        }
        return Err(IpcError::InternalError(format!(
            "replace vault DB: {error}"
        )));
    }

    let new_db = Arc::new(
        SqlCipherMetadataStore::open(&vault_db_path, &sqlcipher_key_bytes)
            .await
            .map_err(IpcError::from)?,
    );
    state
        .session_manager
        .replace_metadata_store(Some(new_db.clone()))
        .await
        .map_err(IpcError::from)?;
    drop(replacement_guard);

    // Read cloud_counter from the newly opened DB (it matches the manifest backup counter).
    // The queue of deletions waits for the next push. Until the cloud has a list with those deletions,
    // another device can add the files again.
    let cloud_counter = new_db
        .get_meta("snapshot_counter")
        .await
        .map_err(IpcError::from)?
        .ok_or_else(|| IpcError::InternalError("snapshot_counter missing from manifest".into()))?
        .parse::<u64>()
        .map_err(|_| IpcError::InternalError("snapshot_counter is not a valid integer".into()))?;

    let _ = progress.send(SyncProgressUpdate {
        percent: 100,
        current_file: None,
        files_processed: 0,
        files_total: 0,
    });

    // Best-effort: revoke shares that have passed their expiry deadline.
    crate::ui::sharing_commands::sweep_expired_shares(&state).await;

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

/// Copies the whole vault from the current primary to the folder that it moves to. That
/// folder can then recover the vault on its own.
///
/// Returns the blobs that were downloaded to local staging for this.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn copy_vault_to_new_primary(
    primary_transport: &dyn CloudTransport,
    new_transport: &dyn CloudTransport,
    metadata_store: &SqlCipherMetadataStore,
    all_blob_names: &[String],
    db_path: &std::path::Path,
    sqlcipher_key: &SqlcipherKey,
    manifest_key: &ManifestKey,
    vault_id: &VaultId,
    vault_header: &VaultHeader,
    staging_dir: &std::path::Path,
    progress: &Channel<MigrationProgress>,
) -> Result<Vec<String>, IpcError> {
    // First, so that a refused move has not downloaded or changed anything.
    let folder_contents =
        check_backup_before_writing(new_transport, staging_dir, vault_header, metadata_store)
            .await?;

    let blobs_total = all_blob_names.len() as u32;

    // Phase 1 — download blobs that are not yet in local staging.
    let _ = progress.send(MigrationProgress {
        percent: 0,
        blobs_transferred: 0,
        blobs_total,
        current_phase: "Downloading blobs from primary".to_owned(),
    });

    let mut downloaded: Vec<String> = Vec::new();
    for (index, blob_name) in all_blob_names.iter().enumerate() {
        let local_path = staging_dir.join(format!("{blob_name}.blob"));
        if !tokio::fs::try_exists(&local_path).await.unwrap_or(false) {
            let remote_path = blob_remote_path(blob_name);
            if let Err(e) = primary_transport
                .download_blob(&remote_path, &local_path)
                .await
            {
                for name in &downloaded {
                    let _ = tokio::fs::remove_file(staging_dir.join(format!("{name}.blob"))).await;
                }
                return Err(IpcError::CloudError(format!("download {blob_name}: {e}")));
            }
            downloaded.push(blob_name.clone());
        }
        let _ = progress.send(MigrationProgress {
            percent: (index as u32 * 50 / blobs_total.max(1)) as u8,
            blobs_transferred: index as u32,
            blobs_total,
            current_phase: format!("Preparing {blob_name}"),
        });
    }

    // Phase 2 — upload all blobs to the new destination.
    for (blobs_transferred, blob_name) in (0u32..).zip(all_blob_names) {
        let local_path = staging_dir.join(format!("{blob_name}.blob"));
        let remote_path = blob_remote_path(blob_name);

        let _ = progress.send(MigrationProgress {
            percent: 50 + (blobs_transferred * 50 / blobs_total.max(1)) as u8,
            blobs_transferred,
            blobs_total,
            current_phase: format!("Uploading {blob_name}"),
        });

        new_transport
            .upload_blob(&local_path, &remote_path)
            .await
            .map_err(|e| IpcError::CloudError(format!("upload {blob_name}: {e}")))?;
    }

    // Upload manifest backup and vault header so the new destination is independently recoverable.
    VaultToSend {
        vault_db_path: db_path,
        sqlcipher_key,
        manifest_key,
        vault_id,
        vault_header,
        staging_dir,
    }
    .send_to_new_folder(new_transport, folder_contents, metadata_store)
    .await
    .map_err(|error| match error {
        SyncError::PushManifestBackupFailed { source } => {
            IpcError::CloudError(format!("manifest backup: {source}"))
        }
        SyncError::VaultHeaderUploadFailed { source } => {
            IpcError::CloudError(format!("vault header: {source}"))
        }
        error => error.into(),
    })?;

    Ok(downloaded)
}

/// Re-download every vault blob from the current primary destination into
/// local staging (if not already present), upload all of them to the new
/// destination, then atomically promote the new destination to primary and
/// swap the live transport.
///
/// Progress is streamed via `progress` channel (first half = download phase,
/// second half = upload phase).
#[tauri::command]
pub async fn migrate_vault(
    new_destination_id: String,
    progress: Channel<MigrationProgress>,
    state: State<'_, AppState>,
) -> Result<(), IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    if new_destination_id.is_empty() {
        return Err(IpcError::InvalidInput(
            "Destination ID must not be empty".into(),
        ));
    }

    let vault_id = state
        .session_manager
        .active_vault_id()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let (vault_id, db_path, header_path) = resolve_vault_by_id(&vault_id)?;

    let staging_dir = vault_staging_dir(&vault_id);
    let config_path = staging_dir.join(".rclone-migrate.conf");

    let sqlcipher_key = extract_sqlcipher_key(&state.session_manager).await?;
    let manifest_key = extract_manifest_key(&state.session_manager).await?;
    let crypto_vault_id = uuid::Uuid::parse_str(&vault_id)
        .map_err(|_| IpcError::InternalError("An error occurred".into()))
        .map(VaultId::from_uuid)?;

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    let all_sessions = list_destination_sessions(db)
        .await
        .map_err(IpcError::from)?;
    let dest = all_sessions
        .into_iter()
        .find(|d| d.destination_id == new_destination_id)
        .ok_or_else(|| {
            IpcError::NotFound(format!("destination '{new_destination_id}' not found"))
        })?;

    let chunks = db.list_sync_chunks().await.map_err(IpcError::from)?;
    let all_blob_names: Vec<String> = chunks.iter().map(|c| c.blob_name.clone()).collect();
    let blobs_total = all_blob_names.len() as u32;

    let vault_header = read_current_header(&header_path).await?;

    let primary_transport = state.cloud_transport.read().await.clone();
    let app_handle = state
        .app_handle
        .get()
        .ok_or_else(|| IpcError::InternalError("App handle not initialised".into()))?;
    let binary_path = rclone_binary_path(Some(app_handle));
    let new_transport = build_destination_transport(binary_path, &config_path, &dest).await?;

    let copied = copy_vault_to_new_primary(
        &*primary_transport,
        &new_transport,
        db,
        &all_blob_names,
        &db_path,
        &sqlcipher_key,
        &manifest_key,
        &crypto_vault_id,
        &vault_header,
        &staging_dir,
        &progress,
    )
    .await;
    // The file holds the login for the new destination, so remove it before handling an error.
    let _ = destroy_session_rclone_conf(&config_path).await;
    let downloaded_for_migration = copied?;

    // Atomically promote new destination in DB — commit point.
    set_primary_destination(db, &new_destination_id)
        .await
        .map_err(IpcError::from)?;
    // If the new connection fails, no sync may go to the old storage any more.
    state.reset_cloud_transport().await;

    // Rebuild the session-lived rclone.conf and swap the persistent transport.
    let Some(conf_path) = state.session_manager.rclone_conf_path().await else {
        tracing::warn!("migrate_vault: no session rclone conf path; skipping transport rebuild");
        return Ok(());
    };
    if let Err(e) = build_session_rclone_conf(db, &conf_path).await {
        tracing::warn!(
            ?e,
            "migrate_vault: failed to rebuild rclone.conf after swap"
        );
    } else if let Ok(Some(primary)) = get_primary_destination(db).await {
        let public = DestinationSessionPublic::from(&primary);
        let endpoint = CloudEndpoint {
            provider: String::new(),
            bucket: primary.bucket.clone(),
            region: String::new(),
            endpoint: String::new(),
            path_prefix: primary.path_prefix.clone(),
        };
        let binary = rclone_binary_path(Some(app_handle));
        match RcloneTransport::new(binary, conf_path, &endpoint, &public, SyncConfig::default()) {
            Ok(t) => state.swap_cloud_transport(Arc::new(t)).await,
            Err(e) => tracing::warn!(?e, "migrate_vault: failed to build new RcloneTransport"),
        }
    }

    // Clean up blobs that were downloaded solely for migration.
    for blob_name in &downloaded_for_migration {
        let local_path = staging_dir.join(format!("{blob_name}.blob"));
        let _ = tokio::fs::remove_file(&local_path).await;
    }

    let _ = progress.send(MigrationProgress {
        percent: 100,
        blobs_transferred: blobs_total,
        blobs_total,
        current_phase: "Migration complete".to_owned(),
    });

    Ok(())
}

/// Copies the vault to one or all backup destinations.
///
/// If `destination_id` is `None`, syncs to all configured backup destinations.
/// Progress is streamed via `progress` channel.
#[tauri::command]
pub async fn sync_backup(
    destination_id: Option<String>,
    progress: Channel<SyncProgressUpdate>,
    state: State<'_, AppState>,
) -> Result<SyncResult, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    let _sync_guard = state
        .sync_mutex
        .try_lock()
        .map_err(|_| IpcError::InternalError("Sync already in progress".into()))?;

    let vault_id = state
        .session_manager
        .active_vault_id()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;

    let (_, db_path, header_path) = resolve_vault_by_id(&vault_id)?;

    let staging_dir = vault_staging_dir(&vault_id);

    // Parse header once before the destination loop so sensitive fields can be stripped.
    let vault_header = read_current_header(&header_path).await?;

    let sqlcipher_key = extract_sqlcipher_key(&state.session_manager).await?;
    let manifest_key = extract_manifest_key(&state.session_manager).await?;
    let crypto_vault_id = uuid::Uuid::parse_str(&vault_id)
        .map_err(|_| IpcError::InternalError("An error occurred".into()))
        .map(VaultId::from_uuid)?;

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    pack_small_files(&state, db, &staging_dir).await?;

    // Collect backup destinations, optionally filtered by ID.
    let all_sessions = list_destination_sessions(db)
        .await
        .map_err(IpcError::from)?;
    let current_device_id = get_or_create_device_id().await.map_err(IpcError::from)?;

    let backup_dests: Vec<DestinationSession> = all_sessions
        .into_iter()
        .filter(|d| !d.is_primary)
        .filter(|d| {
            destination_id
                .as_ref()
                .is_none_or(|id| &d.destination_id == id)
        })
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

    // All blob names currently referenced in the DB — used by mirror deletion and
    // failure-record cleanup.
    let chunks = db.list_sync_chunks().await.map_err(IpcError::from)?;
    let all_blob_names: std::collections::HashSet<String> =
        chunks.iter().map(|c| c.blob_name.clone()).collect();

    // Per-invocation temp directory — unique UUID prevents races with any concurrent call
    // that somehow bypasses the sync_mutex (belt-and-suspenders), and also lets downloaded
    // blobs be reused across multiple mirror destinations without re-downloading from primary.
    let mirror_temp_dir = staging_dir
        .join("mirror-temp")
        .join(uuid::Uuid::new_v4().to_string());

    let binary_path = rclone_binary_path(state.app_handle.get());
    let primary_transport = state.cloud_transport.read().await.clone();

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
        let config_path = staging_dir.join(format!(".rclone-backup-{}.conf", dest.destination_id));
        let connected = build_destination_transport(binary_path.clone(), &config_path, dest).await;
        let transport = match connected {
            Ok(transport) => transport,
            Err(error) => {
                tracing::warn!(destination_id = %dest.destination_id, error = %error, "can't connect a backup");
                let _ = destroy_session_rclone_conf(&config_path).await;
                // Without this, the backup would be shown as in sync.
                db.record_backup_failure(VAULT_HEADER_BLOB_NAME, &dest.destination_id)
                    .await?;
                first_error.get_or_insert(match error {
                    // Only the folder or the login can give this one. The others are about this computer.
                    IpcError::CloudError(_) => IpcError::InvalidInput(format!(
                        "The backup \"{}\" can't be used any more, because of its folder or its \
                         login. Delete it on the Destinations page, and add it again.",
                        dest.label
                    )),
                    error => error,
                });
                continue;
            }
        };

        let mirror_mode = dest.backup_mode == Some(BackupSyncMode::Mirror);
        let result = sync_to_destination(
            &dest.destination_id,
            &all_blob_names,
            &transport,
            &*primary_transport,
            db,
            &db_path,
            &sqlcipher_key,
            &manifest_key,
            &crypto_vault_id,
            &vault_header,
            &staging_dir,
            &mirror_temp_dir,
            mirror_mode,
            &report_progress,
        )
        .await;
        let _ = destroy_session_rclone_conf(&config_path).await;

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
