//! Scenario tests: the connection drops while new keys are sent to the cloud (Use Case 3).
//!
//! The vault header and the manifest backup are separate files, and the backup can only be opened with
//! the keys that belong to the header. Wherever the upload stops, the copy in the cloud must still open
//! with the old or the new password, because the computer can be lost right after that.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;

use super::scenarios_destinations::StopsAnswering;
use super::scenarios_key_change::{
    FullCloud, change_test_password, recover_test_vault_with, rotate_test_key_file,
    set_up_test_recovery,
};
use super::scenarios_two_devices::{
    CloudWithEvent, Event, add_waiting_file, back_up, contents_of, create_vault_on_two_devices,
    restore,
};
use crate::auth::ceremonies::test_support::*;
use crate::auth::{AuthenticationError, FileKeySource, RecoverVaultRequest, Tier, recover_vault};
use crate::storage::cloud::folder_check::{check_folder_before_writing, forget_seen_manifest};
use crate::storage::cloud::key_upload::download_manifest_to_pull;
use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
use crate::storage::cloud::{
    CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME, ManifestBackupSyncError,
    VAULT_HEADER_BLOB_NAME,
};
use crate::storage::sqlcipher::open_sqlcipher;
use crate::storage::{SqlCipherMetadataStore, SyncError};

/// A cloud that remembers what it held after every change. The connection can be lost at each of those
/// moments, so each of them must be a copy that opens.
struct CloudWithHistory {
    cloud: MockCloudTransport,
    history: tokio::sync::Mutex<Vec<(String, Contents)>>,
}

/// The files in a cloud.
type Contents = BTreeMap<String, Vec<u8>>;

impl CloudWithHistory {
    fn of(cloud: &MockCloudTransport) -> Self {
        Self {
            cloud: cloud.clone(),
            history: tokio::sync::Mutex::default(),
        }
    }

    async fn remember(&self, change: String) {
        let contents = contents_of(&self.cloud).await;
        self.history.lock().await.push((change, contents));
    }

    /// Checks that the copy opened after every change with the old or the new login, and in the end
    /// with the new one, and that nothing is left behind.
    async fn assert_always_opens(self, old_login: &Login, new_login: &Login, blob_name: &String) {
        let history = self.history.into_inner();
        let changes: Vec<&String> = history.iter().map(|(change, _)| change).collect();
        assert!(changes.len() >= 4, "new keys take four steps: {changes:?}");
        let mut opens_with_new_login = false;
        for (step, (_, contents)) in history.iter().enumerate() {
            let when = format!("after step {} of {changes:?}", step + 1);
            let copy = MockCloudTransport::new();
            restore(&copy, contents).await;
            let blobs = match fetch(&copy, new_login).await {
                Ok(blobs) => {
                    opens_with_new_login = true;
                    blobs
                }
                Err(new_error) if !opens_with_new_login => {
                    fetch(&copy, old_login).await.unwrap_or_else(|old_error| {
                        panic!("{when}: nobody can open it: {new_error:?}, {old_error:?}")
                    })
                }
                Err(error) => panic!("{when}: the new login stopped working: {error:?}"),
            };
            assert!(blobs.contains(blob_name), "{when}: a file is missing");
        }
        assert!(opens_with_new_login, "{changes:?}");
        assert!(next_manifests_in(&self.cloud).await.is_empty());
        assert!(fetch(&self.cloud, old_login).await.is_err());
    }
}

#[async_trait]
impl CloudTransport for CloudWithHistory {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        self.cloud.upload_blob(local_path, remote_path).await?;
        self.remember(format!("upload {remote_path}")).await;
        Ok(())
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        self.cloud
            .download_blob(remote_path, local_path, largest_size)
            .await
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.delete_for_good(remote_path).await?;
        self.remember(format!("delete {remote_path}")).await;
        Ok(())
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.move_to_trash(remote_path).await?;
        self.remember(format!("delete {remote_path}")).await;
        Ok(())
    }

    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        self.cloud.look_up(remote_paths).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        self.cloud.list_blobs(remote_prefix).await
    }
}

/// A cloud where the connection is lost after a number of changes, and stays lost.
struct CloudThatDisconnects {
    cloud: MockCloudTransport,
    /// `None` when the connection is lost.
    changes_left: Mutex<Option<usize>>,
}

