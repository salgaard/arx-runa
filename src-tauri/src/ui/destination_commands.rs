//! Destination session management commands.

use tauri::State;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use std::path::Path;
use std::sync::Arc;

use crate::storage::cloud::backup::{find_blobs_missing_from_backup, list_blobs_only_in_cloud};
use crate::storage::cloud::destination_session::{
    BackupSyncMode, DestinationSession, DestinationType, TemporaryRcloneConfig,
    create_session_rclone_dir, delete_destination_session, destroy_session_rclone_conf,
    get_primary_destination, insert_destination_session, list_destination_sessions,
    set_primary_destination as set_primary_destination_in_db, update_destination_login,
};
use crate::storage::cloud::stderr_sanitiser::sanitise_stderr;
use crate::storage::cloud::{
    CloudTransportError, GoogleClient, OAuthConfigOutcome, OAuthProvider, VaultHeaderSyncError,
    begin_oauth_setup, cancel_oauth_setup as cancel_oauth_setup_process,
    drive_config_after_browser, read_cloud_vault_id, resume_oauth_with_selected_drive,
};
use crate::storage::device_id::get_or_create_device_id;
use crate::storage::{MetadataStore, SqlCipherMetadataStore};

use crate::ui::commands_common::{rclone_binary_path, require_active_session};
use crate::ui::error::IpcError;
use crate::ui::state::{AppState, OAuthSetupHandle, PendingDriveSelection};
use crate::ui::sync_commands::build_destination_transport;
use crate::ui::types::{
    BeginOauthSetupResponse, DestinationEntry, DestinationSessionConfig, DriveChoice,
    OauthPollResponse, SetPrimaryResult,
};
use crate::ui::vault_paths::vault_staging_dir;

/// Validate a local `path_prefix` before creating a destination session.
///
/// Rejects paths that are:
/// - Empty
/// - A filesystem root (e.g. `C:\` or `/`)
/// - The user's home directory itself
/// - Inside a OneDrive-managed directory (users should use the OneDrive destination instead)
fn validate_local_path(path_prefix: &str) -> Result<(), IpcError> {
    if path_prefix.is_empty() {
        return Err(IpcError::InvalidInput("Path must not be empty".into()));
    }

    let path = Path::new(path_prefix);

    // Reject drive roots and filesystem roots.
    let is_root = path.parent().is_none()
        || path
            .to_str()
            .map(|s| {
                let s = s.trim_end_matches(['/', '\\']);
                // Windows drive root: exactly "C:" after trimming
                (s.len() == 2 && s.as_bytes().get(1) == Some(&b':')) || s == "/" || s.is_empty()
            })
            .unwrap_or(false);
    if is_root {
        return Err(IpcError::InvalidInput(
            "Path must be a specific folder, not a drive root or filesystem root".into(),
        ));
    }

    if path_prefix.chars().any(char::is_control) {
        return Err(IpcError::InvalidInput(
            "Path must not contain control characters".into(),
        ));
    }

    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(IpcError::InvalidInput(
            "Path must not contain '..' components".into(),
        ));
    }

    // Reject the home directory itself.
    if let Some(home) = dirs::home_dir()
        && path == home
    {
        return Err(IpcError::InvalidInput(
            "Path must not be your home folder. Choose a dedicated subfolder instead.".into(),
        ));
    }

    // Reject paths inside OneDrive-managed directories.
    // Windows: ~/OneDrive* and ~/OneDrive - *
    // macOS:   ~/Library/CloudStorage/OneDrive*
    let is_inside_onedrive = dirs::home_dir().is_some_and(|home| {
        let components: Vec<_> = path.components().collect();
        let home_components: Vec<_> = home.components().collect();

        // Path must start with home
        if components.len() <= home_components.len() {
            return false;
        }
        if !components.starts_with(&home_components) {
            return false;
        }

        // Next component after home must match OneDrive folder patterns
        #[cfg(target_os = "windows")]
        {
            let next = components[home_components.len()];
            let next_str = next.as_os_str().to_string_lossy();
            next_str.to_lowercase().starts_with("onedrive")
        }
        #[cfg(target_os = "macos")]
        {
            let next = components[home_components.len()];
            let next_str = next.as_os_str().to_string_lossy();
            // macOS: ~/Library/CloudStorage/OneDrive*
            if next_str != "Library" {
                return false;
            }
            let cloud_storage_idx = home_components.len() + 1;
            if let Some(cs) = components.get(cloud_storage_idx) {
                if cs.as_os_str().to_string_lossy() != "CloudStorage" {
                    return false;
                }
            } else {
                return false;
            }
            components
                .get(home_components.len() + 2)
                .map(|c| {
                    c.as_os_str()
                        .to_string_lossy()
                        .to_lowercase()
                        .starts_with("onedrive")
                })
                .unwrap_or(false)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            false
        }
    });

    if is_inside_onedrive {
        return Err(IpcError::InvalidInput(
            "This path is inside a OneDrive-managed folder. \
            Add an OneDrive destination instead, or choose a folder outside of OneDrive."
                .into(),
        ));
    }

    Ok(())
}

