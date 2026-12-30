use std::path::Path;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STANDARD;

use super::helpers::note_cloud_keys;
use crate::auth::KeySource;
use crate::auth::error::AuthenticationError;
use crate::auth::kdf::Argon2Params;
use crate::auth::key_source::FileKeySource;
use crate::auth::local_header::{self, OtherHeader};
use crate::auth::session::SessionManager;
use crate::storage::cloud::folder_check::remember_replaced_salt;
use crate::storage::cloud::vault_header::VaultHeader;

/// Reads the vault header at `header_path`, derives keys from `password_utf8_bytes`
/// (and optionally `key_file_path` for Tier 2), and installs the resulting session
/// via `session_manager.authenticate()`.
///
/// Returns the vault identifier embedded in the header on success.
///
/// If a password or key file change was interrupted, the header that fits the database can be
/// saved under another name. It is tried when the normal one doesn't fit, and then put in place.
///
/// # Errors
/// - [`AuthenticationError::VaultHeaderInvalid`] — header missing, malformed, or corrupt salt.
/// - [`AuthenticationError::KeyFileNotFound`] — Tier 2 vault but no key file provided.
/// - [`AuthenticationError::InvalidCredentials`] — wrong password or key file.
/// - [`AuthenticationError::MemoryLockFailed`] — platform memory-lock failure.
/// - [`AuthenticationError::SessionAlreadyActive`] — a session is already active.
pub async fn unlock_vault(
    password_utf8_bytes: &[u8],
    key_file_path: Option<PathBuf>,
    header_path: &Path,
    session_manager: &SessionManager,
) -> Result<String, AuthenticationError> {
    let header_json = tokio::fs::read_to_string(header_path)
        .await
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    let header: VaultHeader =
        serde_json::from_str(&header_json).map_err(|_| AuthenticationError::VaultHeaderInvalid)?;

    let key_source_opt: Option<FileKeySource> = if header.tier == 2 {
        let path = key_file_path.ok_or(AuthenticationError::KeyFileNotFound)?;
        Some(FileKeySource::new(path))
    } else {
        None
    };
    let key_source = key_source_opt.as_ref();

    match authenticate_with_header(password_utf8_bytes, key_source, &header, session_manager).await
    {
        Ok(()) => {
            // Without a database, any password is accepted and nothing shows that this header fits.
            if session_manager.get_metadata_store().await.is_some() {
                local_header::remove_other_headers(header_path, &header.vault_id).await;
            }
            return Ok(header.vault_id);
        }
        Err(AuthenticationError::InvalidCredentials) => {}
        Err(error) => return Err(error),
    }

    let others = local_header::find_other_headers(header_path, &header).await;
    for other in others.found {
        match authenticate_with_header(
            password_utf8_bytes,
            key_source,
            &other.header,
            session_manager,
        )
        .await
        {
            Ok(()) => {
                finish_interrupted_change(
                    header_path,
                    &header.argon2_salt,
                    other,
                    key_source,
                    session_manager,
                )
                .await;
                return Ok(header.vault_id);
            }
            Err(AuthenticationError::InvalidCredentials) => {}
            Err(error) => return Err(error),
        }
    }
    Err(others
        .unreadable
        .unwrap_or(AuthenticationError::InvalidCredentials))
}

/// Derives the keys with the header's salt and installs the session.
async fn authenticate_with_header(
    password_utf8_bytes: &[u8],
    key_source: Option<&FileKeySource>,
    header: &VaultHeader,
    session_manager: &SessionManager,
) -> Result<(), AuthenticationError> {
    let salt: [u8; 32] = B64_STANDARD
        .decode(&header.argon2_salt)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(AuthenticationError::VaultHeaderInvalid)?;
    let params = Argon2Params {
        memory_cost_kib: header.argon2_params.memory_cost,
        time_cost: header.argon2_params.time_cost,
        parallelism: header.argon2_params.parallelism,
    };
    session_manager
        .authenticate(
            password_utf8_bytes,
            key_source.map(|source| source as &(dyn KeySource + Send + Sync)),
            &salt,
            &params,
            header.into(),
        )
        .await
}

/// Puts the header that opened the database in place, and notes that the cloud needs it too.
async fn finish_interrupted_change(
    header_path: &Path,
    replaced_salt: &str,
    mut other: OtherHeader,
    key_source: Option<&FileKeySource>,
    session_manager: &SessionManager,
) {
    tracing::warn!("The vault opened with the header of an interrupted key change");
    // A file that was meant for the cloud doesn't have the key file's fingerprint.
    if other.header.key_file_blake3.is_none()
        && let Some(Ok(key_file)) = key_source.map(KeySource::read_key)
    {
        other.header.key_file_blake3 =
            Some(hex::encode(blake3::hash(key_file.as_slice()).as_bytes()));
    }
    // Before the old header is replaced, because an older version hasn't saved its salt.
    let store = session_manager.get_metadata_store().await;
    if let Some(store) = &store
        && let Err(error) = remember_replaced_salt(store, replaced_salt).await
    {
        tracing::warn!(?error, "Failed to save the salt of the old keys");
    }
    if let Err(error) = local_header::adopt_header(header_path, &other).await {
        tracing::warn!(
            ?error,
            "Failed to put the vault header in place; the next unlock tries again"
        );
    }
    if let Some(store) = &store {
        note_cloud_keys(store, false).await;
    }
}
