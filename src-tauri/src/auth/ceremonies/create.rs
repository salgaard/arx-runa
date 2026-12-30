use std::path::{Path, PathBuf};

use chacha20poly1305::aead::OsRng;
use rand::Rng;
use rusqlite::params;
use uuid::Uuid;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use super::helpers::*;
use super::types::{CreateVaultRequest, Tier};
use crate::auth::TransportProvider;
use crate::auth::error::AuthenticationError;
use crate::auth::kdf::derive_master_key_into;
use crate::auth::session::{SessionKeys, SessionManager};
use crate::auth::staging;
use crate::crypto::{FileId, VaultId};
use crate::storage::SqlCipherMetadataStore;
use crate::storage::cloud::destination_session::insert_destination_session;
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::cloud::{VAULT_HEADER_BLOB_NAME, upload_vault_header};
use crate::storage::schema::{apply_canonical_schema, seed_manifest_meta};

#[cfg(test)]
use crate::storage::cloud::VAULT_HEADER_UPLOAD_STAGING_FILE_NAME;

/// Removes the vault DB and optional key file on drop unless `committed` is set.
struct VaultCleanupGuard {
    committed: bool,
    db_path: PathBuf,
    key_file_path: Option<PathBuf>,
}

impl Drop for VaultCleanupGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.db_path);
            if let Some(p) = &self.key_file_path {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// Returns where the new key file goes: `target`, or `arx-runa.key` in it if it is a folder.
///
/// Fails if it can't be saved there.
async fn resolve_new_key_file_path(target: &Path) -> Result<PathBuf, AuthenticationError> {
    let is_directory = tokio::fs::metadata(target)
        .await
        .is_ok_and(|metadata| metadata.is_dir());
    let key_file_path = if is_directory {
        target.join("arx-runa.key")
    } else {
        target.to_path_buf()
    };
    check_place_for_new_key_file(&key_file_path).await?;
    Ok(key_file_path)
}

/// Creates a new vault: derives keys, creates the SQLCipher DB, builds and
/// uploads the vault header, and installs the resulting session.
///
/// Returns the newly generated [`VaultId`] on success.
///
/// # Errors
/// - [`AuthenticationError::VaultHeaderInvalid`] if the target key file's
///   parent directory is missing (Tier 2), or the DB file already exists.
/// - [`AuthenticationError::KeyFileAlreadyExists`] if there already is a key
///   file at the chosen place, and [`AuthenticationError::NewKeyFileInVaultsFolder`]
///   if that is among the vaults. Nothing has been created then.
/// - [`AuthenticationError::InvalidCredentials`] if key derivation or DB
///   creation fails.
/// - [`AuthenticationError::SessionAlreadyActive`] if a session is already
///   installed.
pub async fn create_vault(
    request: CreateVaultRequest<'_>,
    session_manager: &SessionManager,
    cloud_transport: &dyn TransportProvider,
) -> Result<VaultId, AuthenticationError> {
    validate_new_vault_argon2_defaults(&request.argon2_params)?;
    let install_reservation = session_manager.reserve_session_install().await?;

    if tokio::fs::try_exists(&request.vault_db_path)
        .await
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?
    {
        return Err(AuthenticationError::VaultHeaderInvalid);
    }

    // Before anything is created, so a refused key file leaves nothing behind.
    let new_key_file_path = match (request.tier, request.target_key_file_path.as_deref()) {
        (Tier::One, None) => None,
        (Tier::Two, Some(target)) => Some(resolve_new_key_file_path(target).await?),
        (Tier::One, Some(_)) | (Tier::Two, None) => {
            return Err(AuthenticationError::VaultHeaderInvalid);
        }
    };

    ensure_parent_directory_exists(&request.vault_db_path).await?;

    let mut guard = VaultCleanupGuard {
        committed: false,
        db_path: request.vault_db_path.clone(),
        key_file_path: None,
    };

    let vault_id = VaultId::from_uuid(request.suggested_vault_id.unwrap_or_else(Uuid::new_v4));

    let mut key_file_bytes: Option<Zeroizing<[u8; 32]>> = None;
    let mut key_file_blake3_hex: Option<String> = None;
    if let Some(key_file_path) = new_key_file_path {
        let mut buffer: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        rand::rng().fill_bytes(buffer.as_mut_slice());
        staging::write_owner_only_new(&key_file_path, buffer.as_slice()).await?;
        let digest = blake3::hash(buffer.as_slice());
        key_file_blake3_hex = Some(hex::encode(digest.as_bytes()));
        key_file_bytes = Some(buffer);
        guard.key_file_path = Some(key_file_path);
    }

    let mut argon2_salt: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(argon2_salt.as_mut_slice());

    let mut master_key: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    let derive_result = derive_master_key_into(
        request.password_bytes,
        key_file_bytes.as_deref(),
        &argon2_salt,
        &request.argon2_params,
        &mut master_key,
    );
    if let Err(error) = derive_result {
        drop(master_key);
        return Err(error);
    }

    let session_keys = match SessionKeys::from_master_key_bytes(&master_key) {
        Ok(keys) => keys,
        Err(error) => {
            drop(master_key);
            return Err(error);
        }
    };
    drop(master_key);

    let static_secret = StaticSecret::random_from_rng(OsRng);
    let x25519_secret_bytes: Zeroizing<[u8; 32]> = Zeroizing::new(static_secret.to_bytes());
    let public_key = PublicKey::from(&static_secret);
    let public_key_bytes = public_key.to_bytes();

    let wrapped_private_key = match wrap_with_session_kek(
        &session_keys,
        &FileId::new(*vault_id.as_bytes()),
        &x25519_secret_bytes,
    ) {
        Ok(wrapped) => wrapped,
        Err(error) => {
            drop(session_keys);
            return Err(error);
        }
    };

    let sqlcipher_key = session_keys.sqlcipher_key.share();
    let vault_db_path_owned = request.vault_db_path.clone();
    let vault_id_uuid = vault_id.to_uuid();
    let chunk_size_bytes = request.chunk_size_bytes;
    let epoch_buffer_enabled = request.epoch_buffer_enabled;
    let wrapped_private_key_vec: Vec<u8> = wrapped_private_key.as_bytes().to_vec();
    let public_key_vec: Vec<u8> = public_key_bytes.to_vec();
    let db_result: Result<(), AuthenticationError> =
        tokio::task::spawn_blocking(move || -> Result<(), AuthenticationError> {
            let conn = open_sqlcipher(&vault_db_path_owned, &sqlcipher_key)?;
            apply_canonical_schema(&conn).map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
            seed_manifest_meta(&conn, vault_id_uuid, chunk_size_bytes, epoch_buffer_enabled)
                .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
            conn.execute(
                "INSERT INTO vault_identity (id, public_key, wrapped_private_key) VALUES (1, ?, ?)",
                params![public_key_vec, wrapped_private_key_vec],
            )
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
            drop(conn);
            Ok(())
        })
        .await
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    db_result?;

    // Insert the primary destination into the vault DB before installing the session.
    // Doing this inside the ceremony (before finalize_session_install) ensures the
    // session only becomes Active if the destination row is already committed.
    if let Some(ref dest) = request.primary_destination {
        let dest_db =
            SqlCipherMetadataStore::open(&request.vault_db_path, &session_keys.sqlcipher_key)
                .await
                .map_err(|_| AuthenticationError::VaultHeaderInvalid);
        match dest_db {
            Ok(db) => {
                let insert_result = insert_destination_session(&db, dest).await;
                drop(db);
                if let Err(error) = insert_result {
                    tracing::error!(
                        ?error,
                        "Failed to insert primary destination during vault creation"
                    );
                    return Err(AuthenticationError::VaultHeaderInvalid);
                }
            }
            Err(error) => {
                tracing::error!(
                    ?error,
                    "Failed to open vault DB for primary destination insertion"
                );
                return Err(error);
            }
        }
    }

    let header = VaultHeader {
        vault_id: vault_id.to_uuid().to_string(),
        schema_version: VaultHeader::SCHEMA_VERSION,
        tier: request.tier.as_u8(),
        argon2_salt: encode_base64(argon2_salt.as_slice()),
        argon2_params: argon2_parameters_to_json(&request.argon2_params),
        key_file_blake3: key_file_blake3_hex,
        recovery_slots: Vec::new(),
        name: request.vault_name.clone(),
    };

    // Write vault-header.json to the local vault directory. `authenticate` reads
    // this file from disk; local-only vaults never need the cloud copy.
    let local_header_path = request
        .vault_db_path
        .parent()
        .ok_or(AuthenticationError::VaultHeaderInvalid)?
        .join("vault-header.json");
    let header_json = serde_json::to_string_pretty(&header)
        .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    if let Err(error) = tokio::fs::write(&local_header_path, &header_json).await {
        tracing::error!(?local_header_path, %error, "Failed to write vault-header.json locally");
        return Err(AuthenticationError::VaultHeaderInvalid);
    }

    // Before the vault is open, because the automatic lock could close it while the header is on its way.
    // An error is fine: the first sync sends the header again.
    if cloud_transport.is_configured() {
        let staging_dir = staging::staging_directory().await?;
        if let Err(error) = upload_vault_header(&header, cloud_transport, &staging_dir).await {
            tracing::warn!(?error, "the header of the new vault wasn't sent");
        }
    }
    let installed = session_manager
        .finalize_session_install(
            install_reservation,
            session_keys,
            (&header).into(),
            &request.vault_db_path,
        )
        .await;
    if let Err(error) = installed {
        // The vault is removed again, and its header would block the next try. It can also have arrived
        // when the upload gave an error.
        if cloud_transport.is_configured()
            && let Err(error) = cloud_transport
                .delete_for_good(VAULT_HEADER_BLOB_NAME)
                .await
        {
            tracing::warn!(
                ?error,
                "the header of a vault that wasn't created is still in the storage"
            );
        }
        return Err(error);
    }

    drop(x25519_secret_bytes);
    drop(argon2_salt);
    drop(key_file_bytes);

    guard.committed = true;
    Ok(vault_id)
}

#[cfg(test)]
mod tests {
    use crate::storage::pipeline::LARGEST_BLOB_BYTES;
    use std::collections::HashMap;

    use super::super::test_support::*;
    use super::*;
    use async_trait::async_trait;
    use uuid::Uuid;

    use crate::auth::error::AuthenticationError;
    use crate::auth::staging;
    use crate::auth::{Argon2Params, CreateVaultRequest, Tier, create_vault};
    use crate::crypto::VaultId;
    use crate::storage::cloud::mock::MockCloudTransport;
    use crate::storage::cloud::vault_header::VaultHeader;
    use crate::storage::cloud::{CloudTransport, CloudTransportError};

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
    async fn test_create_vault_tier_one_produces_header_with_null_key_file_blake3_and_empty_recovery_slots()
     {
        let vault = create_tier_one_vault().await;
        assert_eq!(vault.header.tier, 1);
        assert!(vault.header.key_file_blake3.is_none());
        assert!(vault.header.recovery_slots.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_tier_two_generates_key_file_and_sets_key_file_blake3() {
        let vault = create_tier_two_vault().await;
        assert_eq!(vault.header.tier, 2);
        assert!(vault.key_file_path.exists());
        let key_bytes = std::fs::read(&vault.key_file_path).expect("key file must exist");
        assert_eq!(key_bytes.len(), 32);
        let expected_hex = hex::encode(blake3::hash(&key_bytes).as_bytes());

        // Cloud header must NOT carry key_file_blake3 (ZK boundary).
        assert!(
            vault.header.key_file_blake3.is_none(),
            "cloud header must not contain key_file_blake3"
        );

        // Local vault-header.json MUST carry key_file_blake3 (USB auto-detection).
        let local_header_path = vault._temp.path().join("vault-header.json");
        let local_bytes =
            std::fs::read(&local_header_path).expect("local vault-header.json must exist");
        let local_header: VaultHeader =
            serde_json::from_slice(&local_bytes).expect("local header must deserialize");
        assert_eq!(
            local_header.key_file_blake3.as_deref(),
            Some(expected_hex.as_str())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_opens_sqlcipher_with_derived_sqlcipher_key() {
        let vault = create_tier_one_vault().await;
        assert!(vault.vault_db_path.exists());
        assert_eq!(vault.header.schema_version, VaultHeader::SCHEMA_VERSION);
        assert_eq!(
            VaultId::from_uuid(Uuid::parse_str(&vault.header.vault_id).unwrap()),
            vault.vault_id
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_rejects_non_default_argon2_params() {
        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault.db");
        let cloud = MockCloudTransport::new();
        let session = test_session_manager();
        let request = CreateVaultRequest {
            tier: Tier::One,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: None,
            vault_db_path,
            argon2_params: test_parameters(),
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };

        let result = create_vault(request, &session, &cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_rejects_missing_target_key_file_path_for_tier_two() {
        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault.db");
        let cloud = MockCloudTransport::new();
        let session = test_session_manager();
        let request = CreateVaultRequest {
            tier: Tier::Two,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: None,
            vault_db_path,
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };
        let result = create_vault(request, &session, &cloud).await;
        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_rejects_writable_parent_missing_for_tier_two() {
        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault.db");
        let nonexistent_parent = temp.path().join("does-not-exist").join("key.bin");
        let cloud = MockCloudTransport::new();
        let session = test_session_manager();
        let request = CreateVaultRequest {
            tier: Tier::Two,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: Some(nonexistent_parent),
            vault_db_path,
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };
        let result = create_vault(request, &session, &cloud).await;
        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_when_the_key_file_already_exists_creates_nothing() {
        let temp = temp_dir();
        let vault_directory = temp.path().join("vault");
        let key_file_directory = temp.path().join("usb-drive");
        let existing_key_file = key_file_directory.join("arx-runa.key");
        let existing_content = b"the key file of another vault";
        std::fs::create_dir(&key_file_directory).unwrap();
        std::fs::write(&existing_key_file, existing_content).unwrap();

        // The user can choose a folder, or the app can be given the file itself.
        for target in [&key_file_directory, &existing_key_file] {
            let request = CreateVaultRequest {
                tier: Tier::Two,
                password_bytes: TEST_PASSWORD,
                target_key_file_path: Some(target.clone()),
                vault_db_path: vault_directory.join("vault.db"),
                argon2_params: Argon2Params::DEFAULT,
                chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
                epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
                vault_name: None,
                suggested_vault_id: None,
                primary_destination: None,
            };

            let result =
                create_vault(request, &test_session_manager(), &MockCloudTransport::new()).await;

            assert!(
                !vault_directory.exists(),
                "no vault folder may be left behind"
            );
            assert!(
                matches!(result, Err(AuthenticationError::KeyFileAlreadyExists)),
                "got: {result:?}"
            );
            assert_eq!(std::fs::read(&existing_key_file).unwrap(), existing_content);
        }
    }

    /// Fetching or deleting a vault moves or deletes folders there, with the key file.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_with_the_key_file_among_the_vaults_creates_nothing() {
        let vaults = crate::platform::application_directories::vaults_directory().unwrap();
        let vault_directory = vaults.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&vaults).unwrap();

        // The vault's folder isn't there yet, but it is made before the key file.
        for target in [vaults.clone(), vault_directory.join("new.key")] {
            let request = CreateVaultRequest {
                tier: Tier::Two,
                password_bytes: TEST_PASSWORD,
                target_key_file_path: Some(target),
                vault_db_path: vault_directory.join("vault.db"),
                argon2_params: Argon2Params::DEFAULT,
                chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
                epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
                vault_name: None,
                suggested_vault_id: None,
                primary_destination: None,
            };

            let result =
                create_vault(request, &test_session_manager(), &MockCloudTransport::new()).await;

            let was_created = vault_directory.exists();
            let _ = std::fs::remove_dir_all(&vault_directory);
            let _ = std::fs::remove_file(vaults.join("arx-runa.key"));
            assert!(
                matches!(result, Err(AuthenticationError::NewKeyFileInVaultsFolder)),
                "got: {result:?}"
            );
            assert!(!was_created);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_when_session_active_returns_session_already_active_without_new_side_effects()
     {
        let existing_vault = create_tier_one_vault().await;
        let temp = temp_dir();
        let new_vault_db_path = temp.path().join("new-vault.db");
        let new_key_file_path = temp.path().join("new-key.bin");
        existing_vault
            .cloud
            .download_blob(
                VAULT_HEADER_BLOB_NAME,
                &temp.path().join("header-before.json"),
                LARGEST_BLOB_BYTES,
            )
            .await
            .expect("existing header must be available");
        let header_before = tokio::fs::read(temp.path().join("header-before.json"))
            .await
            .expect("existing header bytes must be readable");
        let request = CreateVaultRequest {
            tier: Tier::Two,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: Some(new_key_file_path.clone()),
            vault_db_path: new_vault_db_path.clone(),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };

        let result = create_vault(request, &existing_vault.session, &existing_vault.cloud).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::SessionAlreadyActive)
        ));
        assert!(!new_vault_db_path.exists());
        assert!(!new_key_file_path.exists());
        existing_vault
            .cloud
            .download_blob(
                VAULT_HEADER_BLOB_NAME,
                &temp.path().join("header-after.json"),
                LARGEST_BLOB_BYTES,
            )
            .await
            .expect("existing header must remain available");
        let header_after = tokio::fs::read(temp.path().join("header-after.json"))
            .await
            .expect("existing header bytes must be readable");
        assert_eq!(header_after, header_before);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_upload_failure_non_fatal_session_installed_vault_intact() {
        let temp = temp_dir();
        let session = test_session_manager();
        let cloud = UploadFailCloudTransport;
        let vault_db_path = temp.path().join("vault.db");
        let key_file_path = temp.path().join("key.bin");
        let pending_path = staging::staging_directory()
            .await
            .expect("staging dir must exist")
            .join(VAULT_HEADER_UPLOAD_STAGING_FILE_NAME);
        let _ = staging::remove_if_exists(&pending_path).await;
        let request = CreateVaultRequest {
            tier: Tier::Two,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: Some(key_file_path.clone()),
            vault_db_path: vault_db_path.clone(),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };

        let result = create_vault(request, &session, &cloud).await;

        // Upload failure is non-fatal: ceremony succeeds, session is active, vault intact.
        assert!(result.is_ok());
        assert_eq!(session.state().await, crate::auth::LifecycleState::Active);
        assert!(vault_db_path.exists());
        assert!(key_file_path.exists());
        assert!(!tokio::fs::try_exists(&pending_path).await.unwrap_or(false));
        session.lock().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_staging_write_failure_non_fatal_session_installed_vault_intact() {
        let temp = temp_dir();
        let session = test_session_manager();
        let cloud = MockCloudTransport::new();
        let vault_db_path = temp.path().join("vault.db");
        let key_file_path = temp.path().join("key.bin");
        let pending_path = staging::staging_directory()
            .await
            .expect("staging dir must exist")
            .join(VAULT_HEADER_UPLOAD_STAGING_FILE_NAME);
        let _ = staging::remove_if_exists(&pending_path).await;
        let _ = tokio::fs::remove_dir_all(&pending_path).await;
        tokio::fs::create_dir_all(&pending_path)
            .await
            .expect("directory at staging file path must be creatable");
        let request = CreateVaultRequest {
            tier: Tier::Two,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: Some(key_file_path.clone()),
            vault_db_path: vault_db_path.clone(),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };

        let result = create_vault(request, &session, &cloud).await;

        // Staging write failure is non-fatal: ceremony succeeds, session is active, vault intact.
        assert!(result.is_ok());
        assert_eq!(session.state().await, crate::auth::LifecycleState::Active);
        assert!(vault_db_path.exists());
        assert!(key_file_path.exists());
        tokio::fs::remove_dir_all(&pending_path)
            .await
            .expect("directory at staging path must be removable");
        session.lock().await;
    }

    /// A header without a vault would block the next try, and there would be nothing to recover.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_that_can_not_be_opened_leaves_no_header_in_the_storage() {
        /// Damages the database when the header is sent, which is just before the vault is opened.
        struct DamagesDatabase(MockCloudTransport, std::path::PathBuf);

        #[async_trait]
        impl CloudTransport for DamagesDatabase {
            async fn upload_blob(
                &self,
                local_path: &std::path::Path,
                remote_path: &str,
            ) -> Result<(), CloudTransportError> {
                std::fs::write(&self.1, "damaged").unwrap();
                self.0.upload_blob(local_path, remote_path).await
            }

            async fn download_blob(
                &self,
                remote_path: &str,
                local_path: &std::path::Path,
                largest_size: u64,
            ) -> Result<(), CloudTransportError> {
                self.0
                    .download_blob(remote_path, local_path, largest_size)
                    .await
            }

            async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
                self.0.delete_for_good(remote_path).await
            }

            async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
                self.0.move_to_trash(remote_path).await
            }

            async fn look_up(
                &self,
                remote_paths: &[String],
            ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
                self.0.look_up(remote_paths).await
            }

            async fn list_blobs(
                &self,
                remote_prefix: &str,
            ) -> Result<Vec<String>, CloudTransportError> {
                self.0.list_blobs(remote_prefix).await
            }
        }

        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault.db");
        let session = test_session_manager();
        let cloud = DamagesDatabase(MockCloudTransport::new(), vault_db_path.clone());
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

        let result = create_vault(request, &session, &cloud).await;

        assert!(result.is_err());
        assert!(!vault_db_path.exists());
        assert!(cloud.list_blobs("").await.unwrap().is_empty());
        assert_eq!(cloud.0.trash().await, [""; 0]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_with_primary_local_destination_inserts_destination_row() {
        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault.db");
        let cloud = MockCloudTransport::new();
        let session = test_session_manager();

        let dest = crate::storage::cloud::destination_session::DestinationSession {
            destination_id: Uuid::new_v4().hyphenated().to_string(),
            label: "Local Storage".to_owned(),
            destination_type:
                crate::storage::cloud::destination_session::DestinationType::LocalPath,
            login: crate::storage::cloud::login::Login::for_folder(),
            bucket: String::new(),
            path_prefix: String::new(),
            is_primary: true,
            device_id: None,
        };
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
            primary_destination: Some(dest),
        };

        let result = create_vault(request, &session, &cloud).await;

        assert!(result.is_ok());
        assert_eq!(session.state().await, crate::auth::LifecycleState::Active);

        let sqlcipher_key: [u8; 32] = session
            .with_sqlcipher_key(|k| *k)
            .await
            .expect("session must be active to read sqlcipher key");
        let db = crate::storage::SqlCipherMetadataStore::open(
            &vault_db_path,
            &crate::crypto::SqlcipherKey::from_slice(&sqlcipher_key),
        )
        .await
        .expect("vault DB must be openable after ceremony");
        let destinations =
            crate::storage::cloud::destination_session::list_destination_sessions(&db)
                .await
                .expect("listing destinations must succeed");
        assert_eq!(
            destinations.len(),
            1,
            "exactly one destination row must be inserted"
        );
        assert!(destinations[0].is_primary);
        assert_eq!(
            destinations[0].destination_type,
            crate::storage::cloud::destination_session::DestinationType::LocalPath,
        );
        session.lock().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_tier_two_header_write_failure_cleans_key_file_and_db() {
        let temp = temp_dir();
        let vault_db_path = temp.path().join("vault.db");
        let key_file_path = temp.path().join("new-key.bin");

        // Force vault-header.json write to fail by pre-creating a directory at that path.
        let header_path = temp.path().join("vault-header.json");
        tokio::fs::create_dir_all(&header_path)
            .await
            .expect("directory at header path must be creatable");

        let cloud = MockCloudTransport::new();
        let session = test_session_manager();
        let request = CreateVaultRequest {
            tier: Tier::Two,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: Some(key_file_path.clone()),
            vault_db_path: vault_db_path.clone(),
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };

        let result = create_vault(request, &session, &cloud).await;

        assert!(
            result.is_err(),
            "ceremony must fail when header write fails"
        );
        assert!(
            !key_file_path.exists(),
            "key file must be cleaned up after header write failure"
        );
        assert!(
            !vault_db_path.exists(),
            "vault DB must be cleaned up after header write failure"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_create_vault_success_cleans_pending_header_staging_file() {
        let temp = temp_dir();
        let session = test_session_manager();
        let cloud = MockCloudTransport::new();
        let vault_db_path = temp.path().join("vault-success.db");
        let pending_path = staging::staging_directory()
            .await
            .expect("staging dir must exist")
            .join(VAULT_HEADER_UPLOAD_STAGING_FILE_NAME);
        let _ = staging::remove_if_exists(&pending_path).await;
        let request = CreateVaultRequest {
            tier: Tier::One,
            password_bytes: TEST_PASSWORD,
            target_key_file_path: None,
            vault_db_path,
            argon2_params: Argon2Params::DEFAULT,
            chunk_size_bytes: CreateVaultRequest::DEFAULT_CHUNK_SIZE_BYTES,
            epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
            vault_name: None,
            suggested_vault_id: None,
            primary_destination: None,
        };

        let result = create_vault(request, &session, &cloud).await;

        assert!(result.is_ok());
        assert!(!tokio::fs::try_exists(&pending_path).await.unwrap_or(false));
    }
}
