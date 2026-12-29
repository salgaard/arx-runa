//! What is remembered about the vault while it is open, apart from its keys.

use serde::Serialize;

use crate::storage::cloud::vault_header::VaultHeader;

/// The vault that is open now, as its header describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenVault {
    pub(crate) id: String,
    pub(crate) unlock_methods: UnlockMethods,
}

/// What opens a vault, apart from its password.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockMethods {
    /// The vault needs a key file together with the password.
    pub key_file: bool,
    /// The vault has a recovery phrase, which opens it without the password and the key file.
    pub recovery_phrase: bool,
}

impl From<&VaultHeader> for OpenVault {
    fn from(header: &VaultHeader) -> Self {
        Self {
            id: header.vault_id.clone(),
            unlock_methods: UnlockMethods {
                key_file: header.tier == 2,
                recovery_phrase: !header.recovery_slots.is_empty(),
            },
        }
    }
}