impl CloudThatDisconnects {
    fn after(changes: usize, cloud: &MockCloudTransport) -> Self {
        Self {
            cloud: cloud.clone(),
            changes_left: Mutex::new(Some(changes)),
        }
    }

    fn is_connected(&self) -> bool {
        self.changes_left.lock().unwrap().is_some()
    }

    fn check_connection(&self) -> Result<(), CloudTransportError> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(CloudTransportError::AuthenticationFailed)
        }
    }

    fn count_change(&self) -> Result<(), CloudTransportError> {
        let mut changes_left = self.changes_left.lock().unwrap();
        *changes_left = changes_left.and_then(|left| left.checked_sub(1));
        drop(changes_left);
        self.check_connection()
    }
}

#[async_trait]
impl CloudTransport for CloudThatDisconnects {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        self.count_change()?;
        self.cloud.upload_blob(local_path, remote_path).await
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        self.check_connection()?;
        self.cloud
            .download_blob(remote_path, local_path, largest_size)
            .await
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.count_change()?;
        self.cloud.delete_for_good(remote_path).await
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.count_change()?;
        self.cloud.move_to_trash(remote_path).await
    }

    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        self.check_connection()?;
        self.cloud.look_up(remote_paths).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        self.check_connection()?;
        self.cloud.list_blobs(remote_prefix).await
    }
}

/// A password, and the key file that belongs to it.
pub(super) type Login = (&'static [u8], Option<PathBuf>);

/// Fetches the vault on a new computer, and returns the names of the blobs on its list.
async fn fetch(
    cloud: &dyn CloudTransport,
    (password, key_file): &Login,
) -> Result<Vec<String>, AuthenticationError> {
    let directory = temp_dir();
    let session = test_session_manager();
    let key_source = key_file.clone().map(FileKeySource::new);
    recover_vault(
        RecoverVaultRequest {
            password_bytes: password,
            key_source: key_source.as_ref().map(|source| source as _),
            vault_db_path: directory.path().join("vault.db"),
            vault_header: None,
        },
        &session,
        cloud,
    )
    .await?;
    let blobs = session
        .get_metadata_store()
        .await
        .expect("the vault must be open")
        .list_sync_chunks()
        .await
        .expect("the list must be readable");
    session.lock().await;
    Ok(blobs.into_iter().map(|blob| blob.blob_name).collect())
}

const OLD_LOGIN: Login = (TEST_PASSWORD, None);
const NEW_LOGIN: Login = (TEST_NEW_PASSWORD, None);

/// Returns the paths of the manifests in the cloud that belong to an unfinished key change.
async fn next_manifests_in(cloud: &MockCloudTransport) -> Vec<String> {
    let mut paths = cloud.list_blobs("manifest/").await.unwrap();
    paths.retain(|path| path != MANIFEST_BACKUP_BLOB_NAME);
    paths
}

/// Changes the password, and drops the connection before the usual manifest is sent. Then the cloud has
/// the new header, and the old manifest beside the next one.
async fn change_password_until_the_usual_manifest(vault: &VaultOnDisk) {
    let cloud = CloudThatDisconnects::after(2, &vault.cloud);
    let result = change_test_password(vault, &cloud, None).await;
    assert!(matches!(result, Ok(false)), "{result:?}");
    assert_eq!(next_manifests_in(&vault.cloud).await.len(), 1);
    assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(true));
}

/// Rotates the key file, and returns the logins from before and after. The new key file takes the place of
/// the old one, so it can be rotated again.
pub(super) async fn rotate(
    vault: &VaultOnDisk,
    cloud: &dyn CloudTransport,
) -> (Login, Login, bool) {
    let key_file = vault.key_file_path.clone().unwrap();
    let old_key_file = key_file.with_extension("old");
    std::fs::copy(&key_file, &old_key_file).unwrap();
    let (new_key_file, result) = rotate_test_key_file(vault, cloud).await;
    let cloud_has_new_keys = result.expect("the key file must change");
    std::fs::rename(new_key_file, &key_file).unwrap();
    (
        (TEST_PASSWORD, Some(old_key_file)),
        (TEST_PASSWORD, Some(key_file)),
        cloud_has_new_keys,
    )
}

