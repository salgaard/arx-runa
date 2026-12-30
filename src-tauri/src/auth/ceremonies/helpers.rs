//! Internal helpers for ceremony flows.

use std::path::Path;

use base64::Engine;
use bip39::{Language, Mnemonic};
use rusqlite::ffi;
use rusqlite::{Connection, OptionalExtension, params};
use secrecy::SecretBox;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::types::Argon2MigrationIntent;
use crate::auth::TransportProvider;
use crate::auth::error::AuthenticationError;
use crate::auth::kdf::{Argon2Params, derive_master_key_into};
use crate::auth::session::{SessionKeys, SessionManager};
use crate::auth::{local_header, staging};
use crate::crypto::{
    FileId, FileKey, KeyEncryptionKey, ManifestKey, MasterKey, RecoveryKey, SqlcipherKey, VaultId,
    WrappedFileKey, WrappedMasterKey, unwrap_file_key, unwrap_master_key_from_recovery,
    wrap_file_key,
};
use crate::platform::application_directories;
use crate::storage::cloud::folder_check::{
    ManifestContents, StoredCopy, check_folder_before_writing, note_key_change,
    remember_seen_manifest,
};
use crate::storage::cloud::key_upload::{VaultToSend, remove_next_manifests};
use crate::storage::cloud::old_versions::remove_old_lists;
use crate::storage::cloud::vault_header::{Argon2ParametersJson, VaultHeader};
use crate::storage::cloud::{PENDING_POST_RECOVERY_PUSH_META_KEY, SyncError, VaultHeaderSyncError};
use crate::storage::error::StorageError;
use crate::storage::metadata_store::MetadataStore;

/// Fails if the storage folder holds another vault, or keys or files that this device doesn't know, or
/// if that can't be checked. Otherwise returns the copy there, or `None` when the vault has no storage.
///
/// Call it before anything changes. Once the database has its new key, stopping would leave
/// it with another key than the saved vault header, and the vault could not be opened again.
pub(super) async fn check_storage_folder(
    cloud_transport: &dyn TransportProvider,
    session_manager: &SessionManager,
    vault_header: &VaultHeader,
) -> Result<Option<StoredCopy>, AuthenticationError> {
    if !cloud_transport.is_configured() {
        return Ok(None);
    }
    let store = session_manager
        .get_metadata_store()
        .await
        .ok_or(AuthenticationError::SessionNotActive)?;
    let manifest_key = session_manager
        .with_manifest_key(|key| ManifestKey::from_secret_box(secret_box_from_array(key)))
        .await?;
    let sqlcipher_key = session_manager
        .with_sqlcipher_key(SqlcipherKey::from_slice)
        .await?;
    let staging_dir = staging::staging_directory().await?;
    let checked = check_folder_before_writing(
        cloud_transport,
        &staging_dir,
        vault_header,
        &store,
        &manifest_key,
        &sqlcipher_key,
    )
    .await;
    checked.map(Some).map_err(map_storage_check_error)
}

/// Maps an error from before anything was changed.
pub(super) fn map_storage_check_error(error: SyncError) -> AuthenticationError {
    match error {
        SyncError::FolderHasAnotherVault => AuthenticationError::FolderHasAnotherVault,
        SyncError::KeysChangedElsewhere => AuthenticationError::KeysChangedElsewhere,
        SyncError::KeyChangeUnfinishedElsewhere => {
            AuthenticationError::KeyChangeUnfinishedElsewhere
        }
        SyncError::OldKeysSyncedElsewhere => AuthenticationError::OldKeysSyncedElsewhere,
        SyncError::StorageEmptied => AuthenticationError::StorageEmptied,
        error => {
            tracing::warn!(error = %error, "could not check the storage folder; nothing was changed");
            AuthenticationError::StorageUnreachable
        }
    }
}

/// Like [`check_storage_folder`], before the keys change. Also fails if the cloud has newer files,
/// because the new manifest backup would remove them from the list there.
pub(super) async fn check_storage_before_key_change(
    cloud_transport: &dyn TransportProvider,
    session_manager: &SessionManager,
    vault_header: &VaultHeader,
) -> Result<(), AuthenticationError> {
    match check_storage_folder(cloud_transport, session_manager, vault_header).await? {
        Some(StoredCopy {
            manifest: ManifestContents::Newer(_),
            ..
        }) => Err(AuthenticationError::CloudHasNewerFiles),
        _ => Ok(()),
    }
}