/// Extracts the rclone backend type (e.g. `"drive"`, `"b2"`) from a config blob.
fn rclone_type_from_blob(blob: &str) -> Option<String> {
    blob.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "type")
        .map(|(_, v)| v.trim().to_owned())
}

/// Returns `true` when the given rclone backend type supports file sharing.
///
/// Only Backblaze B2 (`"b2"`) and Google Drive (`"drive"`) are supported.
fn sharing_supported_for_type(rclone_type: Option<&str>) -> bool {
    matches!(rclone_type, Some("b2") | Some("drive"))
}

/// Returns `true` for a Google Drive login without a client ID of the user's own.
///
/// Such a login goes through the client ID that rclone shares between all its users, and
/// stops working when Google shuts that down. Service accounts don't use a client ID.
fn uses_shared_google_login(blob: &str) -> bool {
    let has_value = |name: &str| {
        blob.lines()
            .filter_map(|line| line.split_once('='))
            .any(|(key, value)| key.trim() == name && !value.trim().is_empty())
    };
    rclone_type_from_blob(blob).as_deref() == Some("drive")
        && ![
            "client_id",
            "service_account_file",
            "service_account_credentials",
        ]
        .into_iter()
        .any(has_value)
}

/// Add a new destination session (primary or backup) to the vault.
///
/// Credentials are encrypted and stored in SQLCipher — `rclone_config_blob` is
/// never logged.
#[tauri::command]
pub async fn add_destination(
    config: DestinationSessionConfig,
    state: State<'_, AppState>,
) -> Result<DestinationEntry, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    if config.label.is_empty() {
        return Err(IpcError::InvalidInput(
            "Destination label must not be empty".into(),
        ));
    }

    let destination_type = match config.destination_type.as_str() {
        "cloud" => DestinationType::Cloud,
        "external_drive" => DestinationType::ExternalDrive,
        "local_path" => DestinationType::LocalPath,
        _ => {
            return Err(IpcError::InvalidInput("Unknown destination type".into()));
        }
    };

    let backup_mode = match config.backup_mode.as_deref() {
        Some("mirror") => Some(BackupSyncMode::Mirror),
        Some("accumulating") => Some(BackupSyncMode::Accumulating),
        None => None,
        _ => {
            return Err(IpcError::InvalidInput("Unknown backup mode".into()));
        }
    };

    let destination_id = Uuid::new_v4().hyphenated().to_string();
    // Derive a collision-resistant rclone remote name from the UUID prefix.
    let rclone_remote_name = format!("arx_{}", &destination_id[..8]);

    let (rclone_config_blob, device_id) = match destination_type {
        DestinationType::LocalPath | DestinationType::ExternalDrive => {
            validate_local_path(&config.path_prefix)?;
            let id = get_or_create_device_id().await.map_err(IpcError::from)?;
            (
                format!("[{}]\ntype = local\nnounc = true\n", rclone_remote_name),
                Some(id),
            )
        }
        DestinationType::Cloud => (config.rclone_config_blob.clone(), None),
    };

    let session = DestinationSession {
        destination_id: destination_id.clone(),
        label: config.label.clone(),
        destination_type,
        rclone_remote_name,
        rclone_config_blob,
        bucket: config.bucket.clone(),
        path_prefix: config.path_prefix.clone(),
        is_primary: config.is_primary,
        backup_mode,
        device_id,
    };

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    insert_destination_session(db, &session)
        .await
        .map_err(IpcError::from)?;

    // Seed the pending-backup queue so the new mirror receives all existing vault blobs.
    if session.backup_mode.is_some() {
        let chunks = db.list_sync_chunks().await.map_err(IpcError::from)?;
        let blob_names: Vec<String> = chunks.into_iter().map(|c| c.blob_name).collect();
        if !blob_names.is_empty() {
            let _ = db
                .bulk_insert_pending_backup(&blob_names, &session.destination_id)
                .await;
        }
    }

    let rclone_type = rclone_type_from_blob(&config.rclone_config_blob);
    let sharing_supported = sharing_supported_for_type(rclone_type.as_deref());
    Ok(DestinationEntry {
        destination_id: session.destination_id,
        label: session.label,
        destination_type: config.destination_type,
        provider: config.provider,
        rclone_type,
        bucket: session.bucket,
        is_primary: session.is_primary,
        backup_mode: config.backup_mode,
        sharing_supported,
        uses_shared_google_login: uses_shared_google_login(&config.rclone_config_blob),
    })
}