/// Creates a vault with one synced file, and returns the name of its blob too.
async fn create_synced_vault(tier: Tier) -> (VaultOnDisk, String) {
    let vault = create_vault_on_disk(tier).await;
    let blob_name = add_waiting_file(&vault).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    (vault, blob_name)
}

#[tokio::test(flavor = "multi_thread")]
async fn test_copy_opens_at_every_moment_of_a_password_change() {
    let (vault, blob_name) = create_synced_vault(Tier::One).await;
    let cloud = CloudWithHistory::of(&vault.cloud);

    let result = change_test_password(&vault, &cloud, None).await;

    assert!(matches!(result, Ok(true)), "{result:?}");
    cloud
        .assert_always_opens(&OLD_LOGIN, &NEW_LOGIN, &blob_name)
        .await;
}

/// The password was changed without a connection, so the next sync sends the new keys.
#[tokio::test(flavor = "multi_thread")]
async fn test_copy_opens_at_every_moment_of_a_sync_with_new_keys() {
    let (vault, blob_name) = create_synced_vault(Tier::One).await;
    change_test_password(&vault, &FullCloud::of(&vault.cloud), None)
        .await
        .expect("the password must change while the upload fails");
    add_waiting_file(&vault).await;
    let cloud = CloudWithHistory::of(&vault.cloud);

    vault.sync_with(&cloud).await.expect("sync");

    cloud
        .assert_always_opens(&OLD_LOGIN, &NEW_LOGIN, &blob_name)
        .await;
}

/// After an interrupted change, the header in the cloud needs the next manifest. A second change must
/// not take that away before its own header is there.
#[tokio::test(flavor = "multi_thread")]
async fn test_copy_opens_at_every_moment_of_a_change_after_an_interrupted_one() {
    let (vault, blob_name) = create_synced_vault(Tier::Two).await;
    let interrupted = CloudThatDisconnects::after(2, &vault.cloud);
    let (_, _, cloud_has_new_keys) = rotate(&vault, &interrupted).await;
    assert!(!cloud_has_new_keys);
    let cloud = CloudWithHistory::of(&vault.cloud);

    let (second_login, third_login, cloud_has_new_keys) = rotate(&vault, &cloud).await;

    assert!(cloud_has_new_keys);
    cloud
        .assert_always_opens(&second_login, &third_login, &blob_name)
        .await;
}

/// A backup gets its new keys with the next sync.
#[tokio::test(flavor = "multi_thread")]
async fn test_copy_opens_at_every_moment_when_a_backup_gets_new_keys() {
    let (vault, blob_name) = create_synced_vault(Tier::One).await;
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    change_test_password(&vault, &FullCloud::of(&vault.cloud), None)
        .await
        .expect("the password must change");

    let cloud = CloudWithHistory::of(&backup);
    assert_eq!(back_up(&vault, &cloud).await.expect("backup"), 0);
    cloud
        .assert_always_opens(&OLD_LOGIN, &NEW_LOGIN, &blob_name)
        .await;
}

/// Wherever a change stops, the vault must know that the cloud isn't complete, and the next sync must
/// finish it.
#[tokio::test(flavor = "multi_thread")]
async fn test_next_sync_finishes_a_key_change_that_was_interrupted_anywhere() {
    let (vault, blob_name) = create_synced_vault(Tier::Two).await;
    let mut changes = 0;
    loop {
        let when = format!("stopped after {changes} changes");
        let cloud = CloudThatDisconnects::after(changes, &vault.cloud);
        let (_, new_login, cloud_has_new_keys) = rotate(&vault, &cloud).await;
        if cloud.is_connected() {
            break;
        }
        assert_eq!(
            cloud_has_new_keys,
            changes == 3,
            "{when}: only the removal of the next manifest is missing after three"
        );
        assert_eq!(
            cloud_needs_new_keys(&vault.session).await,
            Some(!cloud_has_new_keys),
            "{when}"
        );

        vault.sync_with(&vault.cloud).await.expect("the next sync");

        assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(false));
        assert!(next_manifests_in(&vault.cloud).await.is_empty(), "{when}");
        let blobs = fetch(&vault.cloud, &new_login).await.expect("it must open");
        assert!(blobs.contains(&blob_name), "{when}: a file is missing");
        changes += 1;
    }
    assert_eq!(changes, 4);
}

