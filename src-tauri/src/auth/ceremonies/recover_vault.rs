use uuid::Uuid;
use zeroize::Zeroizing;

use super::fetched_vault::{
    FetchedVault, FittingHeader, after_recovery, find_fitting_header, refuse_vault_on_this_computer,
};
use super::helpers::*;
use super::types::{CopyOnThisComputer, RecoverVaultRequest, RecoveredVault};
use crate::auth::error::AuthenticationError;
use crate::auth::session::{SessionKeys, SessionManager};
use crate::auth::{KeySource, TransportProvider};
use crate::auth::{local_header, staging};
use crate::crypto::VaultId;
use crate::storage::cloud::download_vault_header;
use crate::storage::cloud::vault_header::{VaultHeader, VaultHeaderTrustPolicy};

/// Recovers a vault onto this device with its password, and opens it.
///
/// If the vault's database is still on this device, it is used. Otherwise it is downloaded, see
/// [`super::fetched_vault`].
///
/// # Errors
/// What was on this device before is still there. The error says so if it is in another place now.
pub async fn recover_vault(
    request: RecoverVaultRequest<'_>,
    session_manager: &SessionManager,
    cloud_transport: &dyn TransportProvider,
) -> Result<RecoveredVault, AuthenticationError> {
    let install_reservation = session_manager.reserve_session_install().await?;

    let header = match request.vault_header {
        Some(header) => header,
        None => download_vault_header(
            cloud_transport,
            &staging::staging_directory().await?,
            VaultHeaderTrustPolicy::Bootstrap,
        )
        .await
        .map_err(map_vault_header_sync_error)?,
    };
    let vault_id = Uuid::parse_str(&header.vault_id)
        .map(VaultId::from_uuid)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    refuse_vault_on_this_computer(&request.vault_db_path, &vault_id).await?;

    let key_file_bytes: Option<Zeroizing<[u8; 32]>> = match (header.tier, request.key_source) {
        (1, _) => None,
        (2, Some(source)) => {
            let bytes = source
                .read_key()
                .map_err(|_| AuthenticationError::KeyFileNotFound)?;
            let mut buffer: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
            buffer.copy_from_slice(bytes.as_slice());
            Some(buffer)
        }
        (2, None) => return Err(AuthenticationError::KeyFileNotFound),
        _ => return Err(AuthenticationError::VaultHeaderInvalid),
    };
    let open = |header: &VaultHeader| {
        SessionKeys::derive(
            request.password_bytes,
            key_file_bytes.as_deref(),
            &decode_base64_32(&header.argon2_salt)?,
            &argon2_parameters_from_json(&header.argon2_params),
        )
    };

    let header_path = local_header::header_path_for(&request.vault_db_path)?;
    let open_session = |session_keys| {
        session_manager.finalize_session_install(
            install_reservation,
            session_keys,
            vault_id.to_uuid().to_string(),
            &request.vault_db_path,
        )
    };
    let (header, copy_on_this_computer) =
        match find_fitting_header(&request.vault_db_path, &header, open).await? {
            FittingHeader::Given(session_keys) => {
                local_header::replace_header(&header_path, &header).await?;
                open_session(session_keys).await.map_err(after_recovery)?;
                (header, CopyOnThisComputer::Used)
            }
            FittingHeader::Other(other, session_keys) => {
                local_header::adopt_header(&header_path, &other).await?;
                open_session(session_keys).await.map_err(after_recovery)?;
                (other.header, CopyOnThisComputer::Used)
            }
            FittingHeader::None(session_keys) => {
                let session_keys = session_keys?;
                let key_file_path = request.key_source.and_then(KeySource::file_path);
                if let (Some(key_file_path), Some(vault_directory)) =
                    (key_file_path, request.vault_db_path.parent())
                    && key_file_bytes.is_some()
                    && is_inside(key_file_path, vault_directory).await
                {
                    return Err(AuthenticationError::KeyFileMustMove);
                }
                let fetched = FetchedVault::download(
                    cloud_transport,
                    &header,
                    &vault_id,
                    &session_keys,
                    &request.vault_db_path,
                )
                .await?;
                let copy = fetched.put_in_place(open_session(session_keys)).await?;
                (header, copy)
            }
        };

    Ok(RecoveredVault {
        vault_id,
        header,
        copy_on_this_computer,
    })
}

#[cfg(test)]
mod tests {
    use super::super::VAULT_HEADER_BLOB_NAME;
    use super::super::test_support::*;
    use super::*;

