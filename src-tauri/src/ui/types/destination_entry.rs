//! Destination entry response type.

use serde::Serialize;

use crate::storage::BackupSyncMode;

/// Destination metadata returned by `list_destinations` or `add_destination`.
///
/// Never includes credential material.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationEntry {
    /// Unique destination identifier.
    pub destination_id: String,
    /// Human-readable label.
    pub label: String,
    /// What kind of storage this is, in words for the user, such as "Google Drive".
    pub storage_name: String,
    /// rclone backend type taken from the config (e.g. `"drive"`, `"b2"`, `"onedrive"`).
    /// `None` for a folder, which has no login.
    pub rclone_type: Option<String>,
    /// Cloud bucket name.
    pub bucket: String,
    /// Whether this is the primary destination.
    pub is_primary: bool,
    /// Backup sync mode, `None` for primary destinations.
    pub backup_mode: Option<BackupSyncMode>,
    /// Whether this destination supports file sharing.
    ///
    /// Only Backblaze B2 (`rclone_type = "b2"`) and Google Drive
    /// (`rclone_type = "drive"`) support sharing.
    pub sharing_supported: bool,
    /// `true` for a Google Drive login made through rclone's shared client ID, which Google
    /// is shutting down.
    pub uses_shared_google_login: bool,
}