/// A lock waits for a key change. So a cloud that takes the connection but says nothing must not hold it back forever.
/// The time is only simulated.
#[tokio::test]
async fn test_key_change_ends_when_the_cloud_says_nothing_any_more() {
    let mut outcomes = Vec::new();
    while outcomes.last() != Some(&Some(true)) {
        let answers = outcomes.len();
        assert!(answers < 50, "it never works: {outcomes:?}");
        let vault = create_vault_on_disk(Tier::One).await;
        vault.sync_with(&vault.cloud).await.unwrap();
        let cloud = StopsAnswering::after(answers, &vault.cloud);
        tokio::time::pause();
        let started = tokio::time::Instant::now();

        let has_new_keys = change_test_password(&vault, &cloud, None).await.ok();

        let took = started.elapsed();
        tokio::time::resume();
        assert!(took < Duration::from_secs(16 * 60), "{answers}: {took:?}");
        if has_new_keys.is_some() {
            let needs_sync = cloud_needs_new_keys(&vault.session).await;
            assert_eq!(has_new_keys, needs_sync.map(|needs_sync| !needs_sync));
        }
        outcomes.push(has_new_keys);
        vault.session.lock().await;
    }
    // First nothing is changed, then only the cloud isn't complete, and then everything has worked.
    assert_eq!(outcomes.first(), Some(&None));
    assert!(outcomes.contains(&Some(false)), "{outcomes:?}");
}

/// If a backup keeps its old keys, both parts of it are old, and the window must show that.
#[tokio::test(flavor = "multi_thread")]
async fn test_interrupted_backup_of_new_keys_shows_a_failure_until_it_is_finished() {
    let vault = create_vault_on_disk(Tier::One).await;
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    let with_old_keys = contents_of(&backup).await;
    change_test_password(&vault, &FullCloud::of(&vault.cloud), None)
        .await
        .expect("the password must change");
    let store = vault.open_store().await;

    let cloud = CloudThatDisconnects::after(0, &backup);
    assert_eq!(back_up(&vault, &cloud).await.expect("backup"), 2);
    assert!(contents_of(&backup).await == with_old_keys);
    assert_eq!(
        store.get_backup_failure_counts().await.unwrap(),
        [("backup".to_owned(), 2)]
    );

    let cloud = CloudThatDisconnects::after(2, &backup);
    assert!(back_up(&vault, &cloud).await.expect("backup") > 0);
    assert_eq!(next_manifests_in(&backup).await.len(), 1);

    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    assert!(store.get_backup_failure_counts().await.unwrap().is_empty());
    assert!(next_manifests_in(&backup).await.is_empty());
    fetch(&backup, &NEW_LOGIN)
        .await
        .expect("the backup must open with the new password");
}

/// The user can fetch the vault on a new computer when the change stopped halfway, for example because
/// the old computer broke. That computer must then finish it.
#[tokio::test(flavor = "multi_thread")]
async fn test_device_that_fetched_an_unfinished_key_change_finishes_it() {
    let vault = create_vault_on_disk(Tier::Two).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let interrupted = CloudThatDisconnects::after(2, &vault.cloud);
    let (new_key_file, result) = rotate_test_key_file(&vault, &interrupted).await;
    result.expect("the key file must change");
    std::fs::rename(new_key_file, vault.key_file_path.as_ref().unwrap()).unwrap();

    let other = vault.fetch_on_second_device().await;
    assert_eq!(cloud_needs_new_keys(&other.session).await, Some(true));
    let blob_name = add_waiting_file(&other).await;
    other
        .sync_with(&other.cloud)
        .await
        .expect("the sync must finish the change");

    assert_eq!(cloud_needs_new_keys(&other.session).await, Some(false));
    assert!(next_manifests_in(&other.cloud).await.is_empty());
    let login: Login = (TEST_PASSWORD, vault.key_file_path.clone());
    let blobs = fetch(&other.cloud, &login).await.expect("it must open");
    assert!(blobs.contains(&blob_name));
    let result = vault.sync_with(&vault.cloud).await;
    assert!(
        matches!(result, Err(SyncError::Conflict(_))),
        "the first device must notice the new file: {result:?}"
    );
}