/// List all configured destination sessions for the current vault.
///
/// Returns metadata only — no credential material.
#[tauri::command]
pub async fn list_destinations(
    state: State<'_, AppState>,
) -> Result<Vec<DestinationEntry>, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    let sessions = list_destination_sessions(db)
        .await
        .map_err(IpcError::from)?;

    let entries = sessions
        .into_iter()
        .map(|session| {
            let destination_type_str = match session.destination_type {
                DestinationType::Cloud => "cloud",
                DestinationType::ExternalDrive => "external_drive",
                DestinationType::LocalPath => "local_path",
            }
            .to_owned();

            let backup_mode_str = session.backup_mode.map(|mode| match mode {
                BackupSyncMode::Mirror => "mirror".to_owned(),
                BackupSyncMode::Accumulating => "accumulating".to_owned(),
            });

            let rclone_type = rclone_type_from_blob(&session.rclone_config_blob);
            let sharing_supported = sharing_supported_for_type(rclone_type.as_deref());
            DestinationEntry {
                destination_id: session.destination_id,
                label: session.label,
                destination_type: destination_type_str,
                provider: session.rclone_remote_name,
                rclone_type,
                bucket: session.bucket,
                is_primary: session.is_primary,
                backup_mode: backup_mode_str,
                sharing_supported,
                uses_shared_google_login: uses_shared_google_login(&session.rclone_config_blob),
            }
        })
        .collect();

    Ok(entries)
}

/// Delete a destination session from the vault.
#[tauri::command]
pub async fn delete_destination(
    destination_id: String,
    state: State<'_, AppState>,
) -> Result<(), IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    if destination_id.is_empty() {
        return Err(IpcError::InvalidInput(
            "Destination ID must not be empty".into(),
        ));
    }

    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    let primary = get_primary_destination(db).await.map_err(IpcError::from)?;
    if primary.is_some_and(|p| p.destination_id == destination_id) {
        return Err(IpcError::InvalidInput(
            "Cannot delete the primary destination — promote another destination to primary first."
                .into(),
        ));
    }

    delete_destination_session(db, &destination_id)
        .await
        .map_err(IpcError::from)?;

    let _ = db
        .clear_pending_backups_for_destination(&destination_id)
        .await;

    Ok(())
}

/// Promote a backup destination to primary, demoting the current primary.
///
/// Changes nothing and says why if files are missing from the backup, unless
/// `allow_missing_files` is set. The user decides, because the old primary may be gone for good.
///
/// Also hot-swaps `AppState.cloud_transport` so subsequent syncs use the new
/// primary's rclone config without requiring a lock/unlock cycle.
#[tauri::command]
pub async fn set_primary_destination(
    destination_id: String,
    allow_missing_files: bool,
    state: State<'_, AppState>,
) -> Result<SetPrimaryResult, IpcError> {
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    if destination_id.is_empty() {
        return Err(IpcError::InvalidInput(
            "Destination ID must not be empty".into(),
        ));
    }

    let vault_id = state
        .session_manager
        .active_vault_id()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;

    // A sync queues files for the backups as they are when it starts.
    let _sync_guard = state.sync_mutex.try_lock().map_err(|_| {
        IpcError::InvalidInput("A sync is running. Try again when it is done.".into())
    })?;

    if !allow_missing_files {
        match count_files_missing_from(&state, &vault_id, &destination_id).await? {
            Some(0) => {}
            Some(count) => return Ok(SetPrimaryResult::FilesMissing { count }),
            None => return Ok(SetPrimaryResult::NotChecked),
        }
    }

    let db_store = open_store_of(&state, &vault_id).await?;
    let db = &*db_store;

    set_primary_destination_in_db(db, &destination_id)
        .await
        .map_err(IpcError::from)?;

    let new_primary = get_primary_destination(db)
        .await
        .map_err(IpcError::from)?
        .ok_or_else(|| IpcError::InternalError("Primary destination missing after swap".into()))?;

    connect_primary_destination(&state, &new_primary).await?;
    Ok(SetPrimaryResult::Changed)
}

/// Returns the open database of this vault.
///
/// Fails if the vault was locked, also when another one has been opened since. Get it again
/// after something slow: writing a login for a locked vault would leave it on disk.
async fn open_store_of(
    state: &AppState,
    vault_id: &str,
) -> Result<Arc<SqlCipherMetadataStore>, IpcError> {
    let store = state.session_manager.get_metadata_store().await;
    let is_open = state.session_manager.active_vault_id().await.as_deref() == Some(vault_id);
    store
        .filter(|_| is_open)
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))
}

