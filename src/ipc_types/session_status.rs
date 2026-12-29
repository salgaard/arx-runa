use serde::Deserialize;

/// Mirror of `src-tauri/src/ui/types/session_status.rs::SessionStatus`.
/// Kept in sync manually until shared type generation is introduced.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    /// Whether the vault is currently unlocked and the session is active.
    pub is_unlocked: bool,
    /// Identifier of the currently open vault, or `None` when locked.
    pub vault_id: Option<String>,
}