/// The same with a backup, when the vault is recovered from it. The storage of the vault already had the
/// new keys, so the list of files in the backup doesn't say that something is missing.
#[tokio::test(flavor = "multi_thread")]
async fn test_device_that_fetched_an_unfinished_backup_finishes_it() {
    let (mut vault, blob_name) = create_synced_vault(Tier::Two).await;
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    let (_, new_login, cloud_has_new_keys) = rotate(&vault, &vault.cloud).await;
    assert!(cloud_has_new_keys);
    let interrupted = CloudThatDisconnects::after(2, &backup);
    assert!(back_up(&vault, &interrupted).await.expect("backup") > 0);
    vault.cloud = backup;

    let other = vault.fetch_on_second_device().await;
    assert_eq!(cloud_needs_new_keys(&other.session).await, Some(true));
    other
        .sync_with(&other.cloud)
        .await
        .expect("the sync must finish the change");

    assert_eq!(cloud_needs_new_keys(&other.session).await, Some(false));
    assert!(next_manifests_in(&other.cloud).await.is_empty());
    let blobs = fetch(&other.cloud, &new_login).await.expect("it must open");
    assert!(blobs.contains(&blob_name));
}

/// After a fetch from an unfinished backup, the keys can change again before the first sync, and a
/// recovery with the phrase always does that. The old manifest there is no sync of another device.
#[tokio::test(flavor = "multi_thread")]
async fn test_key_change_after_fetching_an_unfinished_backup_reaches_the_storage() {
    let (mut vault, blob_name) = create_synced_vault(Tier::Two).await;
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    rotate(&vault, &vault.cloud).await;
    let interrupted = CloudThatDisconnects::after(2, &backup);
    assert!(back_up(&vault, &interrupted).await.expect("backup") > 0);
    vault.cloud = backup;
    let other = vault.fetch_on_second_device().await;

    let (_, new_login, cloud_has_new_keys) = rotate(&other, &other.cloud).await;

    assert!(cloud_has_new_keys, "the storage must get the new keys");
    let blobs = fetch(&other.cloud, &new_login).await.expect("it must open");
    assert!(blobs.contains(&blob_name));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_recovery_phrase_with_an_unfinished_backup_reaches_the_storage() {
    let (mut vault, blob_name) = create_synced_vault(Tier::Two).await;
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    rotate(&vault, &vault.cloud).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the phrase must be given out");
    let interrupted = CloudThatDisconnects::after(2, &backup);
    assert!(back_up(&vault, &interrupted).await.expect("backup") > 0);
    vault.session.lock().await;
    vault.session = test_session_manager();
    vault.cloud = backup;
    // The computer is lost, so the recovery fetches the vault from the backup.
    std::fs::remove_file(&vault.vault_db_path).expect("the database must be removed");
    let new_key_file = vault.key_drive.join("recovered.key");

    recover_test_vault_with(
        &vault,
        &phrase,
        new_key_file.clone(),
        &vault.session,
        &vault.cloud,
    )
    .await
    .expect("the phrase must open the backup");

    assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(false));
    let new_login: Login = (TEST_NEW_PASSWORD, Some(new_key_file));
    let blobs = fetch(&vault.cloud, &new_login).await.expect("it must open");
    assert!(blobs.contains(&blob_name));
    assert!(next_manifests_in(&vault.cloud).await.is_empty());
}

/// The user keeps the vault from the first device, and its sync is interrupted. Another device with the
/// same keys then gets a conflict, and must be able to pull what the first device has sent.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_reads_the_next_manifest_if_it_is_newer() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let blob_name = add_waiting_file(&first).await;
    first.sync_with(&first.cloud).await.expect("sync");
    let third = first.fetch_on_second_device().await;
    change_test_password(&third, &third.cloud, None)
        .await
        .expect("the password must change");
    first
        .cloud
        .delete_for_good(VAULT_HEADER_BLOB_NAME)
        .await
        .unwrap();
    add_waiting_file(&first).await;
    let interrupted = CloudThatDisconnects::after(2, &first.cloud);
    let result = first.sync_with(&interrupted).await;
    assert!(result.is_err(), "{result:?}");
    let result = second.sync_with(&second.cloud).await;
    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");

    let pulled = pull(&second).await.expect("the pull must work");
    assert!(pulled.contains(&blob_name));
}