/// Converts runtime Argon2 parameters into vault-header JSON shape.
pub(super) fn argon2_parameters_to_json(parameters: &Argon2Params) -> Argon2ParametersJson {
    Argon2ParametersJson {
        memory_cost: parameters.memory_cost_kib,
        time_cost: parameters.time_cost,
        parallelism: parameters.parallelism,
    }
}

/// Converts vault-header Argon2 JSON fields into runtime parameters.
pub(super) fn argon2_parameters_from_json(json: &Argon2ParametersJson) -> Argon2Params {
    Argon2Params {
        memory_cost_kib: json.memory_cost,
        time_cost: json.time_cost,
        parallelism: json.parallelism,
    }
}

/// Enforces canonical Argon2 defaults for new-vault creation only.
pub(super) fn validate_new_vault_argon2_defaults(
    parameters: &Argon2Params,
) -> Result<(), AuthenticationError> {
    if *parameters == Argon2Params::DEFAULT {
        Ok(())
    } else {
        Err(AuthenticationError::VaultHeaderInvalid)
    }
}

/// Resolves effective Argon2 parameters for existing-vault ceremonies.
///
/// Default behavior preserves trusted header parameters. Explicit migration
/// intent is required before requested parameters are applied.
pub(super) fn resolve_existing_vault_argon2(
    trusted_header_parameters: &Argon2Params,
    requested_parameters: &Argon2Params,
    migration_intent: Argon2MigrationIntent,
) -> Result<Argon2Params, AuthenticationError> {
    match migration_intent {
        Argon2MigrationIntent::PreserveTrusted => Ok(*trusted_header_parameters),
        Argon2MigrationIntent::MigrateToRequested => Ok(*requested_parameters),
    }
}

/// Copies a borrowed 32-byte key into protected heap storage.
pub(super) fn secret_box_from_array(bytes: &[u8; 32]) -> SecretBox<[u8; 32]> {
    let mut boxed = Box::new([0u8; 32]);
    boxed.copy_from_slice(bytes);
    SecretBox::new(boxed)
}

/// Constructs a `FileKey` from borrowed bytes without by-value constructors.
pub(super) fn file_key_from_array(bytes: &[u8; 32]) -> FileKey {
    FileKey::from_secret_box(secret_box_from_array(bytes))
}

/// Constructs a `KeyEncryptionKey` from borrowed bytes without by-value constructors.
pub(super) fn key_encryption_key_from_array(bytes: &[u8; 32]) -> KeyEncryptionKey {
    KeyEncryptionKey::from_secret_box(secret_box_from_array(bytes))
}

/// Constructs a `MasterKey` from borrowed bytes without by-value constructors.
pub(super) fn master_key_from_array(bytes: &[u8; 32]) -> MasterKey {
    MasterKey::from_secret_box(secret_box_from_array(bytes))
}

/// Constructs a `RecoveryKey` from borrowed bytes without by-value constructors.
pub(super) fn recovery_key_from_array(bytes: &[u8; 32]) -> RecoveryKey {
    RecoveryKey::from_secret_box(secret_box_from_array(bytes))
}

/// Ensures the parent directory for `path` exists.
pub(super) async fn ensure_parent_directory_exists(path: &Path) -> Result<(), AuthenticationError> {
    if let Some(parent) = path.parent()
        && !tokio::fs::try_exists(parent)
            .await
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?
    {
        tokio::fs::create_dir_all(parent).await.map_err(|error| {
            tracing::error!(?parent, %error, "Failed to create the vault's folder");
            AuthenticationError::VaultHeaderInvalid
        })?;
    }
    Ok(())
}

/// Fails if a new key file can't be saved at `path`: there already is a file, which may open another vault, or
/// it is in the folder with the vaults.
///
/// Fetching a vault moves its folder there, and deleting it deletes the folder. The key file may not go with it.
/// It also belongs on another drive, because whoever copies the vault would have both.
///
/// Call it before anything changes, so there is nothing to clean up.
pub(super) async fn check_place_for_new_key_file(path: &Path) -> Result<(), AuthenticationError> {
    if let Some(vaults) = application_directories::vaults_directory()
        && is_inside(path, &vaults).await
    {
        return Err(AuthenticationError::NewKeyFileInVaultsFolder);
    }
    if tokio::fs::try_exists(path)
        .await
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?
    {
        return Err(AuthenticationError::KeyFileAlreadyExists);
    }
    Ok(())
}