    use crate::auth::error::AuthenticationError;
    use crate::auth::{Argon2Params, CreateVaultRequest, Tier, create_vault};
    use crate::storage::cloud::CloudTransport;
    use crate::storage::cloud::mock::MockCloudTransport;
    use crate::storage::cloud::vault_header::VaultHeader;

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
        let header_bytes = {
            let header_download_path = temp.path().join("recover-vault-header.json");
            cloud
                .download_blob(VAULT_HEADER_BLOB_NAME, &header_download_path)
                .await
                .expect("header must be present after create_vault");
            tokio::fs::read(header_download_path)
                .await
                .expect("header must be readable")
        };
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

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_vault_reconstructs_session_from_cloud_header_and_manifest_backup() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("recovered.db");
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: new_db_path.clone(),
            vault_header: None,
        };
        let recovered = recover_vault(request, &new_session, &vault.cloud)
            .await
            .expect("recover_vault must succeed");
        assert_eq!(recovered.vault_id, vault.vault_id);
        assert!(new_db_path.exists());
        assert_eq!(
            new_session.state().await,
            crate::auth::LifecycleState::Active
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_and_re_authenticate_round_trip_without_recovery_slot() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let new_temp = temp_dir();
        let new_db_path = new_temp.path().join("round.db");
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: new_db_path,
            vault_header: None,
        };
        let recovered = recover_vault(request, &new_session, &vault.cloud)
            .await
            .expect("recover_vault must succeed");
        assert_eq!(recovered.vault_id, vault.vault_id);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_vault_when_session_active_returns_session_already_active_before_cloud_download()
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
        let temp = temp_dir();
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: temp.path().join("should-not-create.db"),
            vault_header: None,
        };
        let empty_cloud = MockCloudTransport::new();

        let result = recover_vault(request, &active_session, &empty_cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::SessionAlreadyActive)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_vault_downloaded_header_argon2_params_below_floor_returns_vault_header_invalid()
     {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        vault
            .cloud
            .download_blob(
                VAULT_HEADER_BLOB_NAME,
                &vault._temp.path().join("recover-vault-floor-header.json"),
            )
            .await
            .expect("header must be present");
        let header_bytes =
            std::fs::read(vault._temp.path().join("recover-vault-floor-header.json")).unwrap();
        let mut header: VaultHeader =
            serde_json::from_slice(&header_bytes).expect("header must deserialize");
        header.argon2_params.memory_cost = 19_455;
        let updated_header = serde_json::to_vec_pretty(&header).expect("header must serialize");
        let updated_header_path = vault
            ._temp
            .path()
            .join("recover-vault-floor-header-updated.json");
        std::fs::write(&updated_header_path, &updated_header).expect("header file must be written");
        vault
            .cloud
            .upload_blob(&updated_header_path, VAULT_HEADER_BLOB_NAME)
            .await
            .expect("header upload must succeed");
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: destination_root.path().join("recover.db"),
            vault_header: None,
        };

        let result = recover_vault(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_vault_failed_import_cleans_temp_and_keeps_destination_absent() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        upload_manifest_backup_payload_for(&vault, b"not valid sql").await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let target = destination_root.path().join("recover.db");
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: target.clone(),
            vault_header: None,
        };

        let result = recover_vault(request, &new_session, &vault.cloud).await;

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
    async fn test_recover_vault_manifest_backup_missing_returns_vault_header_invalid() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: destination_root.path().join("recover.db"),
            vault_header: None,
        };

        let result = recover_vault(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_vault_destination_exists_returns_vault_header_invalid() {
        let _lock = ceremony_lock().await;
        let destination_root = temp_dir();
        let destination = destination_root.path().join("recover.db");
        std::fs::write(&destination, b"existing destination").expect("seed file must be written");
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: destination.clone(),
            vault_header: None,
        };

        let result =
            recover_vault(request, &test_session_manager(), &MockCloudTransport::new()).await;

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
    async fn test_recover_vault_wrong_password_returns_invalid_credentials() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        upload_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let target = destination_root.path().join("recover.db");
        let request = RecoverVaultRequest {
            password_bytes: TEST_WRONG_PASSWORD,
            key_source: None,
            vault_db_path: target.clone(),
            vault_header: None,
        };

        let result = recover_vault(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
        assert!(!target.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_recover_vault_corrupted_manifest_backup_returns_invalid_credentials() {
        let _lock = ceremony_lock().await;
        let vault = create_tier_one_vault_with_default_params().await;
        upload_corrupted_manifest_backup_for(&vault).await;
        vault.session.lock().await;

        let new_session = test_session_manager();
        let destination_root = temp_dir();
        let target = destination_root.path().join("recover.db");
        let request = RecoverVaultRequest {
            password_bytes: TEST_PASSWORD,
            key_source: None,
            vault_db_path: target.clone(),
            vault_header: None,
        };

        let result = recover_vault(request, &new_session, &vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::InvalidCredentials)
        ));
        assert!(!target.exists());
    }
}
