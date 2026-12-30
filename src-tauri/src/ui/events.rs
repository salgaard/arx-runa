//! Tauri event emission helpers.
//!
//! Backend-initiated UI updates are pushed to the frontend via Tauri events
//! instead of the frontend polling `get_session_status` / `get_sync_status` on a
//! timer. The `device-event` task in `lib.rs` is the reference pattern; like it,
//! emit failures are logged at `warn!` and never propagate.

use serde::Serialize;
use tauri::{AppHandle, Emitter as _};

use crate::storage::MetadataStore as _;
use crate::storage::cloud::connection::CloudPause;
use crate::storage::cloud::pause::Pause;
use crate::ui::AppState;
use crate::ui::types::SyncStatus;

/// Event name for session lifecycle changes pushed to the frontend.
pub(crate) const SESSION_CHANGED_EVENT: &str = "session-changed";
/// Event name for an imminent idle-timeout lock warning.
pub(crate) const SESSION_TIMEOUT_WARNING_EVENT: &str = "session-timeout-warning";
/// Event name for sync-status updates (pending changes, last sync).
pub(crate) const SYNC_STATUS_CHANGED_EVENT: &str = "sync-status-changed";
/// Event name for a cloud that wants the app to wait, or no longer does.
pub(crate) const CLOUD_PAUSE_EVENT: &str = "cloud-pause";

/// Payload for the `session-changed` event.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionChangedPayload {
    /// Whether the vault session is currently unlocked.
    pub is_unlocked: bool,
}

/// Payload for the `session-timeout-warning` event.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionTimeoutWarningPayload {
    /// Seconds remaining before the session locks automatically.
    pub seconds_remaining: u64,
}

/// Payload for the `cloud-pause` event.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CloudPausePayload {
    /// Belongs to one rclone. Several storages can have the same name.
    pub id: u32,
    /// What the user calls the storage.
    pub storage: String,
    pub state: CloudPauseState,
}

/// How a cloud holds the app back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub(crate) enum CloudPauseState {
    /// The cloud has asked the app to wait.
    Waiting { seconds_left: u64 },
    /// The pause is over, but the app is still slow.
    Slowed,
    /// Everything is as usual.
    Over,
}

impl From<CloudPause> for CloudPausePayload {
    fn from(pause: CloudPause) -> Self {
        Self {
            id: pause.id,
            storage: pause.storage,
            state: pause.pause.into(),
        }
    }
}

impl From<Option<Pause>> for CloudPauseState {
    fn from(pause: Option<Pause>) -> Self {
        match pause {
            Some(Pause::Asked { until }) => Self::Waiting {
                seconds_left: until
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_secs(),
            },
            Some(Pause::Slowed { .. }) => Self::Slowed,
            None => Self::Over,
        }
    }
}

/// Emits a `cloud-pause` event.
pub(crate) fn emit_cloud_pause(app: &AppHandle, pause: CloudPause) {
    if let Err(error) = app.emit(CLOUD_PAUSE_EVENT, CloudPausePayload::from(pause)) {
        tracing::warn!("cloud-pause emit failed: {error}");
    }
}

/// Emits a `session-changed` event signalling that the session has locked.
pub(crate) fn emit_session_locked(app: &AppHandle) {
    let payload = SessionChangedPayload { is_unlocked: false };
    if let Err(error) = app.emit(SESSION_CHANGED_EVENT, payload) {
        tracing::warn!("session-changed emit failed: {error}");
    }
}

/// Emits a `session-timeout-warning` event ahead of an automatic lock.
pub(crate) fn emit_timeout_warning(app: &AppHandle, seconds_remaining: u64) {
    let payload = SessionTimeoutWarningPayload { seconds_remaining };
    if let Err(error) = app.emit(SESSION_TIMEOUT_WARNING_EVENT, payload) {
        tracing::warn!("session-timeout-warning emit failed: {error}");
    }
}

/// Builds the current sync status of the open vault. Shared by the `get_sync_status` command and the event emitter so
/// both report identical state.
pub(crate) async fn current_sync_status(state: &AppState) -> SyncStatus {
    let Ok(vault) = state.session_manager.vault() else {
        return SyncStatus::default();
    };
    let status = vault.run(async |vault| {
        let pending_changes = match vault.store() {
            Ok(store) => store.get_epoch_buffer_count().await.unwrap_or(0),
            Err(_) => 0,
        };
        SyncStatus {
            syncing: false,
            last_synced_at: vault.last_synced_at(),
            pending_changes,
        }
    });
    status.await.unwrap_or_default()
}

/// Emits a `sync-status-changed` event with the current sync status.
///
/// Best-effort: silently returns if the app handle is not yet initialised (e.g.
/// during early startup), and logs emit failures at `warn!`.
pub(crate) async fn emit_sync_status(state: &AppState) {
    let Some(app) = state.app_handle.get() else {
        return;
    };
    let status = current_sync_status(state).await;
    if let Err(error) = app.emit(SYNC_STATUS_CHANGED_EVENT, status) {
        tracing::warn!("sync-status-changed emit failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::*;

    /// The window reads this form, and ignores an event that it doesn't know. The e2e test sends it the same.
    #[tokio::test(start_paused = true)]
    async fn test_pause_has_the_form_that_the_window_reads() {
        let until = Instant::now() + Duration::from_secs(120);
        for (pause, expected) in [
            (
                Some(Pause::Asked { until }),
                r#"{"kind":"waiting","secondsLeft":120}"#,
            ),
            (Some(Pause::Slowed { until }), r#"{"kind":"slowed"}"#),
            (None, r#"{"kind":"over"}"#),
        ] {
            let payload = CloudPausePayload::from(CloudPause {
                id: 7,
                storage: "My cloud".to_owned(),
                pause,
            });
            let expected = format!(r#"{{"id":7,"storage":"My cloud","state":{expected}}}"#);
            assert_eq!(serde_json::to_string(&payload).unwrap(), expected);
        }
    }
}
