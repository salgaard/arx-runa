use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use zeroize::Zeroizing;

use super::helpers::*;
use super::types::Argon2MigrationIntent;
use super::*;
use crate::auth::Argon2Params;
use crate::auth::MockKeySource;
use crate::auth::kdf::derive_master_key_into;
use crate::auth::session::{SessionKeys, SessionManager};
use crate::crypto::{SqlcipherKey, VaultId};
use crate::platform::test_directory::directory_of_this_test;
use crate::storage::cloud::manifest_backup::encrypt_manifest_backup;
use crate::storage::cloud::mock::MockCloudTransport;
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::cloud::{CloudTransport, CloudTransportError};
use crate::storage::cloud::{MANIFEST_BACKUP_BLOB_NAME, upload_manifest_backup};
use crate::storage::metadata_store::MetadataStore;
use crate::storage::pipeline::LARGEST_BLOB_BYTES;

pub(crate) const TEST_PASSWORD: &[u8] = b"correct horse battery staple";
pub(crate) const TEST_NEW_PASSWORD: &[u8] = b"stapler battery horse correct";
pub(crate) const TEST_WRONG_PASSWORD: &[u8] = b"not the password";
/// The smallest chunk size that a vault may have. Every file is padded to it, and encrypting is slow
/// in a test build, so the default of 4 MiB makes the tests much slower.
pub(crate) const TEST_CHUNK_SIZE_BYTES: u64 = 128 * 1024;

pub(crate) fn test_parameters() -> Argon2Params {
    Argon2Params {
        memory_cost_kib: 1024,
        time_cost: 1,
        parallelism: 1,
    }
}

pub(crate) fn test_session_manager() -> SessionManager {
    SessionManager::with_timeout(Duration::from_secs(3600))
}

/// Puts another vault's header in the storage folder and returns that vault's ID.
pub(crate) async fn put_another_vault_in(
    cloud: &MockCloudTransport,
    header: &VaultHeader,
) -> String {
    let mut other_header = header.clone();
    other_header.vault_id = uuid::Uuid::new_v4().to_string();
    let directory = temp_dir();
    crate::storage::cloud::upload_vault_header(&other_header, cloud, directory.path())
        .await
        .expect("the other vault's header must be stored");
    other_header.vault_id
}

/// Returns the ID of the vault that the storage folder holds.
pub(crate) async fn vault_id_in(cloud: &MockCloudTransport) -> Option<String> {
    let directory = temp_dir();
    crate::storage::cloud::read_cloud_vault_id(cloud, directory.path())
        .await
        .expect("the header must be readable")
}

/// Creates a folder in the folder of this test, so it's removed with it. By itself it can stay behind on
/// Windows, which doesn't remove a folder with an open database.
pub(crate) fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(directory_of_this_test()).expect("tempdir must be created")
}

pub(crate) struct TierOneVault {
    pub(crate) _temp: tempfile::TempDir,
    pub(crate) vault_db_path: PathBuf,
    pub(crate) cloud: MockCloudTransport,
    pub(crate) session: SessionManager,
    pub(crate) vault_id: VaultId,
    pub(crate) header: VaultHeader,
}

