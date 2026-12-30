//! Shared application state for Tauri IPC commands.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Instant;

use crate::auth::{DeviceMonitor, SessionManager};

/// In-flight rclone OAuth subprocess handle.
///
/// Created by `begin_google_drive_setup` / `begin_onedrive_setup`, consumed by
/// `poll_oauth_setup` or `cancel_oauth_setup`. The `child` runs rclone's local
/// OAuth web server and blocks on the browser callback; its stdout and stderr
/// are already taken and drained by background capture tasks.
pub struct OAuthSetupHandle {
    /// Live rclone subprocess running the OAuth web server.
    pub child: tokio::process::Child,
    /// Captures the child's stdout — yields the first post-OAuth config-state
    /// JSON once the browser callback completes.
    pub stdout_capture: tokio::task::JoinHandle<std::io::Result<Vec<u8>>>,
    /// Captures a bounded, redactable copy of the child's stderr for diagnostics.
    pub stderr_capture: tokio::task::JoinHandle<String>,
    /// Temporary rclone config file written by this subprocess.
    pub temp_config_path: PathBuf,
    /// Rclone remote name used for this setup (e.g. `arx-runa-<uuid>`).
    pub remote_name: String,
    /// When this handle was created; used to enforce a setup timeout.
    pub started_at: Instant,
}

/// An OAuth flow paused at the OneDrive multi-drive chooser, awaiting the user's
/// drive selection.
///
/// Created by `poll_oauth_setup` when rclone offers more than one drive; consumed
/// by `select_oauth_drive` (which resumes the config state machine) or removed by
/// `cancel_oauth_setup`. The temporary config file already holds the OAuth token,
/// so it must be cleaned up on either path.
pub struct PendingDriveSelection {
    /// Temporary rclone config file holding the freshly authorised remote.
    pub temp_config_path: PathBuf,
    /// Rclone remote name used for this setup.
    pub remote_name: String,
    /// Opaque rclone continuation token for the drive-chooser question.
    pub resume_state: String,
    /// Drive identifiers rclone offered; the user's choice must be one of these.
    pub drive_ids: Vec<String>,
    /// When the flow paused; used to enforce a selection timeout.
    pub started_at: Instant,
}

/// Shared application state injected into every Tauri command via `tauri::State`.
///
/// Contains only IPC and runtime orchestration handles — no key material,
/// no passwords, and no file-content buffers.
///
/// Everything that belongs to the open vault is in the session, see [`crate::auth::session::VaultHandle`].
pub struct AppState {
    /// Platform device monitor for USB key-file autodetection.
    pub(crate) device_monitor: Arc<dyn DeviceMonitor>,
    /// Session lifecycle manager (timeout, state machine, key zeroization).
    pub(crate) session_manager: Arc<SessionManager>,
    /// Tauri app handle for emitting window events (populated in setup hook).
    pub(crate) app_handle: OnceLock<tauri::AppHandle>,
    /// In-flight OAuth setup subprocesses keyed by opaque setup ID.
    ///
    /// Uses `tokio::sync::Mutex` so it can be held across `.await` points
    /// inside `poll_oauth_setup`.
    pub(crate) oauth_setups: Arc<tokio::sync::Mutex<HashMap<String, OAuthSetupHandle>>>,
    /// OAuth flows paused at the OneDrive drive chooser, keyed by setup ID.
    ///
    /// Populated by `poll_oauth_setup` when the user must pick a drive; drained by
    /// `select_oauth_drive` or `cancel_oauth_setup`.
    pub(crate) oauth_pending_drives:
        Arc<tokio::sync::Mutex<HashMap<String, PendingDriveSelection>>>,
}

impl AppState {
    /// Constructs application state with platform-appropriate component selection.
    ///
    /// Uses the platform `DeviceMonitor` implementation selected at compile time.
    pub fn construct_default() -> Self {
        #[cfg(target_os = "windows")]
        let device_monitor: Arc<dyn DeviceMonitor> =
            Arc::new(crate::auth::device_monitor::WindowsDeviceMonitor::new());
        #[cfg(target_os = "linux")]
        let device_monitor: Arc<dyn DeviceMonitor> =
            Arc::new(crate::auth::device_monitor::LinuxDeviceMonitor::new());
        #[cfg(target_os = "macos")]
        let device_monitor: Arc<dyn DeviceMonitor> =
            Arc::new(crate::auth::device_monitor::MacOsDeviceMonitor::new());

        Self {
            device_monitor,
            session_manager: Arc::new(SessionManager::from_config()),
            app_handle: OnceLock::new(),
            oauth_setups: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            oauth_pending_drives: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }
}