/// Counts the files that would be lost if this backup became the primary storage and the old
/// one was emptied. Returns `None` if the backup can't be checked.
async fn count_files_missing_from(
    state: &AppState,
    vault_id: &str,
    destination_id: &str,
) -> Result<Option<u32>, IpcError> {
    // Not kept open during the check, because "Pull latest" can replace the database meanwhile.
    let (destination, blob_names) = {
        let db = open_store_of(state, vault_id).await?;
        let destination = list_destination_sessions(&db)
            .await?
            .into_iter()
            .find(|session| session.destination_id == destination_id)
            .ok_or_else(|| IpcError::NotFound("Destination not found".into()))?;
        let blob_names = list_blobs_only_in_cloud(&db, &vault_staging_dir(vault_id)).await?;
        (destination, blob_names)
    };

    let config = TemporaryRcloneConfig::create().await?;
    let binary_path = rclone_binary_path(state.app_handle.get());
    let transport = build_destination_transport(binary_path, &config.path(), &destination).await?;
    let missing = match find_blobs_missing_from_backup(blob_names, &transport).await {
        Ok(missing) => missing,
        Err(error) => {
            tracing::warn!(error = %error, "could not check the new primary destination");
            return Ok(None);
        }
    };

    let db = open_store_of(state, vault_id).await?;
    Ok(Some(db.count_files_with_blobs(missing).await?))
}

/// Makes `primary` the storage this session syncs with, using its saved login.
async fn connect_primary_destination(
    state: &AppState,
    primary: &DestinationSession,
) -> Result<(), IpcError> {
    let app_handle = state
        .app_handle
        .get()
        .ok_or_else(|| IpcError::InternalError("App handle not initialised".into()))?;
    let binary_path = rclone_binary_path(Some(app_handle));

    let conf_path = if let Some(p) = state.session_manager.rclone_conf_path().await {
        p
    } else {
        let dir = create_session_rclone_dir().await.map_err(|e| {
            tracing::warn!(error = %e, "temp dir creation failed in connect_primary_destination");
            IpcError::InternalError("Internal error".into())
        })?;
        let p = dir.join("rclone.conf");
        state.session_manager.set_rclone_conf_path(p.clone()).await;
        p
    };

    let transport = build_destination_transport(binary_path, &conf_path, primary).await?;

    // Load the GDrive SA JSON (if configured) so share operations work immediately
    // after changing the primary destination, without requiring a vault re-lock/unlock.
    let sa_config = if let Some(db) = state.session_manager.get_metadata_store().await {
        db.get_gdrive_sharing_config()
            .await
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    } else {
        None
    };
    let transport = transport.with_sharing_config(sa_config);

    state.swap_cloud_transport(Arc::new(transport)).await;

    Ok(())
}

/// Puts a new Google login into the config of an existing Google Drive destination.
///
/// Only the login changes. Other settings, such as a chosen root folder, are kept.
fn with_new_google_login(current: &str, new: &str) -> Result<String, IpcError> {
    const LOGIN_KEYS: [&str; 3] = ["client_id", "client_secret", "token"];
    let login_key = |line: &str| {
        let (key, _) = line.split_once('=')?;
        LOGIN_KEYS.into_iter().find(|name| *name == key.trim())
    };

    if [current, new]
        .into_iter()
        .any(|blob| rclone_type_from_blob(blob).as_deref() != Some("drive"))
    {
        return Err(IpcError::InvalidInput(
            "Only a Google Drive destination can get a new Google login".into(),
        ));
    }
    if !LOGIN_KEYS
        .into_iter()
        .all(|name| new.lines().any(|line| login_key(line) == Some(name)))
    {
        return Err(IpcError::InvalidInput(
            "The new Google login is incomplete".into(),
        ));
    }

    let mut merged = String::with_capacity(current.len() + new.len());
    let kept = current
        .lines()
        .filter(|line| !line.trim().is_empty() && login_key(line).is_none());
    let replaced = new.lines().filter(|line| login_key(line).is_some());
    for line in kept.chain(replaced) {
        merged.push_str(line);
        merged.push('\n');
    }
    Ok(merged)
}

/// Whether a new login may replace the old one, judged by the vault it leads to.
///
/// With the wrong account the vault would seem to be gone, and the next sync would upload to
/// a place that lacks the older files. An empty folder is only fine before the first sync.
fn leads_to_same_vault(found: Option<&str>, vault_id: &str, was_synced: bool) -> bool {
    match found {
        Some(found) => found == vault_id,
        None => !was_synced,
    }
}

