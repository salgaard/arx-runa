use rand::Rng;
use zeroize::Zeroizing;

use super::helpers::*;
use super::types::ChangePasswordRequest;
use crate::auth::TransportProvider;
use crate::auth::error::AuthenticationError;
use crate::auth::kdf::derive_master_key_into;
use crate::auth::session::{SessionKeys, SessionManager};
use crate::crypto::{VaultId, wrap_master_key_for_recovery};
use crate::storage::cloud::vault_header::VaultHeader;

/// Changes the user's password by re-wrapping all stored keys under a new
/// master key and rekeying the SQLCipher database.
///
/// The new header is also saved next to the database. A failed upload is not an error: the
/// password is changed on this computer, and the next sync updates the cloud.
///
/// The active session is swapped via [`SessionManager::swap_active_session`].
///
/// # Errors
/// - [`AuthenticationError::SessionNotActive`] if no session is active.
/// - [`AuthenticationError::InvalidCredentials`] if the current credentials
///   do not unwrap the vault identity row, or a re-wrap step fails.
/// - [`AuthenticationError::InvalidRecoveryPhrase`] if a recovery phrase is
///   supplied but fails the BIP-39 checksum.
pub async fn change_password(
    request: ChangePasswordRequest<'_>,
    session_manager: &SessionManager,
    cloud_transport: &dyn TransportProvider,
    vault_header: &mut VaultHeader,
    vault_id: &VaultId,
) -> Result<bool, AuthenticationError> {
    let _operation_guard = session_manager.begin_operation()?;

    if session_manager.state().await != crate::auth::LifecycleState::Active {
        return Err(AuthenticationError::SessionNotActive);
    }
    check_storage_before_key_change(cloud_transport, session_manager, vault_header).await?;

    let current_salt = decode_base64_32(&vault_header.argon2_salt)?;
    let current_params = argon2_parameters_from_json(&vault_header.argon2_params);
    let resolved_argon2_params = resolve_existing_vault_argon2(
        &current_params,
        &request.argon2_params,
        request.argon2_migration_intent,
    )?;

    let current_key_file_bytes: Option<Zeroizing<[u8; 32]>> =
        match (vault_header.tier, request.current_key_source) {
            (1, _) => None,
            (2, Some(source)) => {
                let bytes = source
                    .read_key()
                    .map_err(|_| AuthenticationError::InvalidCredentials)?;
                let mut buffer: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
                buffer.copy_from_slice(bytes.as_slice());
                Some(buffer)
            }
            _ => return Err(AuthenticationError::InvalidCredentials),
        };

    let mut current_master_key: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(
        request.current_password_bytes,
        current_key_file_bytes.as_deref(),
        &current_salt,
        &current_params,
        &mut current_master_key,
    )?;
    let current_session_keys = SessionKeys::from_master_key_bytes(&current_master_key)?;
    drop(current_master_key);

    let (will_remove_slots, recovery_key_for_rewrap) =
        match resolve_recovery_slot_action(vault_header, request.recovery_phrase, vault_id)? {
            RecoverySlotAction::KeepAndRewrap(key) => (false, Some(key)),
            RecoverySlotAction::Remove => (true, None),
            RecoverySlotAction::NoSlots => (false, None),
        };

    let mut new_salt: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(new_salt.as_mut_slice());
    let mut new_master_key: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(
        request.new_password_bytes,
        current_key_file_bytes.as_deref(),
        &new_salt,
        &resolved_argon2_params,
        &mut new_master_key,
    )?;
    let new_session_keys = SessionKeys::from_master_key_bytes(&new_master_key)?;

    let mut new_header = vault_header.clone();
    new_header.argon2_salt = encode_base64(new_salt.as_slice());
    new_header.argon2_params = argon2_parameters_to_json(&resolved_argon2_params);
    if will_remove_slots {
        new_header.recovery_slots.clear();
    } else if let Some(recovery_key) = recovery_key_for_rewrap.as_ref() {
        let master_key = master_key_from_array(&new_master_key);
        let rewrapped = wrap_master_key_for_recovery(&master_key, recovery_key, vault_id)
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
        drop(master_key);
        if let Some(slot) = new_header
            .recovery_slots
            .iter_mut()
            .find(|slot| slot.method == "bip39")
        {
            slot.wrapped_master_key = encode_base64(rewrapped.as_bytes());
        }
    }
    drop(recovery_key_for_rewrap);
    drop(new_master_key);

    change_vault_keys(
        &request.vault_db_path,
        &current_session_keys,
        &new_session_keys,
        std::slice::from_ref(&vault_header.argon2_salt),
        &new_header,
        vault_id,
    )
    .await?;
    drop(current_session_keys);
    *vault_header = new_header;

    session_manager
        .swap_active_session(new_session_keys, vault_id.to_uuid().to_string())
        .await?;
    let cloud_has_new_keys = upload_changed_keys(
        vault_header,
        &request.vault_db_path,
        session_manager,
        cloud_transport,
        vault_id,
    )
    .await;

    drop(new_salt);
    drop(current_key_file_bytes);

    Ok(cloud_has_new_keys)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use async_trait::async_trait;
    use rusqlite::params;
    use zeroize::Zeroizing;

    use crate::auth::error::AuthenticationError;
    use crate::auth::kdf::derive_master_key_into;
    use crate::auth::session::SessionKeys;
    use crate::crypto::{
        FileId, RecoveryKey, SqlcipherKey, WrappedFileKey, WrappedMasterKey,
        unwrap_master_key_from_recovery,
    };
    use crate::storage::cloud::CloudTransport;
    use crate::storage::cloud::CloudTransportError;

    #[derive(Debug, Default)]
    struct UploadFailCloudTransport;

    #[async_trait]
    impl CloudTransport for UploadFailCloudTransport {
        async fn upload_blob(
            &self,
            _local_path: &std::path::Path,
            _remote_path: &str,
        ) -> Result<(), CloudTransportError> {
            Err(CloudTransportError::Other(
                "forced upload failure".to_string(),
            ))
        }

        async fn download_blob(
            &self,
            _remote_path: &str,
            _local_path: &std::path::Path,
        ) -> Result<(), CloudTransportError> {
            Err(CloudTransportError::NotFound)
        }

        async fn delete_for_good(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn move_to_trash(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn list_blobs(
            &self,
            _remote_prefix: &str,
        ) -> Result<Vec<String>, CloudTransportError> {
            Ok(Vec::new())
        }
    }

    /// Local-only transport: reports `is_configured() == false` and fails every
    /// upload. Used to prove the ceremony skips cloud uploads for local-only
    /// vaults rather than aborting after the rekey.
    #[derive(Debug, Default)]
    struct LocalOnlyCloudTransport;

    #[async_trait]
    impl CloudTransport for LocalOnlyCloudTransport {
        async fn upload_blob(
            &self,
            _local_path: &std::path::Path,
            _remote_path: &str,
        ) -> Result<(), CloudTransportError> {
            Err(CloudTransportError::Other(
                "local-only: no transport".to_string(),
            ))
        }

        async fn download_blob(
            &self,
            _remote_path: &str,
            _local_path: &std::path::Path,
        ) -> Result<(), CloudTransportError> {
            Err(CloudTransportError::NotFound)
        }

        async fn delete_for_good(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn move_to_trash(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn list_blobs(
            &self,
            _remote_prefix: &str,
        ) -> Result<Vec<String>, CloudTransportError> {
            Ok(Vec::new())
        }

        fn is_configured(&self) -> bool {
            false
        }
    }

    /// Regression: changing the password on a local-only vault must succeed even
    /// though every cloud upload would fail — the ceremony skips uploads when the
    /// transport is unconfigured. Without the `is_configured()` gate the fatal
    /// header upload aborts after the rekey, stranding the on-disk header.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_local_only_vault_succeeds_without_cloud_upload() {
        let mut vault = create_tier_one_vault().await;
        let local_only = LocalOnlyCloudTransport;

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &local_only,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password on a local-only vault must succeed without cloud upload");

        // The re-keyed DB must open with the new-password-derived sqlcipher key.
        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let new_sqlcipher: [u8; 32] = *new_keys.sqlcipher_key.expose();
        let vault_db_path = vault.vault_db_path.clone();
        let opens = tokio::task::spawn_blocking(move || {
            let key = SqlcipherKey::from_slice(&new_sqlcipher);
            open_sqlcipher(&vault_db_path, &key).is_ok()
        })
        .await
        .unwrap();
        assert!(
            opens,
            "DB must open with new-password key after local-only change"
        );
    }

    /// Dropping the old keys, and closing the database, must not unlock the memory of the new ones.
    /// Nothing asks macOS, because it has no simple way to tell if a page is locked.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_new_keys_stay_locked_in_memory() {
        use crate::memory::platform::is_locked;

        let mut vault = create_tier_one_vault().await;
        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &LocalOnlyCloudTransport,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .unwrap();

        let session = &vault.session;
        let locked = [
            session
                .with_key_encryption_key(|key| is_locked(key.as_ptr()))
                .await
                .unwrap(),
            session
                .with_sqlcipher_key(|key| is_locked(key.as_ptr()))
                .await
                .unwrap(),
            session
                .with_manifest_key(|key| is_locked(key.as_ptr()))
                .await
                .unwrap(),
        ];
        assert_eq!(
            locked, [true; 3],
            "key encryption, SQLCipher and manifest key"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_old_kek_cannot_unwrap_file_keys_after_change() {
        let mut vault = create_tier_one_vault().await;

        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut old_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            None,
            &current_salt,
            &current_params,
            &mut old_master,
        )
        .unwrap();
        let old_keys = SessionKeys::from_master_key_bytes(&old_master).unwrap();
        let old_kek = Zeroizing::new(*old_keys.key_encryption_key.expose());
        let old_sqlcipher = Zeroizing::new(*old_keys.sqlcipher_key.expose());

        let file_key_plain = [0xCDu8; 32];
        let node_id = "00000000-0000-0000-0000-000000000001";
        let node_file_id =
            FileId::from_uuid(uuid::Uuid::parse_str(node_id).expect("uuid must parse"));
        let wrapped = wrap_with_kek_bytes(&old_kek, &node_file_id, &file_key_plain).unwrap();
        let vault_db_path = vault.vault_db_path.clone();
        let wrapped_vec = wrapped.as_bytes().to_vec();
        tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&old_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.execute(
                "INSERT INTO nodes (node_id, parent_id, node_type, name, created_at, modified_at, size_bytes, file_key_wrapped) VALUES (?, NULL, 'file', 'fixture', 0, 0, 0, ?)",
                params![node_id, wrapped_vec],
            )
            .unwrap();
        })
        .await
        .unwrap();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password must succeed");

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let new_sqlcipher: [u8; 32] = *new_keys.sqlcipher_key.expose();

        let vault_db_path = vault.vault_db_path.clone();
        let row_blob: Vec<u8> = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&new_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.query_row(
                "SELECT file_key_wrapped FROM nodes WHERE node_id = ?",
                params!["00000000-0000-0000-0000-000000000001"],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await
        .unwrap();
        let wrapped_array: [u8; 72] = row_blob.try_into().unwrap();
        let wrapped_after = WrappedFileKey::new(wrapped_array);
        let unwrap_result = unwrap_with_kek_bytes(&wrapped_after, &node_file_id, &old_kek);
        assert!(matches!(
            unwrap_result,
            Err(AuthenticationError::InvalidCredentials)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_new_kek_can_unwrap_file_keys_after_change() {
        let mut vault = create_tier_one_vault().await;

        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut current_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            None,
            &current_salt,
            &current_params,
            &mut current_master,
        )
        .unwrap();
        let current_keys = SessionKeys::from_master_key_bytes(&current_master).unwrap();
        let current_kek = Zeroizing::new(*current_keys.key_encryption_key.expose());
        let current_sqlcipher = Zeroizing::new(*current_keys.sqlcipher_key.expose());

        let file_key_plain = [0x77u8; 32];
        let node_id = "00000000-0000-0000-0000-000000000002";
        let node_file_id =
            FileId::from_uuid(uuid::Uuid::parse_str(node_id).expect("uuid must parse"));
        let wrapped = wrap_with_kek_bytes(&current_kek, &node_file_id, &file_key_plain).unwrap();
        let vault_db_path = vault.vault_db_path.clone();
        let wrapped_vec = wrapped.as_bytes().to_vec();
        tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&current_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.execute(
                "INSERT INTO nodes (node_id, parent_id, node_type, name, created_at, modified_at, size_bytes, file_key_wrapped) VALUES (?, NULL, 'file', 'fixture', 0, 0, 0, ?)",
                params![node_id, wrapped_vec],
            )
            .unwrap();
        })
        .await
        .unwrap();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password must succeed");

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let new_kek = Zeroizing::new(*new_keys.key_encryption_key.expose());
        let new_sqlcipher = Zeroizing::new(*new_keys.sqlcipher_key.expose());

        let vault_db_path = vault.vault_db_path.clone();
        let row_blob: Vec<u8> = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&new_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.query_row(
                "SELECT file_key_wrapped FROM nodes WHERE node_id = ?",
                params!["00000000-0000-0000-0000-000000000002"],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await
        .unwrap();
        let wrapped_array: [u8; 72] = row_blob.try_into().unwrap();
        let recovered =
            unwrap_with_kek_bytes(&WrappedFileKey::new(wrapped_array), &node_file_id, &new_kek)
                .expect("unwrap with new kek must succeed");
        assert_eq!(*recovered.expose(), file_key_plain);
    }

    /// Regression: epoch-blob keys (`epoch_blobs.file_key_wrapped`) must also be
    /// re-wrapped on password change, or epoch-packed files become undecryptable
    /// after a rekey. The key is AEAD-bound to `epoch_blob_id`.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_new_kek_can_unwrap_epoch_blob_keys_after_change() {
        let mut vault = create_tier_one_vault().await;

        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut current_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            None,
            &current_salt,
            &current_params,
            &mut current_master,
        )
        .unwrap();
        let current_keys = SessionKeys::from_master_key_bytes(&current_master).unwrap();
        let current_kek = Zeroizing::new(*current_keys.key_encryption_key.expose());
        let current_sqlcipher = Zeroizing::new(*current_keys.sqlcipher_key.expose());

        let epoch_key_plain = [0x5Au8; 32];
        let epoch_blob_id = "00000000-0000-0000-0000-0000000000ee";
        let epoch_file_id =
            FileId::from_uuid(uuid::Uuid::parse_str(epoch_blob_id).expect("uuid must parse"));
        let wrapped = wrap_with_kek_bytes(&current_kek, &epoch_file_id, &epoch_key_plain).unwrap();
        let vault_db_path = vault.vault_db_path.clone();
        let wrapped_vec = wrapped.as_bytes().to_vec();
        tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&current_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.execute(
                "INSERT INTO epoch_blobs (epoch_blob_id, blob_name, file_key_wrapped, size_padded, blake3_checksum) VALUES (?, ?, ?, 4194304, X'00')",
                params![epoch_blob_id, "11111111-1111-4111-8111-111111111111", wrapped_vec],
            )
            .unwrap();
        })
        .await
        .unwrap();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password must succeed");

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let new_kek = Zeroizing::new(*new_keys.key_encryption_key.expose());
        let new_sqlcipher = Zeroizing::new(*new_keys.sqlcipher_key.expose());

        let vault_db_path = vault.vault_db_path.clone();
        let row_blob: Vec<u8> = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&new_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.query_row(
                "SELECT file_key_wrapped FROM epoch_blobs WHERE epoch_blob_id = ?",
                params!["00000000-0000-0000-0000-0000000000ee"],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await
        .unwrap();
        let wrapped_array: [u8; 72] = row_blob.try_into().unwrap();
        let recovered = unwrap_with_kek_bytes(
            &WrappedFileKey::new(wrapped_array),
            &epoch_file_id,
            &new_kek,
        )
        .expect("epoch blob key must unwrap with new kek after change_password");
        assert_eq!(*recovered.expose(), epoch_key_plain);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_sqlcipher_opens_with_new_key_and_rejects_old_key() {
        let mut vault = create_tier_one_vault().await;
        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut old_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            None,
            &current_salt,
            &current_params,
            &mut old_master,
        )
        .unwrap();
        let old_keys = SessionKeys::from_master_key_bytes(&old_master).unwrap();
        let old_sqlcipher: [u8; 32] = *old_keys.sqlcipher_key.expose();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password must succeed");

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let new_sqlcipher: [u8; 32] = *new_keys.sqlcipher_key.expose();

        let vault_db_path_for_new = vault.vault_db_path.clone();
        let opens_with_new = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&new_sqlcipher);
            open_sqlcipher(&vault_db_path_for_new, &sqlcipher_key).is_ok()
        })
        .await
        .unwrap();
        assert!(opens_with_new);

        let vault_db_path_for_old = vault.vault_db_path.clone();
        let opens_with_old = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&old_sqlcipher);
            match open_sqlcipher(&vault_db_path_for_old, &sqlcipher_key) {
                Ok(conn) => conn
                    .query_row("SELECT id FROM vault_identity WHERE id = 1", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .is_ok(),
                Err(_) => false,
            }
        })
        .await
        .unwrap();
        assert!(!opens_with_old);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_with_recovery_slot_re_wraps_slot_and_phrase_still_unlocks() {
        let mut vault = create_tier_one_vault().await;
        let phrase = add_recovery_slot_and_return_phrase(&mut vault).await;
        let phrase_string: String = phrase.as_str().to_string();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: Some(phrase_string.as_bytes()),
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password with recovery must succeed");
        assert_eq!(vault.header.recovery_slots.len(), 1);

        let slot = &vault.header.recovery_slots[0];
        let slot_salt = decode_base64_32(&slot.argon2_salt).unwrap();
        let slot_params = argon2_parameters_from_json(&slot.argon2_params);
        let wrapped = WrappedMasterKey::new(decode_base64_72(&slot.wrapped_master_key).unwrap());

        let mut recovery_key_bytes: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_recovery_key_into(
            phrase_string.as_bytes(),
            &slot_salt,
            &slot_params,
            &mut recovery_key_bytes,
        )
        .unwrap();
        let recovery_key = RecoveryKey::from_bytes(*recovery_key_bytes);
        let recovered = unwrap_master_key_from_recovery(&wrapped, &recovery_key, &vault.vault_id)
            .expect("unwrap with phrase must succeed after password change");

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        assert_eq!(recovered.expose(), &*new_master);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_without_recovery_phrase_clears_recovery_slots() {
        let mut vault = create_tier_one_vault().await;
        let _phrase = add_recovery_slot_and_return_phrase(&mut vault).await;
        assert_eq!(vault.header.recovery_slots.len(), 1);

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("change_password without recovery must succeed");
        assert!(vault.header.recovery_slots.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_failure_inside_rewrap_transaction_rolls_back_to_old_state() {
        let mut vault = create_tier_one_vault().await;
        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut old_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            None,
            &current_salt,
            &current_params,
            &mut old_master,
        )
        .unwrap();
        let old_keys = SessionKeys::from_master_key_bytes(&old_master).unwrap();
        let old_sqlcipher: [u8; 32] = *old_keys.sqlcipher_key.expose();

        let bad_wrapped = vec![0u8; 72];
        let vault_db_path = vault.vault_db_path.clone();
        let bad_wrapped_for_insert = bad_wrapped.clone();
        let node_id = "00000000-0000-0000-0000-000000000003";
        tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&old_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.execute(
                "INSERT INTO nodes (node_id, parent_id, node_type, name, created_at, modified_at, size_bytes, file_key_wrapped) VALUES (?, NULL, 'file', 'fixture', 0, 0, 0, ?)",
                params![node_id, bad_wrapped_for_insert],
            )
            .unwrap();
        })
        .await
        .unwrap();

        let header_before = vault.header.clone();
        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        let result = change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(result.is_err());

        let vault_db_path = vault.vault_db_path.clone();
        let row_blob: Vec<u8> = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&old_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.query_row(
                "SELECT file_key_wrapped FROM nodes WHERE node_id = ?",
                params!["00000000-0000-0000-0000-000000000003"],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await
        .unwrap();
        assert_eq!(row_blob, bad_wrapped);
        assert_eq!(vault.header.argon2_salt, header_before.argon2_salt);
    }

    /// Stopping after the database has its new key would lock the user out, so both problems
    /// must be found before that.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_changes_nothing_if_the_folder_is_taken_or_unreachable() {
        for folder_is_taken in [true, false] {
            let mut vault = create_tier_one_vault().await;
            let old_salt = vault.header.argon2_salt.clone();
            let old_keys = derive_vault_keys_tier_one(&vault);
            let expected_vault_id = if folder_is_taken {
                put_another_vault_in(&vault.cloud, &vault.header).await
            } else {
                vault
                    .cloud
                    .inject_failure(
                        super::super::VAULT_HEADER_BLOB_NAME,
                        crate::storage::cloud::mock::CloudTransportErrorKind::Timeout,
                    )
                    .await;
                vault.header.vault_id.clone()
            };

            let request = ChangePasswordRequest {
                current_password_bytes: TEST_PASSWORD,
                new_password_bytes: TEST_NEW_PASSWORD,
                current_key_source: None,
                recovery_phrase: None,
                argon2_params: test_parameters(),
                argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
                vault_db_path: vault.vault_db_path.clone(),
            };
            let result = change_password(
                request,
                &vault.session,
                &vault.cloud,
                &mut vault.header,
                &vault.vault_id,
            )
            .await;

            assert!(result.is_err(), "the password change must be refused");
            assert_eq!(vault.header.argon2_salt, old_salt);
            crate::storage::SqlCipherMetadataStore::open(
                &vault.vault_db_path,
                &old_keys.sqlcipher_key,
            )
            .await
            .expect("the vault must still open with the old password");
            assert_eq!(vault_id_in(&vault.cloud).await, Some(expected_vault_id));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_upload_failure_succeeds_and_notes_that_the_cloud_is_behind() {
        let mut vault = create_tier_one_vault().await;
        let failing_cloud = UploadFailCloudTransport;
        let old_salt = vault.header.argon2_salt.clone();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        let result = change_password(
            request,
            &vault.session,
            &failing_cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(
            matches!(result, Ok(false)),
            "a failed upload is not an error, but must be reported: {result:?}"
        );
        assert_ne!(vault.header.argon2_salt, old_salt);

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let expected_sqlcipher: [u8; 32] = *new_keys.sqlcipher_key.expose();
        let session_sqlcipher = vault
            .session
            .with_sqlcipher_key(|key| *key)
            .await
            .expect("session must remain active with rotated keys");
        assert_eq!(session_sqlcipher, expected_sqlcipher);
        assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(true));
    }

    /// SQLCipher reports success when the last step, the commit, is blocked. The file keys must
    /// then be the old ones too, because they are useless without the key that encrypts them.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_with_a_blocked_commit_fails_and_keeps_all_old_keys() {
        let mut vault = create_tier_one_vault().await;
        let header_before = vault.header.clone();
        let old_keys = derive_vault_keys_tier_one(&vault);
        let reader = crate::storage::sqlcipher::open_sqlcipher(
            &vault.vault_db_path,
            &SqlcipherKey::from_slice(&old_keys.sqlcipher_key),
        )
        .expect("the vault must open");
        reader.execute_batch("BEGIN;").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))
            .unwrap();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        let result = change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        drop(reader);

        assert!(result.is_err(), "the password can't be changed now");
        assert_eq!(vault.header, header_before);
        verify_credentials_via_identity_row(
            &vault.vault_db_path,
            SqlcipherKey::from_slice(&old_keys.sqlcipher_key),
            key_encryption_key_from_array(&old_keys.key_encryption_key),
            FileId::new(*vault.vault_id.as_bytes()),
        )
        .await
        .expect("the old password must open the database and the keys in it");
        assert!(
            !vault._temp.path().join("vault-header-next.json").exists(),
            "the unused header must be removed"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_ignores_nodes_row_with_null_node_id_during_rewrap() {
        let mut vault = create_tier_one_vault().await;

        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut current_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            None,
            &current_salt,
            &current_params,
            &mut current_master,
        )
        .unwrap();
        let current_keys = SessionKeys::from_master_key_bytes(&current_master).unwrap();
        let current_kek = Zeroizing::new(*current_keys.key_encryption_key.expose());
        let current_sqlcipher = Zeroizing::new(*current_keys.sqlcipher_key.expose());

        let wrapped =
            wrap_with_kek_bytes(&current_kek, &FileId::new([0u8; 16]), &[0x33u8; 32]).unwrap();
        let wrapped_vec = wrapped.as_bytes().to_vec();
        let vault_db_path = vault.vault_db_path.clone();
        tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&current_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.execute(
                "INSERT INTO nodes (node_id, parent_id, node_type, name, created_at, modified_at, size_bytes, file_key_wrapped) VALUES (NULL, NULL, 'file', 'malformed', 0, 0, 0, ?)",
                params![wrapped_vec],
            )
            .unwrap();
        })
        .await
        .unwrap();

        let request = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        let result = change_password(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_change_password_requires_explicit_migration_to_change_argon2_params() {
        let mut vault = create_tier_one_vault().await;

        let migrate_to_non_default = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::MigrateToRequested,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            migrate_to_non_default,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("explicit migration to non-default params must succeed");
        assert_eq!(
            argon2_parameters_from_json(&vault.header.argon2_params),
            test_parameters()
        );

        let preserve_request = ChangePasswordRequest {
            current_password_bytes: TEST_NEW_PASSWORD,
            new_password_bytes: TEST_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: crate::auth::Argon2Params::DEFAULT,
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            preserve_request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("preserve mode must not block change-password");
        assert_eq!(
            argon2_parameters_from_json(&vault.header.argon2_params),
            test_parameters()
        );

        let migrate_back_to_default = ChangePasswordRequest {
            current_password_bytes: TEST_PASSWORD,
            new_password_bytes: TEST_NEW_PASSWORD,
            current_key_source: None,
            recovery_phrase: None,
            argon2_params: crate::auth::Argon2Params::DEFAULT,
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::MigrateToRequested,
            vault_db_path: vault.vault_db_path.clone(),
        };
        change_password(
            migrate_back_to_default,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("explicit migration back to defaults must succeed");
        assert_eq!(
            argon2_parameters_from_json(&vault.header.argon2_params),
            crate::auth::Argon2Params::DEFAULT
        );
    }
}
