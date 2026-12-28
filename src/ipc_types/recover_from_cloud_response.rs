use serde::Deserialize;

/// Response payload from the `recover_vault_from_cloud` and `recover_vault_from_cloud_with_phrase`
/// Tauri commands.
///
/// Mirror of `src-tauri/src/ui/types/recover_from_cloud_response.rs::RecoverFromCloudResponse`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverFromCloudResponse {
    /// Identifier of the newly opened vault.
    pub vault_id: String,
    /// Human-readable display name of the vault.
    pub vault_name: String,
    /// What happened to a copy of the vault that was already on this computer.
    pub copy_on_this_computer: CopyOnThisComputer,
}

/// What a recovery did with a copy of the vault that was already on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CopyOnThisComputer {
    /// There was none.
    None,
    /// The vault was opened with it, so files that weren't synced are still there.
    Used,
    /// It couldn't be opened, so it was moved to the folder for replaced vaults.
    Kept,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_recover_from_cloud_response_reads_what_the_backend_sends() {
        for (text, expected) in [
            ("none", CopyOnThisComputer::None),
            ("used", CopyOnThisComputer::Used),
            ("kept", CopyOnThisComputer::Kept),
        ] {
            let json =
                format!(r#"{{"vaultId":"id","vaultName":"Vault","copyOnThisComputer":"{text}"}}"#);

            let response: RecoverFromCloudResponse = serde_json::from_str(&json).unwrap();

            assert_eq!(response.vault_id, "id");
            assert_eq!(response.copy_on_this_computer, expected);
        }
    }
}