pub(crate) async fn create_tier_one_vault() -> TierOneVault {
    let temp = temp_dir();
    let vault_db_path = temp.path().join("vault.db");
    let cloud = MockCloudTransport::new();
    let session = test_session_manager();
    let request = CreateVaultRequest {
        tier: Tier::One,
        password_bytes: TEST_PASSWORD,
        target_key_file_path: None,
        vault_db_path: vault_db_path.clone(),
        argon2_params: Argon2Params::DEFAULT,
        chunk_size_bytes: TEST_CHUNK_SIZE_BYTES,
        epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
        vault_name: None,
        suggested_vault_id: None,
        primary_destination: None,
    };
    let cloud_arc: Arc<dyn CloudTransport> = Arc::new(cloud.clone());
    let vault_id = create_vault(request, &session, cloud_arc.as_ref())
        .await
        .expect("create_vault tier 1 must succeed");
    let header_download_path = temp.path().join("test-support-tier1-header.json");
    cloud
        .download_blob(
            VAULT_HEADER_BLOB_NAME,
            &header_download_path,
            LARGEST_BLOB_BYTES,
        )
        .await
        .expect("header must be present after create_vault");
    let header_bytes = std::fs::read(header_download_path).expect("header must be readable");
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

pub(crate) struct TierTwoVault {
    pub(crate) _temp: tempfile::TempDir,
    pub(crate) vault_db_path: PathBuf,
    pub(crate) key_file_path: PathBuf,
    pub(crate) cloud: MockCloudTransport,
    pub(crate) session: SessionManager,
    pub(crate) vault_id: VaultId,
    pub(crate) header: VaultHeader,
}

pub(crate) async fn create_tier_two_vault() -> TierTwoVault {
    let temp = temp_dir();
    let vault_db_path = temp.path().join("vault.db");
    let key_file_path = temp.path().join("key.bin");
    let cloud = MockCloudTransport::new();
    let session = test_session_manager();
    let request = CreateVaultRequest {
        tier: Tier::Two,
        password_bytes: TEST_PASSWORD,
        target_key_file_path: Some(key_file_path.clone()),
        vault_db_path: vault_db_path.clone(),
        argon2_params: Argon2Params::DEFAULT,
        chunk_size_bytes: TEST_CHUNK_SIZE_BYTES,
        epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
        vault_name: None,
        suggested_vault_id: None,
        primary_destination: None,
    };
    let cloud_arc: Arc<dyn CloudTransport> = Arc::new(cloud.clone());
    let vault_id = create_vault(request, &session, cloud_arc.as_ref())
        .await
        .expect("create_vault tier 2 must succeed");
    let header_download_path = temp.path().join("test-support-tier2-header.json");
    cloud
        .download_blob(
            VAULT_HEADER_BLOB_NAME,
            &header_download_path,
            LARGEST_BLOB_BYTES,
        )
        .await
        .expect("header must be present after create_vault");
    let header_bytes = std::fs::read(header_download_path).expect("header must be readable");
    let header: VaultHeader =
        serde_json::from_slice(&header_bytes).expect("header must deserialize");
    TierTwoVault {
        _temp: temp,
        vault_db_path,
        key_file_path,
        cloud,
        session,
        vault_id,
        header,
    }
}

pub(crate) async fn add_recovery_slot_and_return_phrase(
    vault: &mut TierOneVault,
) -> Zeroizing<String> {
    let request = SetupRecoveryRequest {
        current_password_bytes: TEST_PASSWORD,
        current_key_source: None,
        argon2_params: test_parameters(),
        argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
    };
    let cloud_arc: Arc<dyn CloudTransport> = Arc::new(vault.cloud.clone());
    setup_recovery(
        request,
        &vault.session.vault().unwrap(),
        cloud_arc.as_ref(),
        &mut vault.header,
        &vault.vault_id,
    )
    .await
    .expect("setup_recovery must succeed")
}

pub(crate) async fn upload_manifest_backup_for(vault: &TierOneVault) {
    let salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
    let parameters = argon2_parameters_from_json(&vault.header.argon2_params);
    let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(TEST_PASSWORD, None, &salt, &parameters, &mut master).unwrap();
    let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
    let sqlcipher_key = SqlcipherKey::from_slice(keys.sqlcipher_key.expose());
    let manifest_key: [u8; 32] = *keys.manifest_key.expose();
    let staging_root = temp_dir();
    upload_manifest_backup(
        &vault.vault_db_path,
        &sqlcipher_key,
        &crate::crypto::ManifestKey::from_slice(&manifest_key),
        &vault.vault_id,
        &vault.cloud,
        staging_root.path(),
    )
    .await
    .expect("manifest backup upload must succeed");
}

pub(crate) async fn upload_manifest_backup_payload_for(vault: &TierOneVault, payload: &[u8]) {
    let salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
    let parameters = argon2_parameters_from_json(&vault.header.argon2_params);
    let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(TEST_PASSWORD, None, &salt, &parameters, &mut master).unwrap();
    let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
    let manifest_key: [u8; 32] = *keys.manifest_key.expose();
    let wire = encrypt_manifest_backup(
        Zeroizing::new(payload.to_vec()),
        &crate::crypto::ManifestKey::from_slice(&manifest_key),
        &vault.vault_id,
    )
    .unwrap();
    let staging_root = temp_dir();
    let upload_path = staging_root
        .path()
        .join("test-support-manifest-backup.blob");
    tokio::fs::write(&upload_path, &wire)
        .await
        .expect("payload bypass write must succeed");
    vault
        .cloud
        .upload_blob(&upload_path, MANIFEST_BACKUP_BLOB_NAME)
        .await
        .unwrap();
    let _ = tokio::fs::remove_file(&upload_path).await;
}

pub(crate) async fn upload_corrupted_manifest_backup_for(vault: &TierOneVault) {
    upload_manifest_backup_for(vault).await;
    let staging_root = temp_dir();
    let wire_path = staging_root
        .path()
        .join("test-support-corrupt-manifest-backup.blob");
    vault
        .cloud
        .download_blob(MANIFEST_BACKUP_BLOB_NAME, &wire_path, LARGEST_BLOB_BYTES)
        .await
        .expect("manifest backup must exist before corruption");
    let mut wire = tokio::fs::read(&wire_path)
        .await
        .expect("manifest backup wire must be readable");
    let last_index = wire
        .len()
        .checked_sub(1)
        .expect("manifest backup wire must be non-empty");
    wire[last_index] ^= 0x01;
    tokio::fs::write(&wire_path, &wire)
        .await
        .expect("corrupted manifest backup wire must be writable");
    vault
        .cloud
        .upload_blob(&wire_path, MANIFEST_BACKUP_BLOB_NAME)
        .await
        .expect("corrupted manifest backup upload must succeed");
    let _ = tokio::fs::remove_file(&wire_path).await;
}

/// Raw vault key bytes derived from master key — accessible to tests in `crate::tests`.
pub(crate) struct DerivedVaultKeys {
    /// Bytes suitable for `SqlCipherMetadataStore::open/create`.
    pub(crate) sqlcipher_key: [u8; 32],
    /// Bytes for constructing `ManifestKey::from_bytes`.
    pub(crate) manifest_key: [u8; 32],
    /// Bytes for constructing `KeyEncryptionKey::from_bytes`.
    pub(crate) key_encryption_key: [u8; 32],
}

/// Derives all vault keys for a Tier 1 vault using the test password.
pub(crate) fn derive_vault_keys_tier_one(vault: &TierOneVault) -> DerivedVaultKeys {
    let salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
    let parameters = argon2_parameters_from_json(&vault.header.argon2_params);
    let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(TEST_PASSWORD, None, &salt, &parameters, &mut master).unwrap();
    let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
    DerivedVaultKeys {
        sqlcipher_key: *keys.sqlcipher_key.expose(),
        manifest_key: *keys.manifest_key.expose(),
        key_encryption_key: *keys.key_encryption_key.expose(),
    }
}

/// Adds a recovery phrase slot to a Tier 2 vault using the test password and key file.
pub(crate) async fn add_recovery_slot_and_return_phrase_tier_two(
    vault: &mut TierTwoVault,
) -> Zeroizing<String> {
    let key_bytes: [u8; 32] = std::fs::read(&vault.key_file_path)
        .expect("key file must be readable")
        .try_into()
        .expect("key file must be 32 bytes");
    let key_source = MockKeySource::new(key_bytes);
    let request = SetupRecoveryRequest {
        current_password_bytes: TEST_PASSWORD,
        current_key_source: Some(&key_source),
        argon2_params: test_parameters(),
        argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
    };
    let cloud_arc: Arc<dyn CloudTransport> = Arc::new(vault.cloud.clone());
    setup_recovery(
        request,
        &vault.session.vault().unwrap(),
        cloud_arc.as_ref(),
        &mut vault.header,
        &vault.vault_id,
    )
    .await
    .expect("setup_recovery tier 2 must succeed")
}

/// Uploads a manifest backup for a Tier 2 vault using the test password and key file.
pub(crate) async fn upload_manifest_backup_for_tier_two(vault: &TierTwoVault) {
    let key_bytes = std::fs::read(&vault.key_file_path).expect("key file must be readable");
    let key_bytes_32: &[u8; 32] = key_bytes
        .as_slice()
        .try_into()
        .expect("key file must be 32 bytes");
    let salt = decode_base64_32(&vault.header.argon2_salt).unwrap();
    let parameters = argon2_parameters_from_json(&vault.header.argon2_params);
    let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(
        TEST_PASSWORD,
        Some(key_bytes_32),
        &salt,
        &parameters,
        &mut master,
    )
    .unwrap();
    let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
    let sqlcipher_key = SqlcipherKey::from_slice(keys.sqlcipher_key.expose());
    let manifest_key: [u8; 32] = *keys.manifest_key.expose();
    let staging_root = temp_dir();
    upload_manifest_backup(
        &vault.vault_db_path,
        &sqlcipher_key,
        &crate::crypto::ManifestKey::from_slice(&manifest_key),
        &vault.vault_id,
        &vault.cloud,
        staging_root.path(),
    )
    .await
    .expect("tier 2 manifest backup upload must succeed");
}

/// Derives vault keys for any Tier 1 password from a vault header.
///
/// Used in scenario tests that need to re-derive keys after a password change
/// or phrase-based recovery that sets a new password.
pub(crate) fn derive_vault_keys_from_header(
    header: &VaultHeader,
    password: &[u8],
) -> DerivedVaultKeys {
    let salt = decode_base64_32(&header.argon2_salt).unwrap();
    let parameters = argon2_parameters_from_json(&header.argon2_params);
    let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(password, None, &salt, &parameters, &mut master).unwrap();
    let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
    DerivedVaultKeys {
        sqlcipher_key: *keys.sqlcipher_key.expose(),
        manifest_key: *keys.manifest_key.expose(),
        key_encryption_key: *keys.key_encryption_key.expose(),
    }
}

/// Derives vault keys for a Tier 2 password + key-file pair from a vault header.
///
/// Used in scenario tests that need to re-derive keys after a key-file rotation.
pub(crate) fn derive_vault_keys_from_header_tier_two(
    header: &VaultHeader,
    password: &[u8],
    key_bytes: &[u8; 32],
) -> DerivedVaultKeys {
    let salt = decode_base64_32(&header.argon2_salt).unwrap();
    let parameters = argon2_parameters_from_json(&header.argon2_params);
    let mut master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
    derive_master_key_into(password, Some(key_bytes), &salt, &parameters, &mut master).unwrap();
    let keys = SessionKeys::from_master_key_bytes(&master).unwrap();
    DerivedVaultKeys {
        sqlcipher_key: *keys.sqlcipher_key.expose(),
        manifest_key: *keys.manifest_key.expose(),
        key_encryption_key: *keys.key_encryption_key.expose(),
    }
}

/// Returns whether the vault has noted that the cloud still needs its new keys.
pub(crate) async fn cloud_needs_new_keys(session: &SessionManager) -> Option<bool> {
    session
        .get_metadata_store()
        .await
        .expect("the vault must be open")
        .get_meta(crate::storage::cloud::PENDING_POST_RECOVERY_PUSH_META_KEY)
        .await
        .expect("the vault must be readable")
        .map(|value| value == "1")
}

/// A vault in the app's own (test) folder, where unlocking looks for it.
pub(crate) struct VaultOnDisk {
    pub(crate) directory: PathBuf,
    /// A folder that stands for the user's USB drive.
    pub(crate) key_drive: PathBuf,
    pub(crate) vault_db_path: PathBuf,
    pub(crate) header_path: PathBuf,
    /// `None` for a vault with only a password.
    pub(crate) key_file_path: Option<PathBuf>,
    pub(crate) cloud: MockCloudTransport,
    pub(crate) session: SessionManager,
    pub(crate) vault_id: VaultId,
}

impl VaultOnDisk {
    /// Reads the header that is saved on the computer.
    pub(crate) fn saved_header(&self) -> VaultHeader {
        let bytes = std::fs::read(&self.header_path).expect("the saved header must be readable");
        serde_json::from_slice(&bytes).expect("the saved header must be valid")
    }

    /// Unlocks from the files on disk in a new session, as after a restart of the app.
    pub(crate) async fn unlock(
        &self,
        password: &[u8],
        key_file_path: Option<PathBuf>,
    ) -> Result<SessionManager, crate::auth::AuthenticationError> {
        let session = test_session_manager();
        unlock_vault(password, key_file_path, &self.header_path, &session).await?;
        Ok(session)
    }

    /// Syncs the vault with `cloud`, using the keys of the open session.
    pub(crate) async fn sync_with(
        &self,
        cloud: &dyn CloudTransport,
    ) -> Result<crate::storage::PushReport, crate::storage::SyncError> {
        let store = self.open_store().await;
        let staging_dir = self.directory.join("staging");
        crate::storage::push_vault(
            &self.vault_db_path,
            &self.sqlcipher_key().await,
            &self.manifest_key().await,
            &store,
            cloud,
            &self.saved_header(),
            &staging_dir,
            &crate::storage::SyncConfig::default(),
            None,
        )
        .await
    }

    /// Returns the open database.
    pub(crate) async fn open_store(&self) -> Arc<crate::storage::SqlCipherMetadataStore> {
        self.session
            .get_metadata_store()
            .await
            .expect("the vault must be open")
    }

    /// Returns the key of the database in the open session.
    pub(crate) async fn sqlcipher_key(&self) -> SqlcipherKey {
        self.session
            .with_sqlcipher_key(SqlcipherKey::from_slice)
            .await
            .expect("the vault must be open")
    }

    /// Returns the key of the manifest backup in the open session.
    pub(crate) async fn manifest_key(&self) -> crate::crypto::ManifestKey {
        self.session
            .with_manifest_key(|key| crate::crypto::ManifestKey::from_bytes(*key))
            .await
            .expect("the vault must be open")
    }

    /// Fetches the vault from the cloud on a second device, and opens it there with
    /// [`TEST_PASSWORD`] and the same key file. The vault must have been synced.
    pub(crate) async fn fetch_on_second_device(&self) -> VaultOnDisk {
        let second_computer = temp_dir().keep();
        let directory = second_computer.join("vault");
        let vault_db_path = directory.join("vault.db");
        let header_path = directory.join("vault-header.json");
        let key_drive = temp_dir().keep();
        let key_file_path = self.key_file_path.as_ref().map(|path| {
            let copy = key_drive.join("first.key");
            std::fs::copy(path, &copy).expect("the key file must be copied");
            copy
        });
        let session = test_session_manager();
        let key_source = key_file_path.clone().map(crate::auth::FileKeySource::new);
        recover_vault(
            RecoverVaultRequest {
                password_bytes: TEST_PASSWORD,
                key_source: key_source.as_ref().map(|source| source as _),
                vault_db_path: vault_db_path.clone(),
                vault_header: None,
            },
            &session,
            &self.cloud,
        )
        .await
        .expect("the vault must be fetched");
        VaultOnDisk {
            directory,
            key_drive,
            vault_db_path,
            header_path,
            key_file_path,
            cloud: self.cloud.clone(),
            session,
            vault_id: self.vault_id,
        }
    }
}

/// Creates a vault in the app's own (test) folder.
pub(crate) async fn create_vault_on_disk(tier: Tier) -> VaultOnDisk {
    let vault_uuid = uuid::Uuid::new_v4();
    let vault_db_path = crate::ui::vault_paths::vault_db_path(&vault_uuid.to_string());
    let directory = vault_db_path
        .parent()
        .expect("the database is in a folder")
        .to_path_buf();
    let key_drive = temp_dir().keep();
    let key_file_path = (tier == Tier::Two).then(|| key_drive.join("first.key"));
    let cloud = MockCloudTransport::new();
    let session = test_session_manager();
    let request = CreateVaultRequest {
        tier,
        password_bytes: TEST_PASSWORD,
        target_key_file_path: key_file_path.clone(),
        vault_db_path: vault_db_path.clone(),
        argon2_params: Argon2Params::DEFAULT,
        chunk_size_bytes: TEST_CHUNK_SIZE_BYTES,
        epoch_buffer_enabled: CreateVaultRequest::DEFAULT_EPOCH_BUFFER_ENABLED,
        vault_name: Some("On disk".to_owned()),
        suggested_vault_id: Some(vault_uuid),
        primary_destination: None,
    };
    let vault_id = create_vault(request, &session, &cloud)
        .await
        .expect("create_vault must succeed");
    VaultOnDisk {
        header_path: directory.join("vault-header.json"),
        directory,
        key_drive,
        vault_db_path,
        key_file_path,
        cloud,
        session,
        vault_id,
    }
}

/// Opens a file as a virus scanner or backup program does. Only Windows then refuses others.
#[cfg(windows)]
pub(crate) fn hold_open(path: &std::path::Path, others_may: u32) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(others_may)
        .open(path)
        .unwrap()
}

/// Links a folder to another place, as a user does who moves it to a bigger drive.
pub(crate) fn link_folder(link: &std::path::Path, target: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let mut make_link = std::process::Command::new("cmd");
        make_link.args(["/C", "mklink", "/J"]).arg(link).arg(target);
        assert!(make_link.output().unwrap().status.success());
    }
}

/// What the app has instead of a connection when a vault has no storage: `is_configured()` is
/// `false`, and every upload fails.
#[derive(Debug, Default)]
pub(crate) struct LocalOnlyCloudTransport;

#[async_trait::async_trait]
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

    async fn list_blobs(&self, _remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        Ok(Vec::new())
    }

    fn is_configured(&self) -> bool {
        false
    }
}
