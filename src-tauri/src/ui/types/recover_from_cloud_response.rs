//! Response to fetching a vault from its storage.

use serde::Serialize;

use crate::auth::CopyOnThisComputer;

/// A vault that was fetched from its storage, and is open now.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverFromCloudResponse {
    /// Opaque vault identifier (not a key, safe to surface to UI).
    pub vault_id: String,
    /// Human-readable vault name.
    pub vault_name: String,
    /// What happened to a copy of the vault that was already on this computer.
    pub copy_on_this_computer: CopyOnThisComputer,
}