/// Returns whether `path` goes through `folder` or leads into it, for example through a link or with another
/// spelling. There doesn't have to be a file yet.
pub(super) async fn is_inside(path: &Path, folder: &Path) -> bool {
    if path.starts_with(folder) {
        return true;
    }
    let Ok(folder) = tokio::fs::canonicalize(folder).await else {
        return false;
    };
    for part in path.ancestors() {
        if let Ok(part) = tokio::fs::canonicalize(part).await {
            return part.starts_with(&folder);
        }
    }
    false
}

/// Removes `path` if it exists, logging unexpected cleanup failures.
pub(super) async fn remove_file_if_exists(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(cleanup_error) => tracing::warn!(?cleanup_error, "file cleanup failed"),
    }
}

/// Maps cloud vault-header sync failures to the auth boundary error.
pub(super) fn map_vault_header_sync_error(_error: VaultHeaderSyncError) -> AuthenticationError {
    AuthenticationError::VaultHeaderInvalid
}

/// Encodes raw bytes with standard base64.
pub(super) fn encode_base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decodes standard base64 into a fixed 32-byte array.
pub(super) fn decode_base64_32(input: &str) -> Result<[u8; 32], AuthenticationError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(input)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    Ok(array)
}

/// Decodes standard base64 into a fixed 72-byte array.
pub(super) fn decode_base64_72(input: &str) -> Result<[u8; 72], AuthenticationError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(input)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    let array: [u8; 72] = bytes
        .try_into()
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    Ok(array)
}

/// Opens a SQLCipher database and applies a raw-byte key via SQLCipher FFI.
pub(super) fn open_sqlcipher(
    path: &Path,
    sqlcipher_key: &SqlcipherKey,
) -> Result<Connection, AuthenticationError> {
    let conn = Connection::open(path).map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    let rc = sqlcipher_key.with_exposed(|key_bytes| {
        // SAFETY: `conn` is open for this thread and `sqlcipher_key` points to
        // a valid 32-byte buffer for the duration of the call.
        unsafe {
            ffi::sqlite3_key(
                conn.handle(),
                key_bytes.as_ptr().cast(),
                key_bytes.len() as i32,
            )
        }
    });
    if rc != ffi::SQLITE_OK {
        let error_message = {
            // SAFETY: `conn.handle()` remains valid while `conn` is alive and
            // `sqlite3_errmsg` returns a NUL-terminated string pointer owned by SQLite.
            unsafe {
                let message_ptr = ffi::sqlite3_errmsg(conn.handle());
                std::ffi::CStr::from_ptr(message_ptr)
                    .to_string_lossy()
                    .into_owned()
            }
        };
        tracing::warn!(rc, error_message, "sqlite3_key failed");
        return Err(AuthenticationError::InvalidCredentials);
    }
    #[cfg(test)]
    crate::storage::sqlcipher::use_fast_key_derivation(&conn);
    Ok(conn)
}

/// Rekeys an already-open SQLCipher connection via SQLCipher FFI.
pub(super) fn rekey_sqlcipher(
    conn: &Connection,
    new_sqlcipher_key: &SqlcipherKey,
) -> Result<(), AuthenticationError> {
    let rc = new_sqlcipher_key.with_exposed(|key_bytes| {
        // SAFETY: `conn` is open for this thread and `new_sqlcipher_key` points
        // to a valid 32-byte buffer for the duration of the call.
        unsafe {
            ffi::sqlite3_rekey(
                conn.handle(),
                key_bytes.as_ptr().cast(),
                key_bytes.len() as i32,
            )
        }
    });
    if rc != ffi::SQLITE_OK {
        let error_message = {
            // SAFETY: `conn.handle()` remains valid while `conn` is alive and
            // `sqlite3_errmsg` returns a NUL-terminated string pointer owned by SQLite.
            unsafe {
                let message_ptr = ffi::sqlite3_errmsg(conn.handle());
                std::ffi::CStr::from_ptr(message_ptr)
                    .to_string_lossy()
                    .into_owned()
            }
        };
        tracing::warn!(rc, error_message, "sqlite3_rekey failed");
        return Err(AuthenticationError::VaultHeaderInvalid);
    }
    Ok(())
}

