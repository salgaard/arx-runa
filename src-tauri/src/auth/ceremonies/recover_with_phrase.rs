use rand::Rng;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::helpers::*;
use super::types::RecoverWithPhraseRequest;
use crate::auth::TransportProvider;
use crate::auth::error::AuthenticationError;
use crate::auth::kdf::derive_master_key_into;
use crate::auth::session::{SessionKeys, SessionManager};
use crate::auth::{local_header, staging};
use crate::crypto::{
    RecoveryKey, SqlcipherKey, VaultId, WrappedMasterKey, unwrap_master_key_from_recovery,
    wrap_master_key_for_recovery,
};
use crate::storage;
use crate::storage::SqlCipherMetadataStore;
use crate::storage::cloud::PENDING_POST_RECOVERY_PUSH_META_KEY;
use crate::storage::cloud::upload_vault_header;
use crate::storage::cloud::vault_header::{VaultHeader, VaultHeaderTrustPolicy};
use crate::storage::cloud::{
    ManifestBackupSyncError, download_manifest_backup, download_vault_header,
    upload_manifest_backup,
};
use crate::storage::metadata_store::MetadataStore;

#[cfg(test)]
use super::VAULT_HEADER_BLOB_NAME;

/// Unlocks a vault using a BIP-39 recovery phrase, re-keys it to the supplied
/// new credentials, uploads the updated vault header, and installs the session.
///
/// The returned [`VaultHeader`] reflects the post-rekey state (new argon2 salt,
/// new params, updated recovery slot). It is already saved next to the database.
pub async fn recover_with_phrase(
    request: RecoverWithPhraseRequest<'_>,
    session_manager: &SessionManager,
    cloud_transport: &dyn TransportProvider,
) -> Result<(VaultId, VaultHeader), AuthenticationError> {
    let install_reservation = session_manager.reserve_session_install().await?;

    let phrase_str = std::str::from_utf8(request.phrase)
        .map_err(|_| AuthenticationError::InvalidRecoveryPhrase)?;
    let mnemonic = parse_mnemonic(phrase_str)?;
    let canonical = canonicalize_phrase(&mnemonic);

    let db_exists = tokio::fs::try_exists(&request.vault_db_path)
        .await
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;

    let staging_dir = staging::staging_directory().await?;

    // Use the caller-supplied local header when available; otherwise download
    // from cloud. Cloud download requires an active transport (not possible in
    // the pre-auth recovery flow from LoginPage).
    let mut header = match request.vault_header {
        Some(h) => h,
        None => {
            precheck_recovery_destination(&request.vault_db_path).await?;
            download_vault_header(
                cloud_transport,
                &staging_dir,
                VaultHeaderTrustPolicy::Bootstrap,
            )
            .await
            .map_err(map_vault_header_sync_error)?
        }
    };
    let vault_uuid =
        Uuid::parse_str(&header.vault_id).map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    let vault_id = VaultId::from_uuid(vault_uuid);

    if header.recovery_slots.is_empty() {
        return Err(AuthenticationError::NoRecoverySlot);
    }

    // Tier 2 vaults get a new key file; Tier 1 has no key file.
    let new_key_file_path = match header.tier {
        1 => None,
        2 => {
            let path = request
                .new_key_file_path
                .as_deref()
                .ok_or(AuthenticationError::VaultHeaderInvalid)?;
            refuse_existing_key_file(path).await?;
            Some(path)
        }
        _ => return Err(AuthenticationError::VaultHeaderInvalid),
    };

    let mut opened = open_recovery_slot(&header, &canonical, &vault_id);
    if db_exists {
        // An interrupted key change can leave the header that fits the database under another name.
        let header_path = local_header::header_path_for(&request.vault_db_path)?;
        let others = local_header::find_other_headers(&header_path, &header).await;
        if !others.is_empty() && !fits_database(&opened, &request.vault_db_path).await {
            for other in others {
                let other_opened = open_recovery_slot(&other.header, &canonical, &vault_id);
                if fits_database(&other_opened, &request.vault_db_path).await {
                    local_header::adopt_header(&header_path, &other).await?;
                    header = other.header;
                    opened = other_opened;
                    break;
                }
            }
        }
    }
    let OpenedRecoverySlot {
        session_keys: original_session_keys,
        recovery_key,
    } = opened?;
    let manifest_key_bytes = Zeroizing::new(*original_session_keys.manifest_key.expose());
    let original_sqlcipher_key =
        SqlcipherKey::from_slice(original_session_keys.sqlcipher_key.expose());

    let storage_staging_dir = storage::staging::default_staging_directory()
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    storage::staging::ensure_staging_directory(&storage_staging_dir)
        .await
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;

    // Skip cloud download when a local DB copy already exists (local recovery
    // path). The existing DB will be re-keyed in place below.
    if !db_exists {
        download_manifest_backup(
            cloud_transport,
            &storage_staging_dir,
            &manifest_key_bytes,
            &vault_id,
            &request.vault_db_path,
            &original_sqlcipher_key,
        )
        .await
        .map_err(map_manifest_backup_sync_error)?;
    }

    // Resolve argon2 params for the new primary slot.
    let resolved_argon2_params = {
        let current_params = argon2_parameters_from_json(&header.argon2_params);
        resolve_existing_vault_argon2(
            &current_params,
            &request.argon2_params,
            request.argon2_migration_intent,
        )?
    };

    let new_key_file_bytes: Option<Zeroizing<[u8; 32]>> = match new_key_file_path {
        None => None,
        Some(path) => {
            let mut key_file: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
            rand::rng().fill_bytes(key_file.as_mut_slice());
            if let Err(error) = staging::write_owner_only_new(path, key_file.as_slice()).await {
                // Only a database that this recovery downloaded: another one may have files that
                // are nowhere else.
                if !db_exists {
                    remove_file_if_exists(&request.vault_db_path).await;
                }
                return Err(error);
            }
            Some(key_file)
        }
    };

    let mut new_salt: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(new_salt.as_mut_slice());
    let mut new_master_key: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(
        request.new_password_bytes,
        new_key_file_bytes.as_deref(),
        &new_salt,
        &resolved_argon2_params,
        &mut new_master_key,
    )?;
    let new_session_keys = SessionKeys::from_master_key_bytes(&new_master_key)?;

    // Update vault header with new credentials.
    header.argon2_salt = encode_base64(new_salt.as_slice());
    header.argon2_params = argon2_parameters_to_json(&resolved_argon2_params);
    if let Some(key_file) = new_key_file_bytes.as_ref() {
        header.key_file_blake3 = Some(hex::encode(blake3::hash(key_file.as_slice()).as_bytes()));
    }

    // Re-wrap recovery slot under new master key so the phrase stays valid.
    let new_master_key_typed = master_key_from_array(&new_master_key);
    let rewrapped = wrap_master_key_for_recovery(&new_master_key_typed, &recovery_key, &vault_id)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    drop(new_master_key_typed);
    if let Some(slot) = header
        .recovery_slots
        .iter_mut()
        .find(|slot| slot.method == "bip39")
    {
        slot.wrapped_master_key = encode_base64(rewrapped.as_bytes());
    }
    drop(recovery_key);
    drop(new_master_key);

    if let Err(failure) = change_vault_keys(
        &request.vault_db_path,
        &original_session_keys,
        &new_session_keys,
        &header,
        &vault_id,
    )
    .await
    {
        if failure.nothing_changed
            && let Some(path) = new_key_file_path
        {
            remove_file_if_exists(path).await;
        }
        return Err(failure.into());
    }
    drop(original_session_keys);

    // Best-effort cloud upload: when transport is unavailable (e.g. NoOp during
    // local recovery), warn and continue. The next sync will push it to cloud.
    let mut cloud_repair_complete = true;
    if let Err(error) = upload_vault_header(&header, cloud_transport, &staging_dir).await {
        tracing::warn!(
            ?error,
            "Failed to upload rekeyed vault header to cloud after phrase recovery; will sync later"
        );
        cloud_repair_complete = false;
    }

    // Re-upload manifest backup under the new manifest key. Without this,
    // push_vault would fail to decrypt the stale cloud manifest (still
    // encrypted with the old key) when checking the snapshot counter.
    {
        let new_manifest_key_bytes = Zeroizing::new(*new_session_keys.manifest_key.expose());
        let new_sqlcipher_for_upload =
            SqlcipherKey::from_slice(new_session_keys.sqlcipher_key.expose());
        if let Err(error) = upload_manifest_backup(
            &request.vault_db_path,
            &new_sqlcipher_for_upload,
            &new_manifest_key_bytes,
            &vault_id,
            cloud_transport,
            &storage_staging_dir,
        )
        .await
        {
            tracing::warn!(
                ?error,
                "Failed to upload re-keyed manifest backup after phrase recovery; next sync will repair"
            );
            cloud_repair_complete = false;
        }
    }

    // Record whether the cloud still needs the re-keyed snapshot. When the
    // in-ceremony uploads could not reach a live transport (pre-auth recovery
    // runs against NoOpCloudTransport), flag the vault so the first post-login
    // sync re-pushes manifest/header/blobs under the new key. Until then a file
    // read can surface a decryption error against the stale cloud snapshot.
    {
        let sqlcipher_key_bytes = Zeroizing::new(*new_session_keys.sqlcipher_key.expose());
        let flag_value = if cloud_repair_complete { "0" } else { "1" };
        match SqlCipherMetadataStore::open(&request.vault_db_path, &sqlcipher_key_bytes).await {
            Ok(flag_store) => {
                let result = flag_store
                    .set_meta(PENDING_POST_RECOVERY_PUSH_META_KEY, flag_value)
                    .await;
                drop(flag_store);
                if let Err(error) = result {
                    tracing::warn!(?error, "Failed to record post-recovery push flag");
                }
            }
            Err(error) => {
                tracing::warn!(
                    ?error,
                    "Failed to open vault DB to record post-recovery push flag"
                );
            }
        }
    }

    session_manager
        .finalize_session_install(
            install_reservation,
            new_session_keys,
            vault_id.to_uuid().to_string(),
            &request.vault_db_path,
        )
        .await?;

    drop(new_salt);
    drop(new_key_file_bytes);

    Ok((vault_id, header))
}