/// The next manifest of this device's own key change is older than the vault here. A pull must not put
/// it in place of the vault.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_does_not_read_a_next_manifest_that_is_not_newer() {
    let (vault, _) = create_synced_vault(Tier::One).await;
    change_password_until_the_usual_manifest(&vault).await;
    add_waiting_file(&vault).await;

    let result = pull(&vault).await;

    assert!(
        matches!(result, Err(ManifestBackupSyncError::CryptoFailed)),
        "{result:?}"
    );
}

/// Downloads the manifest that a pull puts in place of the vault, and returns the blobs on its list.
async fn pull(vault: &VaultOnDisk) -> Result<Vec<String>, ManifestBackupSyncError> {
    let store = vault.open_store().await;
    let staging_dir = vault.directory.join("staging");
    let header = vault.saved_header();
    let sqlcipher_key = vault.sqlcipher_key().await;
    let manifest_key = vault.manifest_key().await;
    let stored_copy = check_folder_before_writing(
        &vault.cloud,
        &staging_dir,
        &header,
        &store,
        &manifest_key,
        &sqlcipher_key,
    )
    .await
    .expect("the check must allow it");
    let pulled_path = vault.directory.join("pulled.db");
    download_manifest_to_pull(
        &stored_copy,
        &vault.cloud,
        &staging_dir,
        &crate::crypto::ManifestKey::from_slice(&manifest_key.with_exposed(|bytes| *bytes)),
        &vault.vault_id,
        &header.argon2_salt,
        &pulled_path,
        &sqlcipher_key,
    )
    .await?;
    let pulled = SqlCipherMetadataStore::open_with_bytes(
        &pulled_path,
        &sqlcipher_key.with_exposed(|bytes| *bytes),
    )
    .await
    .expect("the pulled database must open");
    let blobs = pulled.list_sync_chunks().await.expect("the list");
    Ok(blobs.into_iter().map(|blob| blob.blob_name).collect())
}

/// Two devices can change the keys at almost the same time. If one of them cleans up, the next manifest
/// of the other must stay: its header may already be there.
#[tokio::test(flavor = "multi_thread")]
async fn test_clean_up_keeps_the_next_manifest_of_another_device() {
    let (first, _) = create_synced_vault(Tier::Two).await;
    let interrupted = CloudThatDisconnects::after(3, &first.cloud);
    rotate(&first, &interrupted).await;
    let of_first_device = next_manifests_in(&first.cloud).await;
    assert_eq!(of_first_device.len(), 1);
    let second = first.fetch_on_second_device().await;
    let interrupted = CloudThatDisconnects::after(1, &second.cloud);
    rotate(&second, &interrupted).await;
    let mut of_second_device = next_manifests_in(&first.cloud).await;
    of_second_device.retain(|path| !of_first_device.contains(path));
    assert_eq!(of_second_device.len(), 1);

    first.sync_with(&first.cloud).await.expect("sync");

    assert_eq!(next_manifests_in(&first.cloud).await, of_second_device);
}

/// The computer can be lost when everything has the new keys, and only the next manifest is left. Then
/// nothing says that the change wasn't finished, but a sync on the new computer must still remove it.
#[tokio::test(flavor = "multi_thread")]
async fn test_next_manifest_that_was_left_behind_is_removed_by_a_sync_of_another_device() {
    let (vault, _) = create_synced_vault(Tier::Two).await;
    let interrupted = CloudThatDisconnects::after(3, &vault.cloud);
    rotate(&vault, &interrupted).await;
    assert_eq!(next_manifests_in(&vault.cloud).await.len(), 1);

    let other = vault.fetch_on_second_device().await;
    other.sync_with(&other.cloud).await.expect("sync");

    assert!(next_manifests_in(&other.cloud).await.is_empty());
}

/// Forgets which copy the vault saw last in its storage, as when it gets another storage.
async fn forget_the_storage(vault: &VaultOnDisk) {
    let connection = open_sqlcipher(&vault.vault_db_path, &vault.sqlcipher_key().await).unwrap();
    forget_seen_manifest(&connection).unwrap();
}

/// Returns whether the blob still waits to be uploaded.
fn is_waiting(vault: &VaultOnDisk, blob_name: &str) -> bool {
    let pending = vault.directory.join("staging/pending");
    pending.join(format!("{blob_name}.blob")).exists()
}