/// Wraps 32-byte plaintext under the active session KEK, bound to `file_id`.
pub(super) fn wrap_with_session_kek(
    session_keys: &SessionKeys,
    file_id: &FileId,
    plaintext_bytes: &[u8; 32],
) -> Result<WrappedFileKey, AuthenticationError> {
    let key_encryption_key =
        key_encryption_key_from_array(session_keys.key_encryption_key.expose());
    let file_key = file_key_from_array(plaintext_bytes);
    wrap_file_key(&file_key, file_id, &key_encryption_key)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)
}

#[cfg(test)]
pub(super) fn wrap_with_kek_bytes(
    key_encryption_key_bytes: &[u8; 32],
    file_id: &FileId,
    plaintext_bytes: &[u8; 32],
) -> Result<WrappedFileKey, AuthenticationError> {
    let key_encryption_key = key_encryption_key_from_array(key_encryption_key_bytes);
    let file_key = file_key_from_array(plaintext_bytes);
    wrap_file_key(&file_key, file_id, &key_encryption_key)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)
}

#[cfg(test)]
pub(super) fn unwrap_with_kek_bytes(
    wrapped: &WrappedFileKey,
    file_id: &FileId,
    key_encryption_key_bytes: &[u8; 32],
) -> Result<FileKey, AuthenticationError> {
    let key_encryption_key = key_encryption_key_from_array(key_encryption_key_bytes);
    unwrap_file_key(wrapped, file_id, &key_encryption_key)
        .map_err(|_| AuthenticationError::InvalidCredentials)
}

/// Parses an English BIP-39 phrase and maps failures to auth errors.
pub(super) fn parse_mnemonic(phrase: &str) -> Result<Mnemonic, AuthenticationError> {
    Mnemonic::parse_in(Language::English, phrase)
        .map_err(|_| AuthenticationError::InvalidRecoveryPhrase)
}

/// Canonicalizes a mnemonic into the required space-delimited word form.
pub(super) fn canonicalize_phrase(mnemonic: &Mnemonic) -> Zeroizing<String> {
    Zeroizing::new(mnemonic.words().collect::<Vec<_>>().join(" "))
}

/// Derives a recovery key from phrase bytes and slot-local Argon2 parameters.
pub(super) fn derive_recovery_key_into(
    phrase_canonical_bytes: &[u8],
    salt: &[u8; 32],
    parameters: &Argon2Params,
    output: &mut [u8; 32],
) -> Result<(), AuthenticationError> {
    derive_master_key_into(phrase_canonical_bytes, None, salt, parameters, output)
}

/// Verifies credentials by unwrapping the persisted identity key with fresh keys.
///
/// `identity_file_id` must be the `FileId` used when the identity key was
/// originally wrapped (typically `FileId::new(*vault_id.as_bytes())`).
pub(super) async fn verify_credentials_via_identity_row(
    vault_db_path: &Path,
    sqlcipher_key: SqlcipherKey,
    key_encryption_key: KeyEncryptionKey,
    identity_file_id: FileId,
) -> Result<(), AuthenticationError> {
    let vault_db_path = vault_db_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(), AuthenticationError> {
        let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key)?;
        let wrapped_blob: Vec<u8> = conn
            .query_row(
                "SELECT wrapped_private_key FROM vault_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        let wrapped_array: [u8; 72] = wrapped_blob
            .try_into()
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
        let wrapped = WrappedFileKey::new(wrapped_array);
        unwrap_file_key(&wrapped, &identity_file_id, &key_encryption_key)
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        Ok(())
    })
    .await
    .map_err(|_| AuthenticationError::VaultHeaderInvalid)?
}

/// Resolves what to do with the recovery slot during a rekey ceremony.
pub(super) enum RecoverySlotAction {
    /// Slot exists and the phrase was verified — rewrap it under the new master key.
    KeepAndRewrap(RecoveryKey),
    /// Slot exists but no phrase was supplied — the caller must clear all slots.
    Remove,
    /// No recovery slots exist — nothing to do.
    NoSlots,
}