/// What a recovery phrase gives access to.
struct OpenedRecoverySlot {
    /// The keys from before the recovery.
    session_keys: SessionKeys,
    /// Encrypts the new master key, so the phrase keeps working.
    recovery_key: RecoveryKey,
}

/// Opens the header's recovery slot with the phrase.
fn open_recovery_slot(
    header: &VaultHeader,
    canonical_phrase: &str,
    vault_id: &VaultId,
) -> Result<OpenedRecoverySlot, AuthenticationError> {
    let mut has_supported_recovery_slot = false;
    for slot in header.recovery_slots.iter() {
        if slot.method != "bip39" {
            continue;
        }
        has_supported_recovery_slot = true;
        let slot_salt = decode_base64_32(&slot.argon2_salt)?;
        let slot_params = argon2_parameters_from_json(&slot.argon2_params);
        let wrapped = WrappedMasterKey::new(decode_base64_72(&slot.wrapped_master_key)?);

        let mut recovery_key_bytes: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_recovery_key_into(
            canonical_phrase.as_bytes(),
            &slot_salt,
            &slot_params,
            &mut recovery_key_bytes,
        )?;
        let recovery_key = recovery_key_from_array(&recovery_key_bytes);
        drop(recovery_key_bytes);
        if let Ok(master_key) = unwrap_master_key_from_recovery(&wrapped, &recovery_key, vault_id) {
            let mut master_key_bytes: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
            master_key.with_exposed(|exposed| master_key_bytes.copy_from_slice(exposed));
            return Ok(OpenedRecoverySlot {
                session_keys: SessionKeys::from_master_key_bytes(&master_key_bytes)?,
                recovery_key,
            });
        }
    }
    if has_supported_recovery_slot {
        Err(AuthenticationError::InvalidCredentials)
    } else {
        Err(AuthenticationError::NoRecoverySlot)
    }
}