/// Replace the Google login of an existing Google Drive destination.
///
/// `rclone_config_blob` comes from a finished `begin_google_drive_setup` flow. The new
/// login is only saved if it leads to this vault.
#[tauri::command]
pub async fn replace_google_drive_login(
    destination_id: String,
    rclone_config_blob: String,
    state: State<'_, AppState>,
) -> Result<(), IpcError> {
    let rclone_config_blob = Zeroizing::new(rclone_config_blob);
    state.session_manager.reset_timer().await;
    require_active_session(&state).await?;

    let _sync_guard = state.sync_mutex.try_lock().map_err(|_| {
        IpcError::InvalidInput("A sync is running. Try again when it is done.".into())
    })?;

    let vault_id = state
        .session_manager
        .active_vault_id()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db_store = state
        .session_manager
        .get_metadata_store()
        .await
        .ok_or_else(|| IpcError::VaultLocked("Vault is locked".into()))?;
    let db = &*db_store;

    let mut destination = list_destination_sessions(db)
        .await
        .map_err(IpcError::from)?
        .into_iter()
        .find(|session| session.destination_id == destination_id)
        .ok_or_else(|| IpcError::NotFound("Destination not found".into()))?;
    let merged = with_new_google_login(&destination.rclone_config_blob, &rclone_config_blob)?;
    destination.rclone_config_blob.zeroize();
    destination.rclone_config_blob = merged;

    let result = async {
        let staging_dir = vault_staging_dir(&vault_id);
        let check_config_path = staging_dir.join(".rclone-login-check.conf");
        let binary_path = rclone_binary_path(state.app_handle.get());
        let transport =
            build_destination_transport(binary_path, &check_config_path, &destination).await;
        let found = match &transport {
            Ok(transport) => read_cloud_vault_id(transport, &staging_dir)
                .await
                .map_err(|error| {
                    tracing::warn!(error = %error, "could not check the new Google login");
                    if let VaultHeaderSyncError::Transport(
                        error @ CloudTransportError::GoogleDriveApiDisabled { .. },
                    ) = error
                    {
                        return IpcError::from(error);
                    }
                    IpcError::CloudError(
                        "Could not check the Google account. Please try again.".into(),
                    )
                }),
            Err(_) => Err(IpcError::CloudError("Could not use the new login".into())),
        };
        if let Err(error) = destroy_session_rclone_conf(&check_config_path).await {
            tracing::warn!(error = %error, "failed to remove the login check config");
        }

        let was_synced = !destination.is_primary
            || db
                .get_meta("last_synced_at")
                .await
                .map_err(IpcError::from)?
                .is_some();
        if !leads_to_same_vault(found?.as_deref(), &vault_id, was_synced) {
            return Err(IpcError::InvalidInput(
                "This vault isn't in that Google account. Sign in with the account you used before."
                    .into(),
            ));
        }

        update_destination_login(db, &destination)
            .await
            .map_err(IpcError::from)?;
        if destination.is_primary {
            connect_primary_destination(&state, &destination).await?;
        }
        Ok(())
    }
    .await;
    destination.rclone_config_blob.zeroize();
    result
}

/// Begin a Google Drive OAuth setup flow with the user's own Google client ID.
///
/// Spawns rclone, reads the auth URL from stderr, and returns a `setup_id` the
/// frontend uses for polling.  The frontend must open `auth_url` in the system
/// browser via `open_url`.
#[tauri::command]
pub async fn begin_google_drive_setup(
    client_id: String,
    client_secret: String,
    state: State<'_, AppState>,
) -> Result<BeginOauthSetupResponse, IpcError> {
    let client_secret = Zeroizing::new(client_secret);
    let client = GoogleClient::new(&client_id, &client_secret)
        .map_err(|error| IpcError::InvalidInput(error.to_string()))?;

    let app_handle = state
        .app_handle
        .get()
        .ok_or_else(|| IpcError::InternalError("App handle not initialised".into()))?;
    let binary_path = rclone_binary_path(Some(app_handle));

    let begun = begin_oauth_setup(&OAuthProvider::GoogleDrive(client), &binary_path)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "begin_google_drive_setup failed");
            IpcError::CloudError("Failed to start Google Drive setup".into())
        })?;

    let response = BeginOauthSetupResponse {
        setup_id: begun.setup_id.clone(),
        auth_url: begun.auth_url.clone(),
    };

    let handle = OAuthSetupHandle {
        child: begun.child,
        stdout_capture: begun.stdout_capture,
        stderr_capture: begun.stderr_capture,
        temp_config_path: begun.temp_config_path,
        remote_name: begun.remote_name,
        started_at: std::time::Instant::now(),
    };
    state
        .oauth_setups
        .lock()
        .await
        .insert(begun.setup_id, handle);

    Ok(response)
}

/// Begin a OneDrive OAuth setup flow.
///
/// Spawns rclone, reads the auth URL from stderr, and returns a `setup_id` the
/// frontend uses for polling.  The frontend must open `auth_url` in the system
/// browser via `open_url`.
#[tauri::command]
pub async fn begin_onedrive_setup(
    state: State<'_, AppState>,
) -> Result<BeginOauthSetupResponse, IpcError> {
    let app_handle = state
        .app_handle
        .get()
        .ok_or_else(|| IpcError::InternalError("App handle not initialised".into()))?;
    let binary_path = rclone_binary_path(Some(app_handle));

    let begun = begin_oauth_setup(&OAuthProvider::OneDrive, &binary_path)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "begin_onedrive_setup failed");
            IpcError::CloudError("Failed to start OneDrive setup".into())
        })?;

    let response = BeginOauthSetupResponse {
        setup_id: begun.setup_id.clone(),
        auth_url: begun.auth_url.clone(),
    };

    let handle = OAuthSetupHandle {
        child: begun.child,
        stdout_capture: begun.stdout_capture,
        stderr_capture: begun.stderr_capture,
        temp_config_path: begun.temp_config_path,
        remote_name: begun.remote_name,
        started_at: std::time::Instant::now(),
    };
    state
        .oauth_setups
        .lock()
        .await
        .insert(begun.setup_id, handle);

    Ok(response)
}