/// An old backup becomes the storage of the vault on two devices, and both sync at almost the same time.
/// The last one gets a conflict, and then its own files must still wait for the next sync.
#[tokio::test(flavor = "multi_thread")]
async fn test_conflict_while_old_keys_are_replaced_keeps_the_waiting_files() {
    let (first, _) = create_synced_vault(Tier::Two).await;
    let storage = MockCloudTransport::new();
    assert_eq!(back_up(&first, &storage).await.expect("backup"), 0);
    let before = contents_of(&storage).await;
    rotate(&first, &first.cloud).await;
    let second = first.fetch_on_second_device().await;
    forget_the_storage(&first).await;
    forget_the_storage(&second).await;
    add_waiting_file(&second).await;
    second.sync_with(&storage).await.expect("sync");
    let after_the_sync = contents_of(&storage).await;
    restore(&storage, &before).await;
    let own_blob_name = add_waiting_file(&first).await;

    let cloud = CloudWithEvent {
        cloud: storage,
        path_prefix: "manifest/manifest-backup-",
        event: Event::OtherDeviceSyncs(after_the_sync),
    };
    let result = first.sync_with(&cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    assert!(is_waiting(&first, &own_blob_name));
}

/// An upload of files can take hours. If the user puts the copy with the old password back meanwhile, by
/// deleting the header and syncing the other device, the files from there must not be overwritten.
#[tokio::test(flavor = "multi_thread")]
async fn test_old_keys_that_come_back_while_files_are_uploaded_are_not_replaced() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    let blob_name = add_waiting_file(&second).await;
    second.sync_with(&second.cloud).await.expect("sync");
    let after_the_sync = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;
    change_test_password(&first, &FullCloud::of(&first.cloud), None)
        .await
        .expect("the password must change while the upload fails");
    forget_the_storage(&first).await;
    add_waiting_file(&first).await;

    let cloud = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: "vault/",
        event: Event::OtherDeviceSyncs(after_the_sync),
    };
    let result = first.sync_with(&cloud).await;

    assert!(
        matches!(result, Err(SyncError::OldKeysSyncedElsewhere)),
        "the user must choose: {result:?}"
    );
    let blobs = fetch(&first.cloud, &OLD_LOGIN).await.expect("it must open");
    assert!(blobs.contains(&blob_name), "the new file must be listed");
}

/// Sending the next manifest takes time. If a device with the old password syncs a new file meanwhile,
/// the new header and manifest would take it off the list.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_synced_while_the_next_manifest_is_sent_is_not_lost() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    let blob_name = add_waiting_file(&second).await;
    second.sync_with(&second.cloud).await.expect("sync");
    let after_the_sync = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;

    let cloud = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: "manifest/manifest-backup-",
        event: Event::OtherDeviceSyncs(after_the_sync),
    };
    let result = change_test_password(&first, &cloud, None).await;

    assert!(matches!(result, Ok(false)), "{result:?}");
    let blobs = fetch(&first.cloud, &OLD_LOGIN).await.expect("it must open");
    assert!(blobs.contains(&blob_name), "the new file must be listed");
    let result = first.sync_with(&first.cloud).await;
    assert!(
        matches!(result, Err(SyncError::OldKeysSyncedElsewhere)),
        "the user must choose: {result:?}"
    );
}

/// The user has deleted the header of a copy with other keys, to keep the vault from these two devices.
/// If both sync at almost the same time, the one that comes last must notice the new file of the other.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_of_a_device_with_the_same_keys_while_the_next_manifest_is_sent_is_a_conflict() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let third = first.fetch_on_second_device().await;
    change_test_password(&third, &third.cloud, None)
        .await
        .expect("the password must change");
    first
        .cloud
        .delete_for_good(VAULT_HEADER_BLOB_NAME)
        .await
        .unwrap();
    let before = contents_of(&first.cloud).await;
    let blob_name = add_waiting_file(&second).await;
    second.sync_with(&second.cloud).await.expect("sync");
    let after_the_sync = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;
    let own_blob_name = add_waiting_file(&first).await;

    let cloud = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: "manifest/manifest-backup-",
        event: Event::OtherDeviceSyncs(after_the_sync),
    };
    let result = first.sync_with(&cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    let blobs = fetch(&first.cloud, &OLD_LOGIN).await.expect("it must open");
    assert!(blobs.contains(&blob_name), "the new file must be listed");
    assert!(next_manifests_in(&first.cloud).await.is_empty());
    assert!(is_waiting(&first, &own_blob_name));
}

