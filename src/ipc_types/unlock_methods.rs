use serde::Deserialize;

/// What opens the vault, apart from its password. The answer of `get_unlock_methods`.
///
/// Mirror of `src-tauri/src/auth/session/open_vault.rs::UnlockMethods`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockMethods {
    /// The vault needs a key file together with the password.
    pub key_file: bool,
    /// The vault has a recovery phrase, which opens it without the password and the key file.
    pub recovery_phrase: bool,
}