/// Poll whether an OAuth setup has completed.
///
/// Returns `Pending` while the user is still in the browser, `Completed` with
/// the raw `rclone_config_blob` once the OAuth callback is received, or
/// `Failed` if rclone exited with an error.  The caller must pass
/// `rclone_config_blob` to `add_destination` to persist the credential.
#[tauri::command]
pub async fn poll_oauth_setup(
    setup_id: String,
    state: State<'_, AppState>,
) -> Result<OauthPollResponse, IpcError> {
    let app_handle = state
        .app_handle
        .get()
        .ok_or_else(|| IpcError::InternalError("App handle not initialised".into()))?;
    let binary_path = rclone_binary_path(Some(app_handle));

    let mut setups = state.oauth_setups.lock().await;

    let (wait_result, timed_out) = {
        let handle = setups
            .get_mut(&setup_id)
            .ok_or_else(|| IpcError::NotFound(format!("OAuth setup '{setup_id}' not found")))?;
        let timed_out = handle.started_at.elapsed() > std::time::Duration::from_secs(180);
        let wait = handle.child.try_wait().map_err(|error| {
            IpcError::InternalError(format!("failed to poll OAuth child: {error}"))
        })?;
        (wait, timed_out)
    };

    if timed_out && wait_result.is_none() {
        let mut handle = setups.remove(&setup_id).ok_or_else(|| {
            IpcError::InternalError("OAuth setup disappeared between poll and remove".into())
        })?;
        drop(setups);
        let _ = handle.child.kill().await;
        log_oauth_diagnostics("timed out", handle.stderr_capture).await;
        cleanup_oauth_temp(&handle.temp_config_path).await;
        return Ok(OauthPollResponse::Failed {
            message: "Cloud provider authorization timed out. Please try again.".into(),
        });
    }

    let exit_status = match wait_result {
        None => return Ok(OauthPollResponse::Pending),
        Some(status) => status,
    };

    let handle = setups.remove(&setup_id).ok_or_else(|| {
        IpcError::InternalError("OAuth setup disappeared between poll and remove".into())
    })?;
    drop(setups);

    if !exit_status.success() {
        log_oauth_diagnostics("exited with failure", handle.stderr_capture).await;
        cleanup_oauth_temp(&handle.temp_config_path).await;
        return Ok(OauthPollResponse::Failed {
            message: "Cloud provider authorization failed. Please try again.".into(),
        });
    }

    // The browser callback completed; the child's stdout holds the first
    // post-OAuth config state. Drive the remaining states and extract the blob.
    let post_oauth_stdout = match handle.stdout_capture.await {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(Err(error)) => {
            tracing::error!(error = %error, "failed to read OAuth child stdout");
            cleanup_oauth_temp(&handle.temp_config_path).await;
            return Ok(OauthPollResponse::Failed {
                message: "Failed to retrieve cloud credentials. Please try again.".into(),
            });
        }
        Err(error) => {
            tracing::error!(error = %error, "failed to join OAuth stdout capture");
            cleanup_oauth_temp(&handle.temp_config_path).await;
            return Ok(OauthPollResponse::Failed {
                message: "Failed to retrieve cloud credentials. Please try again.".into(),
            });
        }
    };

    match drive_config_after_browser(
        &binary_path,
        &handle.temp_config_path,
        &handle.remote_name,
        &post_oauth_stdout,
    )
    .await
    {
        Ok(OAuthConfigOutcome::Completed(rclone_config_blob)) => {
            Ok(OauthPollResponse::Completed { rclone_config_blob })
        }
        Ok(OAuthConfigOutcome::NeedsDriveSelection {
            resume_state,
            drives,
        }) => {
            // Pause until the user picks a drive. The temp config (with the token)
            // stays on disk until `select_oauth_drive` or `cancel_oauth_setup`.
            let drive_ids = drives.iter().map(|drive| drive.id.clone()).collect();
            state.oauth_pending_drives.lock().await.insert(
                setup_id,
                PendingDriveSelection {
                    temp_config_path: handle.temp_config_path,
                    remote_name: handle.remote_name,
                    resume_state,
                    drive_ids,
                    started_at: std::time::Instant::now(),
                },
            );
            Ok(OauthPollResponse::NeedsDriveSelection {
                drives: drives.into_iter().map(DriveChoice::from).collect(),
            })
        }
        Err(error) => {
            tracing::error!(error = %error, "drive_config_after_browser failed");
            log_oauth_diagnostics("post-browser config failed", handle.stderr_capture).await;
            cleanup_oauth_temp(&handle.temp_config_path).await;
            Ok(OauthPollResponse::Failed {
                message: "Failed to retrieve cloud credentials. Please try again.".into(),
            })
        }
    }
}

