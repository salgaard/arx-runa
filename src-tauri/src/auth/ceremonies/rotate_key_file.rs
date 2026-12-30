use rand::Rng;
use zeroize::Zeroizing;

use super::helpers::*;
use super::types::RotateKeyFileRequest;
use crate::auth::TransportProvider;
use crate::auth::error::AuthenticationError;
use crate::auth::kdf::derive_master_key_into;
use crate::auth::session::{SessionKeys, VaultHandle};
use crate::auth::staging;
use crate::crypto::{VaultId, wrap_master_key_for_recovery};
use crate::storage::cloud::vault_header::VaultHeader;

/// Rotates the Tier 2 USB key file, re-wrapping all stored keys under a new
/// master key derived from the current password + new key file.
///
/// Only permitted for Tier 2 vaults; Tier 1 returns
/// [`AuthenticationError::VaultHeaderInvalid`].
///
/// The new header is also saved next to the database. A failed upload is not an error: the key
/// file is changed on this computer, and the next sync updates the cloud.
pub async fn rotate_key_file(
    request: RotateKeyFileRequest<'_>,
    vault: &VaultHandle,
    cloud_transport: &dyn TransportProvider,
    vault_header: &mut VaultHeader,
    vault_id: &VaultId,
) -> Result<bool, AuthenticationError> {
    if vault_header.tier != 2 {
        return Err(AuthenticationError::VaultHeaderInvalid);
    }
    check_place_for_new_key_file(&request.target_new_key_file_path).await?;
    // Everything that uses the keys is in `run` or `finish`, so that a lock waits until they are gone.
    let preparation = vault.run(async |vault| {
        check_storage_before_key_change(cloud_transport, vault, vault_header).await?;
        let parent = request
            .target_new_key_file_path
            .parent()
            .ok_or(AuthenticationError::VaultHeaderInvalid)?;
        if !tokio::fs::try_exists(parent)
            .await
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?
        {
            return Err(AuthenticationError::VaultHeaderInvalid);
        }

        let current_salt = decode_base64_32(&vault_header.argon2_salt)?;
        let current_params = argon2_parameters_from_json(&vault_header.argon2_params);
        let resolved_argon2_params = resolve_existing_vault_argon2(
            &current_params,
            &request.argon2_params,
            request.argon2_migration_intent,
        )?;

        let current_key_file: Zeroizing<[u8; 32]> = {
            let bytes = request
                .current_key_source
                .read_key()
                .map_err(|_| AuthenticationError::InvalidCredentials)?;
            let mut buffer: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
            buffer.copy_from_slice(bytes.as_slice());
            buffer
        };

        let mut current_master_key: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            request.password_bytes,
            Some(&current_key_file),
            &current_salt,
            &current_params,
            &mut current_master_key,
        )?;
        let current_session_keys = SessionKeys::from_master_key_bytes(&current_master_key)?;
        vault.hold_back_lock_for(&current_session_keys);
        drop(current_master_key);

        let mut new_key_file: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        rand::rng().fill_bytes(new_key_file.as_mut_slice());
        let new_key_file_blake3 = hex::encode(blake3::hash(new_key_file.as_slice()).as_bytes());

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
            request.password_bytes,
            Some(&new_key_file),
            &new_salt,
            &resolved_argon2_params,
            &mut new_master_key,
        )?;
        let new_session_keys = SessionKeys::from_master_key_bytes(&new_master_key)?;
        vault.hold_back_lock_for(&new_session_keys);

        let mut new_header = vault_header.clone();
        new_header.argon2_salt = encode_base64(new_salt.as_slice());
        new_header.argon2_params = argon2_parameters_to_json(&resolved_argon2_params);
        new_header.key_file_blake3 = Some(new_key_file_blake3);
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
        Ok::<_, AuthenticationError>((
            current_session_keys,
            new_session_keys,
            new_header,
            new_key_file,
        ))
    });
    let (current_session_keys, new_session_keys, new_header, new_key_file) = preparation.await??;

    let change = vault.finish(async |vault| {
        // Together with the change, so that a lock before it leaves no key file that opens nothing. The drive has just
        // answered, and these are 32 bytes, so a lock can wait for it.
        staging::write_owner_only_new(&request.target_new_key_file_path, new_key_file.as_slice())
            .await?;
        if let Err(failure) = change_vault_keys(
            vault.database_path(),
            &current_session_keys,
            &new_session_keys,
            std::slice::from_ref(&vault_header.argon2_salt),
            &new_header,
            vault_id,
        )
        .await
        {
            if failure.nothing_changed {
                remove_file_if_exists(&request.target_new_key_file_path).await;
            }
            return Err(failure.into());
        }
        *vault_header = new_header;
        vault
            .replace_keys(new_session_keys, (&*vault_header).into())
            .await
    });
    change.await??;
    drop(current_session_keys);
    let cloud_has_new_keys =
        send_changed_keys(vault, vault_header, cloud_transport, vault_id).await;

    drop(new_key_file);

    Ok(cloud_has_new_keys)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::test_support::*;
    use super::*;
    use async_trait::async_trait;
    use bip39::{Language, Mnemonic};
    use rusqlite::params;
    use zeroize::Zeroizing;

    use crate::auth::error::AuthenticationError;
    use crate::auth::kdf::derive_master_key_into;
    use crate::auth::key_source::MockKeySource;
    use crate::auth::session::SessionKeys;
    use crate::auth::{SetupRecoveryRequest, setup_recovery};
    use crate::crypto::{
        FileId, RecoveryKey, SqlcipherKey, WrappedMasterKey, unwrap_master_key_from_recovery,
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
            _: u64,
        ) -> Result<(), CloudTransportError> {
            Err(CloudTransportError::NotFound)
        }

        async fn delete_for_good(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn move_to_trash(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn look_up(
            &self,
            _: &[String],
        ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
            Ok(HashMap::new())
        }

        async fn list_blobs(
            &self,
            _remote_prefix: &str,
        ) -> Result<Vec<String>, CloudTransportError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_preserves_x25519_public_key_bytes() {
        let mut vault = create_tier_two_vault().await;
        let old_key_source = MockKeySource::new(
            std::fs::read(&vault.key_file_path)
                .expect("key file must exist")
                .try_into()
                .expect("key file must be 32 bytes"),
        );

        let old_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let old_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut old_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        let old_key_file = std::fs::read(&vault.key_file_path).unwrap();
        let old_key_file_arr: [u8; 32] = old_key_file.as_slice().try_into().unwrap();
        let old_key_file_z: Zeroizing<[u8; 32]> = Zeroizing::new(old_key_file_arr);
        derive_master_key_into(
            TEST_PASSWORD,
            Some(&old_key_file_z),
            &old_salt,
            &old_params,
            &mut old_master,
        )
        .unwrap();
        let old_keys = SessionKeys::from_master_key_bytes(&old_master).unwrap();
        let old_sqlcipher: [u8; 32] = *old_keys.sqlcipher_key.expose();

        let vault_db_path = vault.vault_db_path.clone();
        let old_public_key: Vec<u8> = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&old_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.query_row(
                "SELECT public_key FROM vault_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await
        .unwrap();

        let new_key_file_path = vault._temp.path().join("new-key.bin");
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_key_source,
            target_new_key_file_path: new_key_file_path.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("rotate_key_file must succeed");

        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let new_key_file = std::fs::read(&new_key_file_path).unwrap();
        let new_key_file_arr: [u8; 32] = new_key_file.as_slice().try_into().unwrap();
        let new_key_file_z: Zeroizing<[u8; 32]> = Zeroizing::new(new_key_file_arr);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            Some(&new_key_file_z),
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let new_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let new_sqlcipher: [u8; 32] = *new_keys.sqlcipher_key.expose();

        let vault_db_path = vault.vault_db_path.clone();
        let new_public_key: Vec<u8> = tokio::task::spawn_blocking(move || {
            let sqlcipher_key = SqlcipherKey::from_slice(&new_sqlcipher);
            let conn = open_sqlcipher(&vault_db_path, &sqlcipher_key).unwrap();
            conn.query_row(
                "SELECT public_key FROM vault_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await
        .unwrap();
        assert_eq!(old_public_key, new_public_key);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_updates_key_file_blake3_in_header() {
        let mut vault = create_tier_two_vault().await;
        let old_blake3 = vault.header.key_file_blake3.clone();
        let old_bytes: [u8; 32] = std::fs::read(&vault.key_file_path)
            .unwrap()
            .try_into()
            .unwrap();
        let old_source = MockKeySource::new(old_bytes);
        let new_key_file_path = vault._temp.path().join("rotated.bin");
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_source,
            target_new_key_file_path: new_key_file_path.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("rotate must succeed");
        let new_bytes = std::fs::read(&new_key_file_path).unwrap();
        let expected = hex::encode(blake3::hash(&new_bytes).as_bytes());
        assert_eq!(
            vault.header.key_file_blake3.as_deref(),
            Some(expected.as_str())
        );
        assert_ne!(vault.header.key_file_blake3, old_blake3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_with_recovery_slot_re_wraps_slot_and_phrase_still_unlocks() {
        let mut vault = create_tier_two_vault().await;

        let setup_request = SetupRecoveryRequest {
            current_password_bytes: TEST_PASSWORD,
            current_key_source: Some(&MockKeySource::new(
                std::fs::read(&vault.key_file_path)
                    .unwrap()
                    .try_into()
                    .unwrap(),
            )),
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let phrase = setup_recovery(
            setup_request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("setup_recovery must succeed");
        let phrase_string = phrase.as_str().to_string();

        let old_bytes: [u8; 32] = std::fs::read(&vault.key_file_path)
            .unwrap()
            .try_into()
            .unwrap();
        let old_source = MockKeySource::new(old_bytes);
        let new_path = vault._temp.path().join("rotated.bin");
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_source,
            target_new_key_file_path: new_path,
            recovery_phrase: Some(phrase_string.as_bytes()),
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("rotate must succeed");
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
        let _recovered = unwrap_master_key_from_recovery(&wrapped, &recovery_key, &vault.vault_id)
            .expect("phrase must unlock new master key after rotate");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_leaves_another_vaults_folder_alone() {
        let mut vault = create_tier_two_vault().await;
        let other_vault_id = put_another_vault_in(&vault.cloud, &vault.header).await;
        let old_salt = vault.header.argon2_salt.clone();
        let old_key_file: [u8; 32] = std::fs::read(&vault.key_file_path)
            .unwrap()
            .try_into()
            .unwrap();
        let new_path = vault._temp.path().join("rotated-in-a-taken-folder.bin");

        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &MockKeySource::new(old_key_file),
            target_new_key_file_path: new_path.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;

        assert!(result.is_err(), "the new key file must be refused");
        assert_eq!(vault.header.argon2_salt, old_salt);
        assert!(!new_path.exists());
        assert_eq!(vault_id_in(&vault.cloud).await, Some(other_vault_id));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_with_invalid_recovery_phrase_does_not_leave_new_key_file() {
        let mut vault = create_tier_two_vault().await;

        let setup_request = SetupRecoveryRequest {
            current_password_bytes: TEST_PASSWORD,
            current_key_source: Some(&MockKeySource::new(
                std::fs::read(&vault.key_file_path)
                    .expect("key file must exist")
                    .try_into()
                    .expect("key file must be 32 bytes"),
            )),
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let _phrase = setup_recovery(
            setup_request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("setup_recovery must succeed");

        let old_bytes: [u8; 32] = std::fs::read(&vault.key_file_path)
            .unwrap()
            .try_into()
            .unwrap();
        let old_source = MockKeySource::new(old_bytes);
        let new_path = vault
            ._temp
            .path()
            .join("rotated-invalid-recovery-phrase.bin");
        let wrong_phrase = Mnemonic::from_entropy_in(Language::English, &[0u8; 32])
            .expect("mnemonic generation must succeed")
            .to_string();
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_source,
            target_new_key_file_path: new_path.clone(),
            recovery_phrase: Some(wrong_phrase.as_bytes()),
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
        assert!(!new_path.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_rejects_tier_one_vault() {
        let mut vault = create_tier_one_vault().await;
        let source = MockKeySource::new([0xAAu8; 32]);
        let new_path = vault._temp.path().join("rotate.bin");
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &source,
            target_new_key_file_path: new_path,
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_rejects_existing_target_path_without_overwrite() {
        let mut vault = create_tier_two_vault().await;
        let old_source = MockKeySource::new(
            std::fs::read(&vault.key_file_path)
                .expect("key file must exist")
                .try_into()
                .expect("key file must be 32 bytes"),
        );
        let existing_target = vault._temp.path().join("existing-target.bin");
        let existing_content = b"preserve-existing-target";
        std::fs::write(&existing_target, existing_content)
            .expect("seed target file must be written");

        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_source,
            target_new_key_file_path: existing_target.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(matches!(
            result,
            Err(AuthenticationError::KeyFileAlreadyExists)
        ));
        let preserved = std::fs::read(&existing_target).expect("target file must remain readable");
        assert_eq!(preserved, existing_content);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_to_a_place_among_the_vaults_changes_nothing() {
        let vault = create_vault_on_disk(crate::auth::Tier::Two).await;
        let mut header = vault.saved_header();
        let source = crate::auth::FileKeySource::new(vault.key_file_path.clone().unwrap());
        let target = vault.directory.join("new.key");
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &source,
            target_new_key_file_path: target.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };

        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut header,
            &vault.vault_id,
        )
        .await;

        assert!(
            matches!(result, Err(AuthenticationError::NewKeyFileInVaultsFolder)),
            "got: {result:?}"
        );
        assert!(!target.exists());
        vault.session.lock().await;
        vault
            .unlock(TEST_PASSWORD, vault.key_file_path.clone())
            .await
            .expect("the old key file must still fit");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_upload_failure_succeeds_and_notes_that_the_cloud_is_behind() {
        let mut vault = create_tier_two_vault().await;
        let failing_cloud = UploadFailCloudTransport;
        let old_salt = vault.header.argon2_salt.clone();

        let old_key_bytes: [u8; 32] = std::fs::read(&vault.key_file_path)
            .expect("key file must exist")
            .try_into()
            .expect("key file must be 32 bytes");
        let old_source = MockKeySource::new(old_key_bytes);
        let new_key_file_path = vault._temp.path().join("rotated-upload-fail.bin");

        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_source,
            target_new_key_file_path: new_key_file_path.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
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

        let new_key_file: [u8; 32] = std::fs::read(&new_key_file_path)
            .expect("new key file must persist after local success")
            .try_into()
            .expect("new key file must be 32 bytes");
        let new_key_file_z: Zeroizing<[u8; 32]> = Zeroizing::new(new_key_file);
        let new_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            Some(&new_key_file_z),
            &new_salt,
            &new_params,
            &mut new_master,
        )
        .unwrap();
        let expected_keys = SessionKeys::from_master_key_bytes(&new_master).unwrap();
        let expected_sqlcipher: [u8; 32] = *expected_keys.sqlcipher_key.expose();
        let session_sqlcipher = vault
            .session
            .with_sqlcipher_key(|key| *key)
            .await
            .expect("session must remain active with rotated keys");
        assert_eq!(session_sqlcipher, expected_sqlcipher);
        assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(true));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_ignores_nodes_row_with_null_node_id_during_rewrap() {
        let mut vault = create_tier_two_vault().await;

        let current_salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
        let current_params = argon2_parameters_from_json(&vault.header.argon2_params);
        let current_key_file = std::fs::read(&vault.key_file_path).unwrap();
        let current_key_file_arr: [u8; 32] = current_key_file.as_slice().try_into().unwrap();
        let current_key_file_z: Zeroizing<[u8; 32]> = Zeroizing::new(current_key_file_arr);
        let mut current_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_PASSWORD,
            Some(&current_key_file_z),
            &current_salt,
            &current_params,
            &mut current_master,
        )
        .unwrap();
        let current_keys = SessionKeys::from_master_key_bytes(&current_master).unwrap();
        let current_kek = Zeroizing::new(*current_keys.key_encryption_key.expose());
        let current_sqlcipher = Zeroizing::new(*current_keys.sqlcipher_key.expose());

        let wrapped =
            wrap_with_kek_bytes(&current_kek, &FileId::new([0u8; 16]), &[0x44u8; 32]).unwrap();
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

        let old_source = MockKeySource::new(current_key_file_arr);
        let request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &old_source,
            target_new_key_file_path: vault._temp.path().join("rotated-null-row.bin"),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        let result = rotate_key_file(
            request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_rotate_key_file_preserves_trusted_non_default_argon2_without_migration() {
        let mut vault = create_tier_two_vault().await;

        let initial_old_key: [u8; 32] = std::fs::read(&vault.key_file_path)
            .expect("initial key file must exist")
            .try_into()
            .expect("initial key file must be 32 bytes");
        let initial_source = MockKeySource::new(initial_old_key);
        let first_target = vault._temp.path().join("rotated-migrate.bin");
        let migrate_request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &initial_source,
            target_new_key_file_path: first_target.clone(),
            recovery_phrase: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::MigrateToRequested,
        };
        rotate_key_file(
            migrate_request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("explicit migration during rotate must succeed");
        assert_eq!(
            argon2_parameters_from_json(&vault.header.argon2_params),
            test_parameters()
        );

        let first_rotated_key: [u8; 32] = std::fs::read(&first_target)
            .expect("first rotated key file must exist")
            .try_into()
            .expect("first rotated key file must be 32 bytes");
        let second_source = MockKeySource::new(first_rotated_key);
        let second_target = vault._temp.path().join("rotated-preserve.bin");
        let preserve_request = RotateKeyFileRequest {
            password_bytes: TEST_PASSWORD,
            current_key_source: &second_source,
            target_new_key_file_path: second_target,
            recovery_phrase: None,
            argon2_params: crate::auth::Argon2Params::DEFAULT,
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
        };
        rotate_key_file(
            preserve_request,
            &vault.session.vault().unwrap(),
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("preserve mode rotate must succeed");
        assert_eq!(
            argon2_parameters_from_json(&vault.header.argon2_params),
            test_parameters()
        );
    }
}
