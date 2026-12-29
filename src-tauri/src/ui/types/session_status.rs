//! Session status response type.

use serde::Serialize;

/// Current session status returned by `get_session_status`.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    /// Whether the vault is currently unlocked and a session is active.
    pub is_unlocked: bool,
    /// Vault ID if unlocked, `None` otherwise.
    pub vault_id: Option<String>,
}