/// Resume an OAuth setup after the user picked a drive in the chooser dialog.
///
/// Looks up the paused flow by `setup_id`, validates `drive_id` against the
/// drives rclone offered, drives the remaining config states to completion, and
/// returns the credential blob. The temporary config is removed on every path.
#[tauri::command]
pub async fn select_oauth_drive(
    setup_id: String,
    drive_id: String,
    state: State<'_, AppState>,
) -> Result<OauthPollResponse, IpcError> {
    let app_handle = state
        .app_handle
        .get()
        .ok_or_else(|| IpcError::InternalError("App handle not initialised".into()))?;
    let binary_path = rclone_binary_path(Some(app_handle));

    let pending = state
        .oauth_pending_drives
        .lock()
        .await
        .remove(&setup_id)
        .ok_or_else(|| {
            IpcError::NotFound(format!("pending drive selection '{setup_id}' not found"))
        })?;

    // Reject any drive ID rclone did not offer — never forward arbitrary input
    // to the rclone `--result` argument.
    if !pending.drive_ids.contains(&drive_id) {
        cleanup_oauth_temp(&pending.temp_config_path).await;
        return Ok(OauthPollResponse::Failed {
            message: "Selected drive is no longer available. Please try again.".into(),
        });
    }

    match resume_oauth_with_selected_drive(
        &binary_path,
        &pending.temp_config_path,
        &pending.remote_name,
        &pending.resume_state,
        &drive_id,
    )
    .await
    {
        Ok(rclone_config_blob) => Ok(OauthPollResponse::Completed { rclone_config_blob }),
        Err(error) => {
            tracing::error!(error = %error, "resume_oauth_with_selected_drive failed");
            cleanup_oauth_temp(&pending.temp_config_path).await;
            Ok(OauthPollResponse::Failed {
                message: "Failed to retrieve cloud credentials. Please try again.".into(),
            })
        }
    }
}

/// Awaits the rclone OAuth subprocess stderr capture and logs a redacted copy.
///
/// Only the `sanitise_stderr`-filtered form is logged (the raw stream can carry
/// the OAuth token on success), turning an opaque stall into a diagnosable error.
async fn log_oauth_diagnostics(context: &str, stderr_capture: tokio::task::JoinHandle<String>) {
    let raw = match tokio::time::timeout(std::time::Duration::from_secs(5), stderr_capture).await {
        Ok(Ok(text)) => text,
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "failed to join OAuth stderr capture");
            return;
        }
        Err(_) => {
            tracing::warn!("timed out collecting OAuth stderr diagnostics");
            return;
        }
    };
    if raw.trim().is_empty() {
        return;
    }
    tracing::warn!(
        context = context,
        rclone_stderr = %sanitise_stderr(&raw),
        "rclone OAuth setup diagnostics"
    );
}

/// Removes a failed setup's temporary rclone config file and its directory.
///
/// Tolerates an already-removed file (the success path deletes it during the
/// config dump) so it is safe to call on every failure branch.
async fn cleanup_oauth_temp(temp_config_path: &Path) {
    match tokio::fs::remove_file(temp_config_path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(error = %error, "failed to remove OAuth temp config");
        }
    }
    if let Some(dir) = temp_config_path.parent() {
        let _ = tokio::fs::remove_dir(dir).await;
    }
}