/// Returns whether the phrase opened the slot, and its keys open the database.
async fn fits_database(
    opened: &Result<OpenedRecoverySlot, AuthenticationError>,
    vault_db_path: &std::path::Path,
) -> bool {
    match opened {
        Ok(slot) => database_opens_with(vault_db_path, &slot.session_keys).await,
        Err(_) => false,
    }
}

/// Maps manifest-backup sync failures into ceremony-visible auth errors.
fn map_manifest_backup_sync_error(error: ManifestBackupSyncError) -> AuthenticationError {
    match error {
        ManifestBackupSyncError::CryptoFailed | ManifestBackupSyncError::IntegrityCheckFailed => {
            AuthenticationError::InvalidCredentials
        }
        ManifestBackupSyncError::Transport(_)
        | ManifestBackupSyncError::StagingIo(_)
        | ManifestBackupSyncError::Vacuum(_)
        | ManifestBackupSyncError::ExportRead(_)
        | ManifestBackupSyncError::DbPersistIo(_) => AuthenticationError::VaultHeaderInvalid,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use base64::Engine;
    use bip39::{Language, Mnemonic};
    use uuid::Uuid;
    use zeroize::Zeroizing;

    use crate::auth::error::AuthenticationError;
    use crate::auth::kdf::derive_master_key_into;
    use crate::auth::session::SessionKeys;
    use crate::auth::{
        Argon2MigrationIntent, Argon2Params, CreateVaultRequest, SetupRecoveryRequest, Tier,
        create_vault, setup_recovery,
    };
    use crate::crypto::{RecoveryKey, VaultId, WrappedMasterKey, unwrap_master_key_from_recovery};
    use crate::storage::cloud::CloudTransport;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
    use crate::storage::cloud::vault_header::VaultHeader;

    /// Builds a [`RecoverWithPhraseRequest`] with default new-credential fields
    /// (Tier 1, `TEST_NEW_PASSWORD`, no key file).
    fn phrase_request<'a>(
        phrase: &'a str,
        vault_db_path: std::path::PathBuf,
    ) -> RecoverWithPhraseRequest<'a> {
        RecoverWithPhraseRequest {
            phrase: phrase.as_bytes(),
            vault_db_path,
            new_password_bytes: TEST_NEW_PASSWORD,
            new_key_file_path: None,
            argon2_params: Argon2Params::DEFAULT,
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_header: None,
        }
    }

    async fn create_tier_one_vault_with_default_params() -> TierOneVault {
        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault-default-params.db");
        let cloud = MockCloudTransport::new();
        let session = test_session_manager();
        let request = CreateVaultRequest {
            tier: Tier::One,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: None,
            vault_db_path: vault_db_path.clone(),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };
        let vault_id = create_vault(request, &session, &cloud)
            .await
            .expect("create_vault with default Argon2 params must succeed");
        let header_download_path = temp.path().join("recover-with-phrase-header.json");
        cloud
            .download_blob(VAULT_HEADER_BLOB_NAME, &header_download_path)
            .await
            .expect("header must be present after create_vault");
        let header_bytes = tokio::fs::read(&header_download_path)
            .await
            .expect("header must be readable");
        let header: VaultHeader =
            serde_json::from_slice(&header_bytes).expect("header must deserialize");
        TierOneVault {
            _temp: temp,
            vault_db_path,
            cloud,
            session,
            vault_id,
            header,
        }
    }

    async fn add_recovery_slot_with_default_params(vault: &mut TierOneVault) -> Zeroizing<String> {
        let request = SetupRecoveryRequest {
            current_password_bytes: TEST_PASSWORD,
            current_key_source: None,
            argon2_params: Argon2Params::DEFAULT,
            argon2_migration_intent: crate::auth::Argon2MigrationIntent::PreserveTrusted,
            vault_db_path: vault.vault_db_path.clone(),
        };
        setup_recovery(
            request,
            &vault.session,
            &vault.cloud,
            &mut vault.header,
            &vault.vault_id,
        )
        .await
        .expect("setup_recovery with default Argon2 params must succeed")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_correct_phrase_unlocks_vault_and_begins_session() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("rp.db");
        let request = phrase_request(&phrase_string, new_db_path.clone());
        let (recovered_id, _header) = recover_with_phrase(request, &new_session, &vault.cloud)
            .await
            .expect("recover_with_phrase must succeed");
        assert_eq!(recovered_id, vault.vault_id);
        assert_eq!(
            new_session.state().await,
            crate::auth::LifecycleState::Active
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_wrong_phrase_returns_invalid_credentials() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let _phrase = add_recovery_slot_with_default_params(&mut vault).await;
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let wrong_phrase = Mnemonic::from_entropy_in(Language::English, &[0x11u8; 32])
            .unwrap()
            .words()
            .collect::<Vec<_>>()
            .join(" ");
        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let request = phrase_request(&wrong_phrase, new_temp.path().join("rp.db"));
        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;
        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_invalid_checksum_returns_invalid_recovery_phrase_without_running_argon2id()
     {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        let bad_phrase = "abandon ".repeat(23) + "abandon";
        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let request = phrase_request(&bad_phrase, new_temp.path().join("rp.db"));
        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;
        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidRecoveryPhrase)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_empty_recovery_slots_returns_no_recovery_slot() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        let valid_phrase = Mnemonic::from_entropy_in(Language::English, &[0x22u8; 32])
            .unwrap()
            .words()
            .collect::<Vec<_>>()
            .join(" ");
        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let request = phrase_request(&valid_phrase, new_temp.path().join("rp.db"));
        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;
        assert!(matches!(result, Err(AuthenticationError::NoRecoverySlot)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_downloaded_header_argon2_params_below_floor_returns_vault_header_invalid()
     {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        vault
            .cloud
            .download_blob(
                VAULT_HEADER_BLOB_NAME,
                &vault
                    ._temp
                    .path()
                    .join("recover-with-phrase-floor-header.json"),
            )
            .await
            .expect("header must be present");
        let header_bytes = std::fs::read(
            vault
                ._temp
                .path()
                .join("recover-with-phrase-floor-header.json"),
        )
        .unwrap();
        let mut header: VaultHeader =
            serde_json::from_slice(&header_bytes).expect("header must deserialize");
        header.recovery_slots[0].argon2_params.time_cost = 1;
        let updated_header = serde_json::to_vec_pretty(&header).expect("header must serialize");
        let updated_header_path = vault
            ._temp
            .path()
            .join("recover-with-phrase-floor-header-updated.json");
        std::fs::write(&updated_header_path, &updated_header).expect("header file must be written");
        vault
            .cloud
            .upload_blob(&updated_header_path, VAULT_HEADER_BLOB_NAME)
            .await
            .expect("header upload must succeed");
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let request = phrase_request(phrase.as_str(), destination_root.path().join("recover.db"));

        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_canonicalises_whitespace_and_case_before_deriving() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        let phrase_with_extra_whitespace = phrase
            .as_str()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("   ");
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let request = phrase_request(&phrase_with_extra_whitespace, new_temp.path().join("rp.db"));
        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;
        assert!(result.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recovery_slot_cross_vault_transplant_fails() {
        let _lock = ceremony_lock().await;
        let mut vault_a = create_tier_one_vault_with_default_params().await;
        let _phrase_a = add_recovery_slot_with_default_params(&mut vault_a).await;
        let phrase_string = _phrase_a.as_str().to_string();
        let slot_a = vault_a.header.recovery_slots[0].clone();

        vault_a.session.lock().await;
        let temp_b = temp_dir();
        let vault_db_path_b = temp_b.path().join("vault_b.db");
        let cloud_b = MockCloudTransport::new();
        let session_b = test_session_manager();
        let request = CreateVaultRequest {
            tier: Tier::One,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: None,
            vault_db_path: vault_db_path_b.clone(),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };
        let _vault_b_id = create_vault(request, &session_b, &cloud_b)
            .await
            .expect("create_vault b must succeed");
        cloud_b
            .download_blob(VAULT_HEADER_BLOB_NAME, &temp_b.path().join("header-b.json"))
            .await
            .unwrap();
        let header_bytes_b = std::fs::read(temp_b.path().join("header-b.json")).unwrap();
        let mut header_b: VaultHeader = serde_json::from_slice(&header_bytes_b).unwrap();
        header_b.recovery_slots.push(slot_a);
        let updated_bytes = serde_json::to_vec_pretty(&header_b).unwrap();
        let updated_header_b_path = temp_b.path().join("header-b-updated.json");
        std::fs::write(&updated_header_b_path, &updated_bytes).unwrap();
        cloud_b
            .upload_blob(&updated_header_b_path, VAULT_HEADER_BLOB_NAME)
            .await
            .unwrap();
        session_b.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let request = phrase_request(&phrase_string, new_temp.path().join("cross.db"));
        let result = recover_with_phrase(request, &new_session, &cloud_b).await;
        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_when_session_active_returns_session_already_active_before_cloud_download()
     {
        let _lock = ceremony_lock().await;
        let active_session = test_session_manager();
        let seed_temp = temp_dir();
        let seed_cloud = MockCloudTransport::new();
        let seed_request = CreateVaultRequest {
            tier: Tier::One,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: None,
            vault_db_path: seed_temp.path().join("seed.db"),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };
        create_vault(seed_request, &active_session, &seed_cloud)
            .await
            .expect("seed create_vault must activate session");
        let empty_cloud = MockCloudTransport::new();
        let temp = temp_dir();
        let phrase = Mnemonic::from_entropy_in(Language::English, &[0x44u8; 32])
            .unwrap()
            .words()
            .collect::<Vec<_>>()
            .join(" ");
        let request = phrase_request(&phrase, temp.path().join("should-not-create.db"));

        let result = recover_with_phrase(request, &active_session, &empty_cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::SessionAlreadyActive)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_failed_import_cleans_temp_and_keeps_destination_absent() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        upload_manifest_backup_payload_for(&vault, b"not valid sql").await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let target = destination_root.path().join("recover.db");
        let request = phrase_request(phrase.as_str(), target.clone());

        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
        assert!(!target.exists());
        let remaining_entries = std::fs::read_dir(destination_root.path())
            .expect("read_dir must succeed")
            .count();
        assert_eq!(remaining_entries, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_manifest_backup_missing_returns_vault_header_invalid() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let request = phrase_request(phrase.as_str(), destination_root.path().join("recover.db"));

        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_unknown_recovery_method_slots_only_returns_no_recovery_slot()
    {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        vault
            .cloud
            .download_blob(
                VAULT_HEADER_BLOB_NAME,
                &vault
                    ._temp
                    .path()
                    .join("recover-with-phrase-unknown-method-header.json"),
            )
            .await
            .expect("header must be present");
        let header_bytes = std::fs::read(
            vault
                ._temp
                .path()
                .join("recover-with-phrase-unknown-method-header.json"),
        )
        .unwrap();
        let mut header: VaultHeader =
            serde_json::from_slice(&header_bytes).expect("header must deserialize");
        header
            .recovery_slots
            .push(crate::storage::cloud::vault_header::RecoverySlot {
                method: "future-method".into(),
                argon2_salt: base64::engine::general_purpose::STANDARD.encode([0x12u8; 32]),
                argon2_params: crate::storage::cloud::vault_header::Argon2ParametersJson {
                    memory_cost: 65_536,
                    time_cost: 3,
                    parallelism: 4,
                },
                wrapped_master_key: base64::engine::general_purpose::STANDARD.encode([0x34u8; 72]),
            });
        let updated_header = serde_json::to_vec_pretty(&header).expect("header must serialize");
        let updated_header_path = vault
            ._temp
            .path()
            .join("recover-with-phrase-unknown-method-header-updated.json");
        std::fs::write(&updated_header_path, &updated_header).expect("header file must be written");
        vault
            .cloud
            .upload_blob(&updated_header_path, VAULT_HEADER_BLOB_NAME)
            .await
            .expect("header upload must succeed");

        let valid_phrase = Mnemonic::from_entropy_in(Language::English, &[0x22u8; 32])
            .unwrap()
            .words()
            .collect::<Vec<_>>()
            .join(" ");
        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let request = phrase_request(&valid_phrase, new_temp.path().join("rp.db"));

        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;

        assert!(matches!(result, Err(AuthenticationError::NoRecoverySlot)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_destination_exists_returns_vault_header_invalid() {
        let _lock = ceremony_lock().await;
        let valid_phrase = Mnemonic::from_entropy_in(Language::English, &[0x22u8; 32])
            .unwrap()
            .words()
            .collect::<Vec<_>>()
            .join(" ");
        let destination_root = temp_dir();
        let destination = destination_root.path().join("recover.db");
        std::fs::write(&destination, b"existing destination").expect("seed file must be written");
        let request = phrase_request(&valid_phrase, destination.clone());

        let result =
            recover_with_phrase(request, &test_session_manager(), &MockCloudTransport::new()).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
        assert_eq!(
            std::fs::read(&destination).expect("seed file must remain readable"),
            b"existing destination"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_corrupted_manifest_backup_returns_invalid_credentials() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        upload_corrupted_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let target = destination_root.path().join("recover.db");
        let request = phrase_request(phrase.as_str(), target.clone());

        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
        assert!(!target.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_rekeyed_vault_unlocks_with_new_password() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("rekeyed.db");
        let request = phrase_request(&phrase_string, new_db_path.clone());
        let (recovered_id, header) = recover_with_phrase(request, &new_session, &vault.cloud)
            .await
            .expect("recover_with_phrase must succeed");
        assert_eq!(recovered_id, vault.vault_id);

        // Verify the DB opens with a key derived from the new password + returned header.
        let new_salt = decode_base64_32(&header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&header.argon2_params);
        let mut derived_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut derived_master,
        )
        .unwrap();
        let derived_keys = SessionKeys::from_master_key_bytes(&derived_master).unwrap();
        let sqlcipher_arr: [u8; 32] = *derived_keys.sqlcipher_key.expose();
        let opens = tokio::task::spawn_blocking(move || {
            let key = SqlcipherKey::from_slice(&sqlcipher_arr);
            match open_sqlcipher(&new_db_path, &key) {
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
        assert!(
            opens,
            "DB must open with new-password-derived sqlcipher key"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_preserves_recovery_slot_after_rekey() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let (_recovered_id, header) = recover_with_phrase(
            phrase_request(&phrase_string, new_temp.path().join("rp.db")),
            &new_session,
            &vault.cloud,
        )
        .await
        .expect("recover_with_phrase must succeed");

        // Recovery slot must still be present and must unwrap to the NEW master key.
        assert_eq!(header.recovery_slots.len(), 1);
        let slot = &header.recovery_slots[0];
        let slot_salt = decode_base64_32(&slot.argon2_salt).unwrap();
        let slot_params = argon2_parameters_from_json(&slot.argon2_params);
        let wrapped = WrappedMasterKey::new(decode_base64_72(&slot.wrapped_master_key).unwrap());

        let mnemonic = bip39::Mnemonic::parse_in(bip39::Language::English, &phrase_string)
            .expect("phrase must parse");
        let canonical = mnemonic.words().collect::<Vec<_>>().join(" ");
        let mut recovery_key_bytes: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_recovery_key_into(
            canonical.as_bytes(),
            &slot_salt,
            &slot_params,
            &mut recovery_key_bytes,
        )
        .unwrap();
        let recovery_key = RecoveryKey::from_bytes(*recovery_key_bytes);
        let vault_id_for_check = header
            .vault_id
            .parse::<Uuid>()
            .map(VaultId::from_uuid)
            .unwrap();
        let recovered =
            unwrap_master_key_from_recovery(&wrapped, &recovery_key, &vault_id_for_check)
                .expect("slot must unwrap with original phrase after rekey");

        // The unwrapped master key must match what we'd derive from the new password.
        let new_salt = decode_base64_32(&header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&header.argon2_params);
        let mut expected_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            None,
            &new_salt,
            &new_params,
            &mut expected_master,
        )
        .unwrap();
        assert_eq!(recovered.expose(), &*expected_master);
    }

    /// Reads the `pending_post_recovery_push` flag from a re-keyed vault DB using
    /// the new-password-derived sqlcipher key.
    async fn read_post_recovery_flag(
        db_path: &std::path::Path,
        header: &VaultHeader,
    ) -> Option<String> {
        let salt = decode_base64_32(&header.argon2_salt).unwrap();
        let params = argon2_parameters_from_json(&header.argon2_params);
        let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(TEST_NEW_PASSWORD, None, &salt, &params, &mut master).unwrap();
        let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
        let store =
            crate::storage::SqlCipherMetadataStore::open(db_path, keys.sqlcipher_key.expose())
                .await
                .expect("rekeyed DB must open with new sqlcipher key");
        let flag = store
            .get_meta(crate::storage::cloud::PENDING_POST_RECOVERY_PUSH_META_KEY)
            .await
            .expect("get_meta must succeed");
        drop(store);
        flag
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_clears_post_recovery_flag_when_cloud_uploads_succeed() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("flag-clear.db");
        let request = phrase_request(&phrase_string, new_db_path.clone());
        let (_id, header) = recover_with_phrase(request, &new_session, &vault.cloud)
            .await
            .expect("recover_with_phrase must succeed");

        assert_eq!(
            read_post_recovery_flag(&new_db_path, &header)
                .await
                .as_deref(),
            Some("0"),
            "flag must be cleared when in-ceremony cloud uploads succeed"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_sets_post_recovery_flag_when_cloud_uploads_fail() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_one_vault_with_default_params().await;
        let phrase = add_recovery_slot_with_default_params(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for(&vault).await;
        let header = vault.header.clone();
        let db_path = vault.vault_db_path.clone();
        vault.session.lock().await;

        // Fail the post-rekey re-uploads (header + manifest backup). Recovery
        // itself needs no downloads here: the header is supplied and the local DB
        // already exists, so the in-place rekey proceeds and only the uploads fail.
        vault
            .cloud
            .inject_failure(VAULT_HEADER_BLOB_NAME, CloudTransportErrorKind::Timeout)
            .await;
        vault
            .cloud
            .inject_failure(
                crate::storage::cloud::manifest_backup::MANIFEST_BACKUP_BLOB_NAME,
                CloudTransportErrorKind::Timeout,
            )
            .await;

        let new_session = test_session_manager();
        let request = RecoverWithPhraseRequest {
            phrase: phrase_string.as_bytes(),
            vault_db_path: db_path.clone(),
            new_password_bytes: TEST_NEW_PASSWORD,
            new_key_file_path: None,
            argon2_params: Argon2Params::DEFAULT,
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_header: Some(header),
        };
        let (_id, recovered_header) = recover_with_phrase(request, &new_session, &vault.cloud)
            .await
            .expect("recover_with_phrase must succeed even when cloud uploads fail");

        assert_eq!(
            read_post_recovery_flag(&db_path, &recovered_header)
                .await
                .as_deref(),
            Some("1"),
            "flag must be set when in-ceremony cloud uploads fail (deferred repair)"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_tier_two_vault_rekeyed_with_new_key_file() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_two_vault().await;
        let phrase = add_recovery_slot_and_return_phrase_tier_two(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for_tier_two(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("rp-t2.db");
        let new_key_file_path = new_temp.path().join("new-key.bin");
        let request = RecoverWithPhraseRequest {
            phrase: phrase_string.as_bytes(),
            vault_db_path: new_db_path.clone(),
            new_password_bytes: TEST_NEW_PASSWORD,
            new_key_file_path: Some(new_key_file_path.clone()),
            argon2_params: Argon2Params::DEFAULT,
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_header: Some(vault.header.clone()),
        };
        let (_recovered_id, header) = recover_with_phrase(request, &new_session, &vault.cloud)
            .await
            .expect("Tier 2 recover_with_phrase must succeed");

        // New key file must exist and be exactly 32 bytes.
        let key_file_bytes: [u8; 32] = tokio::fs::read(&new_key_file_path)
            .await
            .expect("new key file must exist after Tier 2 recovery")
            .try_into()
            .expect("new key file must be exactly 32 bytes");

        // header.key_file_blake3 must match the new key file.
        let expected_blake3 = hex::encode(blake3::hash(&key_file_bytes).as_bytes());
        assert_eq!(
            header.key_file_blake3.as_deref(),
            Some(expected_blake3.as_str()),
            "key_file_blake3 in header must match new key file"
        );

        // Rekeyed DB must open with new credentials (new password + new key file).
        let new_salt = decode_base64_32(&header.argon2_salt).unwrap();
        let new_params = argon2_parameters_from_json(&header.argon2_params);
        let mut derived_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        derive_master_key_into(
            TEST_NEW_PASSWORD,
            Some(&key_file_bytes),
            &new_salt,
            &new_params,
            &mut derived_master,
        )
        .unwrap();
        let derived_keys = SessionKeys::from_master_key_bytes(&derived_master).unwrap();
        let sqlcipher_arr: [u8; 32] = *derived_keys.sqlcipher_key.expose();
        let opens = tokio::task::spawn_blocking(move || {
            let key = SqlcipherKey::from_slice(&sqlcipher_arr);
            match open_sqlcipher(&new_db_path, &key) {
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
        assert!(
            opens,
            "DB must open with new credentials after Tier 2 recovery"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_with_phrase_tier_two_key_file_write_failure_leaves_no_orphan_db() {
        let _lock = ceremony_lock().await;
        let mut vault = create_tier_two_vault().await;
        let phrase = add_recovery_slot_and_return_phrase_tier_two(&mut vault).await;
        let phrase_string = phrase.as_str().to_string();
        upload_manifest_backup_for_tier_two(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("rp-t2-failure.db");
        // Key file path in a non-existent subdirectory forces write_owner_only_new to fail.
        let bad_key_file_path = new_temp.path().join("nonexistent-subdir").join("key.bin");
        let request = RecoverWithPhraseRequest {
            phrase: phrase_string.as_bytes(),
            vault_db_path: new_db_path.clone(),
            new_password_bytes: TEST_NEW_PASSWORD,
            new_key_file_path: Some(bad_key_file_path),
            argon2_params: Argon2Params::DEFAULT,
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_header: Some(vault.header.clone()),
        };
        let result = recover_with_phrase(request, &new_session, &vault.cloud).await;
        assert!(result.is_err(), "key file write failure must return Err");
        assert!(
            !new_db_path.exists(),
            "downloaded DB must be removed when Tier 2 key file write fails"
        );
    }
}