/// Inspects the vault header's recovery slots and validates any supplied phrase,
/// returning a [`RecoverySlotAction`] that drives the caller's post-rekey header update.
pub(super) fn resolve_recovery_slot_action(
    vault_header: &VaultHeader,
    recovery_phrase: Option<&[u8]>,
    vault_id: &VaultId,
) -> Result<RecoverySlotAction, AuthenticationError> {
    if vault_header.recovery_slots.is_empty() {
        return Ok(RecoverySlotAction::NoSlots);
    }
    match recovery_phrase {
        None => Ok(RecoverySlotAction::Remove),
        Some(phrase) => {
            let phrase_str = std::str::from_utf8(phrase)
                .map_err(|_| AuthenticationError::InvalidRecoveryPhrase)?;
            let mnemonic = parse_mnemonic(phrase_str)?;
            let canonical = canonicalize_phrase(&mnemonic);
            let slot_index = vault_header
                .recovery_slots
                .iter()
                .position(|slot| slot.method == "bip39")
                .ok_or(AuthenticationError::NoRecoverySlot)?;
            let slot = &vault_header.recovery_slots[slot_index];
            let slot_salt = decode_base64_32(&slot.argon2_salt)?;
            let slot_params = argon2_parameters_from_json(&slot.argon2_params);
            let wrapped_bytes = decode_base64_72(&slot.wrapped_master_key)?;
            let wrapped = WrappedMasterKey::new(wrapped_bytes);
            let mut recovery_key_bytes: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
            derive_recovery_key_into(
                canonical.as_bytes(),
                &slot_salt,
                &slot_params,
                &mut recovery_key_bytes,
            )?;
            let recovery_key = recovery_key_from_array(&recovery_key_bytes);
            drop(recovery_key_bytes);
            match unwrap_master_key_from_recovery(&wrapped, &recovery_key, vault_id) {
                Ok(_master_key) => Ok(RecoverySlotAction::KeepAndRewrap(recovery_key)),
                Err(_) => Err(AuthenticationError::InvalidCredentials),
            }
        }
    }
}

/// A change of the vault on this computer that failed: new keys, or a vault that was fetched.
pub(super) struct VaultChangeFailure {
    pub(super) error: AuthenticationError,
    /// The vault certainly has its old keys, so what was made for the new ones can be removed.
    pub(super) nothing_changed: bool,
}

impl From<VaultChangeFailure> for AuthenticationError {
    fn from(failure: VaultChangeFailure) -> Self {
        failure.error
    }
}

impl From<AuthenticationError> for VaultChangeFailure {
    /// For errors from before the database is touched.
    fn from(error: AuthenticationError) -> Self {
        Self {
            error,
            nothing_changed: true,
        }
    }
}

/// Gives the vault its new keys: the database and the header saved on this computer.
///
/// `replaced_salts` has the salt of the current keys, and others that the vault may not know yet.
/// The vault remembers them, see [`crate::storage::cloud::folder_check`].
///
/// The vault can be opened wherever this stops, see [`local_header`].
pub(super) async fn change_vault_keys(
    vault_db_path: &Path,
    current_keys: &SessionKeys,
    new_keys: &SessionKeys,
    replaced_salts: &[String],
    new_header: &VaultHeader,
    vault_id: &VaultId,
) -> Result<(), VaultChangeFailure> {
    // Checked before the new header is saved: if the current header doesn't fit the database, the
    // one that does may be waiting from an earlier change, and saving would replace it.
    refuse_other_keys(vault_db_path, current_keys).await?;
    let header_path = local_header::header_path_for(vault_db_path)?;
    local_header::save_next_header(&header_path, new_header).await?;

    let current_kek = key_encryption_key_from_array(current_keys.key_encryption_key.expose());
    let current_sqlcipher = SqlcipherKey::from_slice(current_keys.sqlcipher_key.expose());
    let new_kek = key_encryption_key_from_array(new_keys.key_encryption_key.expose());
    let new_sqlcipher = SqlcipherKey::from_slice(new_keys.sqlcipher_key.expose());
    let vault_id_bytes = *vault_id.as_bytes();
    let replaced_salts = replaced_salts.to_vec();
    let database_path = vault_db_path.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        let result = open_sqlcipher(&database_path, &current_sqlcipher).and_then(|conn| {
            rekey_vault_db(
                conn,
                &current_kek,
                &new_kek,
                &new_sqlcipher,
                &replaced_salts,
                vault_id_bytes,
            )
        });
        // SQLCipher doesn't report a commit that failed, so only the file itself can tell.
        if crate::storage::sqlcipher::open_sqlcipher(&database_path, &new_sqlcipher).is_ok() {
            return Ok(());
        }
        Err(VaultChangeFailure {
            error: result
                .err()
                .unwrap_or(AuthenticationError::VaultHeaderInvalid),
            nothing_changed: crate::storage::sqlcipher::open_sqlcipher(
                &database_path,
                &current_sqlcipher,
            )
            .is_ok(),
        })
    })
    .await
    .unwrap_or(Err(VaultChangeFailure {
        error: AuthenticationError::VaultHeaderInvalid,
        nothing_changed: false,
    }));

    match &result {
        Ok(()) => {
            if let Err(error) = local_header::use_next_header(&header_path).await {
                tracing::warn!(
                    ?error,
                    "Failed to put the new vault header in place; the next unlock tries again"
                );
            }
        }
        Err(failure) if failure.nothing_changed => {
            local_header::remove_other_headers(&header_path, &new_header.vault_id).await;
        }
        Err(_) => {}
    }
    result
}