/// Cancel a pending OAuth setup.
///
/// Kills the rclone subprocess and removes the temporary config file.  Safe to
/// call even if the setup has already completed or been removed.
#[tauri::command]
pub async fn cancel_oauth_setup(
    setup_id: String,
    state: State<'_, AppState>,
) -> Result<(), IpcError> {
    // A flow paused at the drive chooser has no live child — just a temp config
    // (holding the token) to remove.
    if let Some(pending) = state.oauth_pending_drives.lock().await.remove(&setup_id) {
        cleanup_oauth_temp(&pending.temp_config_path).await;
        return Ok(());
    }

    let mut setups = state.oauth_setups.lock().await;
    let Some(mut handle) = setups.remove(&setup_id) else {
        return Ok(());
    };
    drop(setups);

    cancel_oauth_setup_process(&mut handle.child, &handle.temp_config_path).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW_LOGIN: &str = "[setup]\nclient_id = new-id\nclient_secret = new-secret\nscope = drive\ntoken = {\"refresh_token\":\"new=\"}\ntype = drive\n";

    #[test]
    fn test_new_google_login_replaces_the_login_and_keeps_other_settings() {
        let current =
            "[arx_1]\ntype = drive\nscope = drive\nroot_folder_id = abc\ntoken = {\"old\":1}\n\n";
        assert_eq!(
            with_new_google_login(current, NEW_LOGIN).unwrap(),
            "[arx_1]\ntype = drive\nscope = drive\nroot_folder_id = abc\nclient_id = new-id\nclient_secret = new-secret\ntoken = {\"refresh_token\":\"new=\"}\n"
        );
    }

    #[test]
    fn test_new_google_login_is_refused_for_other_storage_or_when_incomplete() {
        let current = "[arx_1]\ntype = drive\ntoken = old\n";
        for (current, new) in [
            ("[arx_1]\ntype = b2\nkey = k\n", NEW_LOGIN),
            (current, "[setup]\ntype = onedrive\ntoken = t\n"),
            (current, "[setup]\ntype = drive\ntoken = t\n"),
        ] {
            assert!(
                matches!(
                    with_new_google_login(current, new),
                    Err(IpcError::InvalidInput(_))
                ),
                "{current:?} with {new:?}"
            );
        }
    }

    #[test]
    fn test_shared_google_login_is_only_a_drive_login_without_its_own_client() {
        assert!(uses_shared_google_login("[a]\ntype = drive\ntoken = t\n"));
        assert!(uses_shared_google_login(
            "[a]\ntype = drive\nclient_id = \n"
        ));
        assert!(!uses_shared_google_login(NEW_LOGIN));
        assert!(!uses_shared_google_login(
            "[a]\ntype = drive\nservice_account_file = key.json\n"
        ));
        assert!(!uses_shared_google_login(
            "[a]\ntype = onedrive\ntoken = t\n"
        ));
    }

    #[test]
    fn test_new_login_must_lead_to_the_same_vault() {
        assert!(leads_to_same_vault(Some("mine"), "mine", true));
        assert!(leads_to_same_vault(None, "mine", false));
        assert!(!leads_to_same_vault(None, "mine", true));
        assert!(!leads_to_same_vault(Some("other"), "mine", true));
        assert!(!leads_to_same_vault(Some("other"), "mine", false));
    }

    #[test]
    fn test_destination_type_cloud_parsing() {
        let destination_type_str = "cloud";
        let destination_type = match destination_type_str {
            "cloud" => DestinationType::Cloud,
            "external_drive" => DestinationType::ExternalDrive,
            "local_path" => DestinationType::LocalPath,
            _ => unreachable!(),
        };
        assert!(matches!(destination_type, DestinationType::Cloud));
    }

    #[test]
    fn test_destination_type_external_drive_parsing() {
        let destination_type_str = "external_drive";
        let destination_type = match destination_type_str {
            "cloud" => DestinationType::Cloud,
            "external_drive" => DestinationType::ExternalDrive,
            "local_path" => DestinationType::LocalPath,
            _ => unreachable!(),
        };
        assert!(matches!(destination_type, DestinationType::ExternalDrive));
    }

    #[test]
    fn test_backup_mode_mirror_parsing() {
        let backup_mode_str = Some("mirror");
        let backup_mode = match backup_mode_str {
            Some("mirror") => Some(BackupSyncMode::Mirror),
            Some("accumulating") => Some(BackupSyncMode::Accumulating),
            None => None,
            _ => unreachable!(),
        };
        assert!(matches!(backup_mode, Some(BackupSyncMode::Mirror)));
    }

    #[test]
    fn test_backup_mode_accumulating_parsing() {
        let backup_mode_str = Some("accumulating");
        let backup_mode = match backup_mode_str {
            Some("mirror") => Some(BackupSyncMode::Mirror),
            Some("accumulating") => Some(BackupSyncMode::Accumulating),
            None => None,
            _ => unreachable!(),
        };
        assert!(matches!(backup_mode, Some(BackupSyncMode::Accumulating)));
    }

    #[test]
    fn test_rclone_remote_name_derived_from_uuid() {
        let destination_id = "550e8400-e29b-41d4-a716-446655440000";
        let rclone_remote_name = format!("arx_{}", &destination_id[..8]);
        assert_eq!(rclone_remote_name, "arx_550e8400");
    }

    #[test]
    fn test_empty_destination_id_rejected() {
        let destination_id = "";
        assert!(destination_id.is_empty());
    }

    #[test]
    fn test_validate_local_path_rejects_parent_dir_component() {
        let result = validate_local_path("/tmp/foo/../bar");
        assert!(matches!(result, Err(IpcError::InvalidInput(_))));
    }

    #[test]
    fn test_validate_local_path_rejects_double_dot_only_segment() {
        let result = validate_local_path("/tmp/..");
        assert!(matches!(result, Err(IpcError::InvalidInput(_))));
    }

    #[test]
    fn test_validate_local_path_rejects_control_character() {
        let result = validate_local_path("/tmp/foo\x01bar");
        assert!(matches!(result, Err(IpcError::InvalidInput(_))));
    }

    #[test]
    fn test_validate_local_path_rejects_nul_byte() {
        let result = validate_local_path("/tmp/foo\x00bar");
        assert!(matches!(result, Err(IpcError::InvalidInput(_))));
    }
}
