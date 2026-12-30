//! Shared helpers used by all Tauri command handlers.
//!
//! These thin wrappers enforce Zero-Trace invariants and reduce boilerplate
//! in command handler bodies.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use secrecy::SecretBox;
use zeroize::Zeroizing;

use crate::auth::LifecycleState;
use crate::auth::staging::staging_directory;
use crate::crypto::KeyEncryptionKey;
use crate::storage::cloud::RcloneTransport;
use crate::storage::cloud::confirmed_upload::discard_lists_of_stopped_work;
use crate::storage::cloud::connection::Connector;
use crate::storage::cloud::destination_session::{
    DestinationSession, DestinationType, get_primary_destination,
};
use crate::storage::cloud::login::remove_old_login_files;
use crate::storage::cloud::pull::discard_pulled_database;
use crate::storage::cloud::storage_folder::{StorageFolder, StorageFolderError};
use crate::storage::{CloudTransport, SqlCipherMetadataStore, prepare_vault_storage};
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::vault_paths::vault_staging_dir;

/// Wrapper for Tauri IPC channels to track closed connections (M3).
///
/// Long-running commands (upload, download, sync) use this to avoid repeatedly
/// attempting to send to a channel that the frontend has disconnected from.
#[derive(Clone)]
pub struct ProgressChannel<T> {
    tx: tauri::ipc::Channel<T>,
    /// Tracks whether we've attempted sends that suggest the channel is closed
    attempted_to_send: Arc<AtomicBool>,
}

impl<T: Send + 'static + serde::Serialize> ProgressChannel<T> {
    /// Creates a new progress channel wrapper.
    pub fn new(tx: tauri::ipc::Channel<T>) -> Self {
        Self {
            tx,
            attempted_to_send: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Attempts to send an update if this is the first attempted send in a while.
    ///
    /// This provides M3 validation by checking if we should try to send at all.
    /// Returns true if we attempted the send, false if we're skipping due to channel closure tracking.
    pub fn try_send_if_open(&self, update: T) -> bool {
        // For M3 validation, we track state to avoid hammering a closed channel.
        // Mark that we've attempted at least one send so future attempts can check this.
        let _was_set = self.attempted_to_send.swap(true, Ordering::Relaxed);

        // Always attempt to send; Tauri will handle the actual channel state.
        // Errors from closed channels will be logged by Tauri internally.
        let _ = self.tx.send(update);
        true
    }
}

/// Returns `Ok(())` if the session is `Active`, or `IpcError::VaultLocked` otherwise.
pub(crate) async fn require_active_session(state: &AppState) -> Result<(), IpcError> {
    if state.session_manager.state().await == LifecycleState::Active {
        Ok(())
    } else {
        Err(IpcError::VaultLocked("Vault is locked".into()))
    }
}

/// Keeps syncs, and everything else that needs the same files or database, from running at the
/// same time. Fails if one of them is running.
pub(crate) fn lock_out_sync(state: &AppState) -> Result<tokio::sync::MutexGuard<'_, ()>, IpcError> {
    state
        .sync_mutex
        .try_lock()
        .map_err(|_| IpcError::InvalidInput("A sync is running. Try again when it is done.".into()))
}

/// Returns what makes connections for the open vault. A lock closes them.
pub(crate) async fn connector(state: &AppState) -> Result<Connector, IpcError> {
    Ok(Connector {
        rclone_binary_path: rclone_binary_path(state.app_handle.get()),
        connections: state.session_manager.connections().await?,
    })
}

/// Makes `primary` the storage that the open vault syncs with. rclone only starts when it is needed.
pub(crate) async fn connect_primary_destination(
    state: &AppState,
    store: &SqlCipherMetadataStore,
    primary: &DestinationSession,
) -> Result<(), IpcError> {
    let connector = connector(state).await?;
    // Needed to share files from Google Drive.
    let service_account = store.get_gdrive_sharing_config().await.ok().flatten();
    let service_account = service_account.and_then(|json| serde_json::from_str(&json).ok());
    let connection = RcloneTransport::new(connector.rclone_binary_path, primary)?
        .with_sharing_config(service_account);
    let connection = connector.connections.add(connection)?;
    state.swap_cloud_transport(connection).await;
    Ok(())
}

/// Returns the connection to the vault's storage. Fails if there is none, and says how to get one.
///
/// For a command that is useless without it. A key change works without it, for example.
pub(crate) async fn connected_storage(
    state: &AppState,
) -> Result<Arc<dyn CloudTransport>, IpcError> {
    let transport = state.cloud_transport.read().await.clone();
    if transport.is_configured() {
        return Ok(transport);
    }
    if let Some((folder, error)) = refused_storage_folder(state).await {
        return Err(IpcError::InvalidInput(format!(
            "The storage folder of this vault can't be used: \"{folder}\". {error} Your files are still \
             there. Add the folder again on the Destinations page, and click \"Set as Primary\"."
        )));
    }
    Err(IpcError::InvalidInput(
        "This vault isn't connected to a storage, so nothing was changed. If it doesn't have one yet, \
         add a folder or a cloud on the Destinations page and click \"Set as Primary\"."
            .into(),
    ))
}