/// Fails if the vault's database has other keys than these.
///
/// # Errors
/// - [`AuthenticationError::InvalidCredentials`] — it has other keys.
/// - [`AuthenticationError::VaultFilesInUse`] — it can't be opened now, which says nothing about its keys.
pub(super) async fn refuse_other_keys(
    vault_db_path: &Path,
    keys: &SessionKeys,
) -> Result<(), AuthenticationError> {
    let vault_db_path = vault_db_path.to_path_buf();
    let sqlcipher_key = SqlcipherKey::from_slice(keys.sqlcipher_key.expose());
    let opened = tokio::task::spawn_blocking(move || {
        crate::storage::sqlcipher::open_sqlcipher(&vault_db_path, &sqlcipher_key).map(drop)
    })
    .await
    .map_err(|_| AuthenticationError::VaultFilesInUse)?;
    opened.map_err(|error| {
        tracing::warn!(?error, "Can't open the vault's database");
        match error {
            StorageError::Io(_) => AuthenticationError::VaultFilesInUse,
            _ => AuthenticationError::InvalidCredentials,
        }
    })
}

/// Sends the header and the manifest backup with the new keys to the cloud.
///
/// The keys are already changed on this computer, so a failed upload is not an error. The vault has
/// noted that the cloud needs the new keys, and the next sync repairs it. The same goes for keys from
/// another device in the cloud: they are left alone, and the next sync tells the user.
///
/// Returns whether the cloud has the new keys, so the user can be asked to sync if it doesn't.
pub(super) async fn upload_changed_keys(
    vault_header: &VaultHeader,
    vault_db_path: &Path,
    session_manager: &SessionManager,
    cloud_transport: &dyn TransportProvider,
    vault_id: &VaultId,
) -> bool {
    let cloud_has_new_keys = cloud_transport.is_configured()
        && try_upload_changed_keys(
            vault_header,
            vault_db_path,
            session_manager,
            cloud_transport,
            vault_id,
        )
        .await;
    if cloud_has_new_keys {
        note_cloud_keys(session_manager, true).await;
        if let Some(store) = session_manager.get_metadata_store().await {
            remove_next_manifests(cloud_transport, vault_header, &store).await;
            remove_old_lists(cloud_transport).await;
        }
    }
    cloud_has_new_keys
}

/// Uploads the header and the manifest backup, and returns whether both worked.
///
/// Wherever it stops, the copy in the cloud opens with the old or the new password, see
/// [`crate::storage::cloud::key_upload`].
async fn try_upload_changed_keys(
    vault_header: &VaultHeader,
    vault_db_path: &Path,
    session_manager: &SessionManager,
    cloud_transport: &dyn TransportProvider,
    vault_id: &VaultId,
) -> bool {
    let (Ok(staging_dir), Ok(manifest_key), Ok(sqlcipher_key), Some(store)) = (
        staging::staging_directory().await,
        session_manager
            .with_manifest_key(|key| ManifestKey::from_secret_box(secret_box_from_array(key)))
            .await,
        session_manager
            .with_sqlcipher_key(SqlcipherKey::from_slice)
            .await,
        session_manager.get_metadata_store().await,
    ) else {
        tracing::warn!("Could not prepare the upload of the new keys; next sync will repair");
        return false;
    };
    if let Err(error) = check_storage_folder(cloud_transport, session_manager, vault_header).await {
        tracing::warn!(
            error = %error,
            "The new keys may not be sent to the cloud; next sync tries again"
        );
        return false;
    }
    let vault_to_send = VaultToSend {
        vault_db_path,
        sqlcipher_key: &sqlcipher_key,
        manifest_key: &manifest_key,
        vault_id,
        vault_header,
        staging_dir: &staging_dir,
    };
    if let Err(error) = vault_to_send.replace_keys(cloud_transport, &store).await {
        tracing::warn!(
            ?error,
            "Failed to upload the vault header with the new keys; next sync will repair"
        );
        return false;
    }
    match vault_to_send.send_manifest(cloud_transport).await {
        Ok(checksum) => {
            remember_seen_manifest(&store, &checksum).await;
            true
        }
        Err(error) => {
            tracing::warn!(
                ?error,
                "Failed to upload the manifest backup with the new keys; next sync will repair"
            );
            false
        }
    }
}