/// The next manifest of this device's keys can be in the cloud while the header there still has the old
/// ones. It must not hide that another device has synced since.
#[tokio::test(flavor = "multi_thread")]
async fn test_unused_next_manifest_does_not_hide_a_sync_of_another_device() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let cloud = CloudThatDisconnects::after(1, &first.cloud);
    change_test_password(&first, &cloud, None)
        .await
        .expect("the password must change");
    assert_eq!(next_manifests_in(&first.cloud).await.len(), 1);
    add_waiting_file(&second).await;
    second
        .sync_with(&second.cloud)
        .await
        .expect("the header still has the old password");

    let result = first.sync_with(&first.cloud).await;

    assert!(
        matches!(result, Err(SyncError::OldKeysSyncedElsewhere)),
        "{result:?}"
    );
}

/// The next manifest can stay when everything else is done, and gets older with each sync. If the usual
/// one can't be reached for a moment, the older one must not take its place.
#[tokio::test(flavor = "multi_thread")]
async fn test_next_manifest_is_not_used_when_the_usual_one_cannot_be_reached() {
    let (vault, _) = create_synced_vault(Tier::One).await;
    let interrupted = CloudThatDisconnects::after(3, &vault.cloud);
    let result = change_test_password(&vault, &interrupted, None).await;
    assert!(matches!(result, Ok(true)), "{result:?}");
    assert_eq!(next_manifests_in(&vault.cloud).await.len(), 1);

    vault
        .cloud
        .inject_failure(MANIFEST_BACKUP_BLOB_NAME, CloudTransportErrorKind::Timeout)
        .await;
    let fetched = fetch(&vault.cloud, &NEW_LOGIN).await;

    assert!(
        !matches!(
            fetched,
            Ok(_) | Err(AuthenticationError::InvalidCredentials)
        ),
        "{fetched:?}"
    );
}

/// The connection is lost while the next manifest is read. That is no reason to say that the password
/// is wrong, or to take the copy for a damaged one.
#[tokio::test(flavor = "multi_thread")]
async fn test_next_manifest_that_cannot_be_reached_is_not_a_wrong_password() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    change_password_until_the_usual_manifest(&vault).await;
    let next_manifest = next_manifests_in(&vault.cloud).await.remove(0);
    let fail_once = || {
        vault
            .cloud
            .inject_failure(&next_manifest, CloudTransportErrorKind::Timeout)
    };

    fail_once().await;
    let fetched = fetch(&vault.cloud, &NEW_LOGIN).await;
    assert!(
        !matches!(
            fetched,
            Ok(_) | Err(AuthenticationError::InvalidCredentials)
        ),
        "{fetched:?}"
    );
    fail_once().await;
    let synced = vault.sync_with(&vault.cloud).await;
    assert!(synced.is_err(), "the storage can't be checked: {synced:?}");

    let wrong_login: Login = (TEST_WRONG_PASSWORD, None);
    let fetched = fetch(&vault.cloud, &wrong_login).await;
    assert!(
        matches!(fetched, Err(AuthenticationError::InvalidCredentials)),
        "{fetched:?}"
    );
}

/// The header without a manifest that fits it: versions up to 0.1.10 could leave that behind.
#[tokio::test(flavor = "multi_thread")]
async fn test_unfinished_key_change_without_a_next_manifest_is_repaired_by_a_sync() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    change_password_until_the_usual_manifest(&vault).await;
    let next_manifest = next_manifests_in(&vault.cloud).await.remove(0);
    vault.cloud.delete_for_good(&next_manifest).await.unwrap();

    let recovery = set_up_test_recovery(&vault, TEST_NEW_PASSWORD).await;
    assert!(
        matches!(recovery, Err(AuthenticationError::SyncNeeded)),
        "the phrase could not open the copy: {recovery:?}"
    );
    vault.sync_with(&vault.cloud).await.expect("sync");

    fetch(&vault.cloud, &NEW_LOGIN)
        .await
        .expect("the copy must open");
}