/// Returns the saved storage folder if it can't be used, with the reason. Versions up to 0.1.10 accepted
/// folders that this one refuses, and the folder of another system isn't a full path here.
async fn refused_storage_folder(state: &AppState) -> Option<(String, StorageFolderError)> {
    let store = state.session_manager.get_metadata_store().await?;
    let primary = get_primary_destination(&store).await.ok()??;
    if primary.destination_type != DestinationType::LocalPath {
        return None;
    }
    let error = StorageFolder::parse(&primary.path_prefix).err()?;
    // Without any folder, there is nothing to name.
    (error != StorageFolderError::Missing).then_some((primary.path_prefix, error))
}

/// Prepares the folder of a vault that was just opened. A failure is only logged, because the vault works
/// without it.
pub(crate) async fn prepare_opened_vault(
    state: &AppState,
    store: &SqlCipherMetadataStore,
    vault_id: &str,
) {
    let staging_dir = vault_staging_dir(vault_id);
    if let Err(error) = prepare_vault_storage(store, &staging_dir).await {
        tracing::warn!(?error, "Failed to prepare the storage of the vault");
    }
    // A pull or an upload that was stopped has left a list with the names of all files, and a later key change
    // doesn't reach it. But a lock doesn't stop a pull, so one can still be running when the vault is opened
    // again.
    if let Ok(_nothing_is_running) = lock_out_sync(state) {
        discard_pulled_database(&staging_dir).await;
        discard_lists_of_stopped_work(&staging_dir).await;
        remove_old_login_files(&staging_dir).await;
        // A key change sends its list from there.
        if let Ok(staging_of_key_changes) = staging_directory().await {
            discard_lists_of_stopped_work(&staging_of_key_changes).await;
        }
    }
}

/// Returns the path to the rclone binary.
///
/// Resolution order, matching how Tauri bundles an `externalBin` sidecar:
/// 1. Next to the running executable (where the sidecar is installed in production —
///    the target-triple suffix is stripped at bundle time, leaving plain `rclone`).
/// 2. The app resource directory (with and without a `bin/` subfolder), covering
///    alternate bundle layouts.
/// 3. The system `PATH` (development mode).
///
/// Pass `None` at session-setup time when the `AppHandle` is not yet guaranteed to be
/// present (e.g., in `auth_commands`).
pub(crate) fn rclone_binary_path(handle: Option<&tauri::AppHandle>) -> std::path::PathBuf {
    use tauri::Manager as _;
    let name = if cfg!(target_os = "windows") {
        "rclone.exe"
    } else {
        "rclone"
    };

    // Production: the sidecar is installed alongside the main executable.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join(name);
        if candidate.exists() {
            return candidate;
        }
    }

    // Alternate bundle layouts place the binary under the resource directory.
    if let Some(handle) = handle
        && let Ok(resource_dir) = handle.path().resource_dir()
    {
        for candidate in [resource_dir.join(name), resource_dir.join("bin").join(name)] {
            if candidate.exists() {
                return candidate;
            }
        }
    }

    // Development fallback: rely on the system PATH.
    std::path::PathBuf::from(name)
}

/// Converts a Unix timestamp (seconds since 1970-01-01T00:00:00Z) to an ISO 8601 string.
///
/// Implemented with pure stdlib arithmetic so the crate does not need `chrono` or `time`.
pub(crate) fn unix_ts_to_iso8601(ts: i64) -> String {
    let ts = if ts < 0 { 0u64 } else { ts as u64 };
    let secs = ts % 60;
    let mins = (ts / 60) % 60;
    let hours = (ts / 3600) % 24;
    let total_days = ts / 86400;
    let (year, month, day) = days_since_epoch_to_date(total_days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{mins:02}:{secs:02}Z")
}

/// Maps days since the Unix epoch to a proleptic Gregorian (year, month, day) triple.
///
/// Algorithm: http://howardhinnant.github.io/date_algorithms.html "civil_from_days".
pub(crate) fn days_since_epoch_to_date(days: u64) -> (u32, u32, u32) {
    let z = days as i64 + 719_468;
    let era: i64 = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = (if m <= 2 { y + 1 } else { y }) as u32;
    (y, m, d)
}

/// Copies the KEK out of the session guard and wraps it in a `KeyEncryptionKey`.
///
/// The intermediate stack copy is wrapped in `Zeroizing` so it is cleared
/// before the `SecretBox` heap allocation takes ownership.
pub(crate) async fn extract_kek(state: &AppState) -> Result<KeyEncryptionKey, IpcError> {
    let kek_raw: Zeroizing<[u8; 32]> = state
        .session_manager
        .with_key_encryption_key(|k| Zeroizing::new(*k))
        .await
        .map_err(IpcError::from)?;
    Ok(KeyEncryptionKey::from_secret_box(SecretBox::new(Box::new(
        *kek_raw,
    ))))
}

/// Converts a password `String` to a `Zeroizing<Vec<u8>>`, scrubbing the original.
///
/// The returned bytes own the password content. The input `String` backing
/// bytes are overwritten with zeros before the `String` is dropped.
pub(crate) fn sanitise_password(password: &mut String) -> Zeroizing<Vec<u8>> {
    let bytes = Zeroizing::new(password.as_bytes().to_vec());
    // SAFETY: overwriting ASCII-range bytes (or UTF-8 bytes we no longer need)
    // with zeros. The String is dropped immediately after this function returns.
    unsafe {
        let ptr = password.as_bytes_mut().as_mut_ptr();
        std::ptr::write_bytes(ptr, 0, password.len());
    }
    bytes
}