/// Notes in the vault whether the cloud still needs the new keys.
pub(super) async fn note_cloud_keys(session_manager: &SessionManager, cloud_has_new_keys: bool) {
    let Some(store) = session_manager.get_metadata_store().await else {
        return;
    };
    let value = if cloud_has_new_keys { "0" } else { "1" };
    if let Err(error) = store
        .set_meta(PENDING_POST_RECOVERY_PUSH_META_KEY, value)
        .await
    {
        tracing::warn!(?error, "Failed to note whether the cloud has the new keys");
    }
}

/// Encrypts all file keys and the identity key again and gives the database its new key, as one
/// change: after a crash the database has either all the old keys or all the new ones.
///
/// SQLCipher doesn't report a commit that failed, so check the result by opening the database.
/// Called from inside `spawn_blocking`.
fn rekey_vault_db(
    conn: Connection,
    current_kek: &KeyEncryptionKey,
    new_kek: &KeyEncryptionKey,
    new_sqlcipher: &SqlcipherKey,
    replaced_salts: &[String],
    vault_id_bytes: [u8; 16],
) -> Result<(), AuthenticationError> {
    conn.execute_batch("BEGIN IMMEDIATE;")
        .map_err(|_| AuthenticationError::InvalidCredentials)?;
    let transaction_result = (|| -> Result<(), AuthenticationError> {
        {
            let mut stmt = conn
                .prepare(
                    "SELECT node_id, file_key_wrapped FROM nodes WHERE file_key_wrapped IS NOT NULL AND node_id IS NOT NULL",
                )
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            let rows: Vec<(String, Vec<u8>)> = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|_| AuthenticationError::InvalidCredentials)?
                .collect::<Result<_, _>>()
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            for (node_id, wrapped_blob) in rows {
                let file_id = FileId::from_uuid(
                    Uuid::parse_str(&node_id)
                        .map_err(|_| AuthenticationError::InvalidCredentials)?,
                );
                let wrapped_array: [u8; 72] = wrapped_blob
                    .try_into()
                    .map_err(|_| AuthenticationError::InvalidCredentials)?;
                let wrapped = WrappedFileKey::new(wrapped_array);
                let file_key = unwrap_file_key(&wrapped, &file_id, current_kek)
                    .map_err(|_| AuthenticationError::InvalidCredentials)?;
                let rewrapped = wrap_file_key(&file_key, &file_id, new_kek)
                    .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
                conn.execute(
                    "UPDATE nodes SET file_key_wrapped = ? WHERE node_id = ?",
                    params![rewrapped.as_bytes().to_vec(), node_id],
                )
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            }
        }
        // Epoch-packed files are encrypted with a per-epoch-blob key wrapped under
        // the KEK (AAD = epoch_blob_id), stored in `epoch_blobs.file_key_wrapped`.
        // These must be re-wrapped on rekey too; otherwise epoch-packed files
        // become undecryptable after recovery or password change (the old-KEK
        // wrapping can no longer be unwrapped, surfacing as a chunk-decrypt
        // failure). A row that cannot be unwrapped with the current KEK is
        // tolerated (skipped with a warning) so a legacy vault re-keyed before
        // this fix existed can still complete recovery and open the rest of its
        // files rather than aborting the whole rekey.
        {
            let mut stmt = conn
                .prepare("SELECT epoch_blob_id, file_key_wrapped FROM epoch_blobs")
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            let rows: Vec<(String, Vec<u8>)> = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|_| AuthenticationError::InvalidCredentials)?
                .collect::<Result<_, _>>()
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            for (epoch_blob_id, wrapped_blob) in rows {
                let Ok(epoch_uuid) = Uuid::parse_str(&epoch_blob_id) else {
                    tracing::warn!("skipping epoch blob with invalid id during rekey");
                    continue;
                };
                let file_id = FileId::from_uuid(epoch_uuid);
                let Ok(wrapped_array) = <[u8; 72]>::try_from(wrapped_blob) else {
                    tracing::warn!(%epoch_blob_id, "skipping epoch blob with malformed wrapped key during rekey");
                    continue;
                };
                let wrapped = WrappedFileKey::new(wrapped_array);
                let file_key = match unwrap_file_key(&wrapped, &file_id, current_kek) {
                    Ok(key) => key,
                    Err(_) => {
                        tracing::warn!(
                            %epoch_blob_id,
                            "epoch blob key could not be unwrapped with current KEK during rekey; leaving as-is (legacy stranded key)"
                        );
                        continue;
                    }
                };
                let rewrapped = wrap_file_key(&file_key, &file_id, new_kek)
                    .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
                conn.execute(
                    "UPDATE epoch_blobs SET file_key_wrapped = ? WHERE epoch_blob_id = ?",
                    params![rewrapped.as_bytes().to_vec(), epoch_blob_id],
                )
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            }
        }
        let identity_file_id = FileId::new(vault_id_bytes);
        let identity_wrapped: Option<Vec<u8>> = conn
            .query_row(
                "SELECT wrapped_private_key FROM vault_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        if let Some(wrapped_blob) = identity_wrapped {
            let wrapped_array: [u8; 72] = wrapped_blob
                .try_into()
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            let wrapped = WrappedFileKey::new(wrapped_array);
            let file_key = unwrap_file_key(&wrapped, &identity_file_id, current_kek)
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            let rewrapped = wrap_file_key(&file_key, &identity_file_id, new_kek)
                .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
            conn.execute(
                "UPDATE vault_identity SET wrapped_private_key = ? WHERE id = 1",
                params![rewrapped.as_bytes().to_vec()],
            )
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        }
        note_key_change(&conn, replaced_salts)
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        Ok(())
    })();
    match transaction_result {
        // `sqlite3_rekey` joins the open transaction and commits it, so there is no `COMMIT` here.
        Ok(()) => rekey_sqlcipher(&conn, new_sqlcipher),
        Err(error) => {
            if let Err(rb) = conn.execute_batch("ROLLBACK;") {
                tracing::warn!(
                    ?rb,
                    "rollback failed during vault rekey; connection will be dropped"
                );
            }
            Err(error)
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::auth::Tier;
    use crate::auth::ceremonies::test_support::*;

    #[tokio::test]
    async fn test_is_inside_sees_through_links_and_spelling() {
        let temp = temp_dir();
        let [folder, elsewhere, namesake] =
            ["vaults", "elsewhere", "vaults-2"].map(|name| temp.path().join(name));
        for directory in [&folder, &elsewhere, &namesake] {
            std::fs::create_dir(directory).unwrap();
        }
        let link_to_folder = elsewhere.join("link");
        link_folder(&link_to_folder, &folder);
        let link_to_elsewhere = folder.join("link");
        link_folder(&link_to_elsewhere, &elsewhere);

        let mut inside = vec![
            folder.clone(),
            folder.join("missing").join("arx-runa.key"),
            link_to_folder.join("arx-runa.key"),
            // This path is gone when the folder moves.
            link_to_elsewhere.join("arx-runa.key"),
        ];
        if cfg!(windows) {
            inside.push(folder.to_str().unwrap().to_uppercase().into());
        }
        for path in inside {
            assert!(is_inside(&path, &folder).await, "{path:?}");
        }
        for path in [&elsewhere, &namesake, &temp.path().join("missing")] {
            assert!(
                !is_inside(&path.join("arx-runa.key"), &folder).await,
                "{path:?}"
            );
        }
        assert!(!is_inside(&elsewhere, &temp.path().join("missing")).await);
    }

    /// Virus scanners open new files. The user typed the right password or phrase then.
    #[tokio::test]
    async fn test_change_vault_keys_while_the_database_is_in_use_does_not_blame_the_login() {
        const NOTHING: u32 = 0;
        let vault = create_vault_on_disk(Tier::One).await;
        vault.session.lock().await;
        let header = vault.saved_header();
        let keys = SessionKeys::derive(
            TEST_PASSWORD,
            None,
            &decode_base64_32(&header.argon2_salt).unwrap(),
            &argon2_parameters_from_json(&header.argon2_params),
        )
        .unwrap();
        let _scanner = hold_open(&vault.vault_db_path, NOTHING);

        let result = change_vault_keys(
            &vault.vault_db_path,
            &keys,
            &keys,
            &[],
            &header,
            &vault.vault_id,
        )
        .await;

        let failure = result.err().map(AuthenticationError::from);
        assert!(
            matches!(failure, Some(AuthenticationError::VaultFilesInUse)),
            "{failure:?}"
        );
    }
}
