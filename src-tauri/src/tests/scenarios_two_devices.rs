//! Scenario tests: the password or key file is changed on one device, while another one still has
//! the old keys (Use Case 2 — Cross-Device Access).
//!
//! The device with the old keys can't read what is in the cloud any more. It must stop, and
//! leave the cloud as it is.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use tauri::Manager as _;
use tauri::ipc::Channel;

use super::scenarios_destinations::{destination, stage_one_file};
use super::scenarios_key_change::{
    FullCloud, change_test_password, recover_test_vault, recover_test_vault_with,
    rotate_test_key_file, set_up_test_recovery, undo_the_last_step, vault_header_in,
};
use crate::auth::ceremonies::test_support::*;
use crate::auth::{AuthenticationError, SessionManager, Tier};
use crate::crypto::KeyEncryptionKey;
use crate::storage::cloud::backup::{count_files_missing_from_backup, sync_to_destination};
use crate::storage::cloud::destination_session::{
    insert_destination_session, set_primary_destination,
};
use crate::storage::cloud::mock::MockCloudTransport;
use crate::storage::cloud::{
    CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME,
};
use crate::storage::{MetadataStore, SyncError};
use crate::ui::auth_commands::{
    change_password, recover_vault_from_cloud, rotate_key_file, setup_recovery,
};
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::sync_commands::{copy_vault_to_new_primary, pull_and_reconcile};
use crate::ui::types::DestinationSessionConfig;

/// Returns every file in the cloud with its contents.
pub(super) async fn contents_of(cloud: &MockCloudTransport) -> BTreeMap<String, Vec<u8>> {
    let directory = temp_dir();
    let path = directory.path().join("file");
    let mut contents = BTreeMap::new();
    for name in cloud.list_blobs("").await.expect("the cloud must answer") {
        cloud
            .download_blob(&name, &path)
            .await
            .expect("the file must be there");
        contents.insert(
            name,
            std::fs::read(&path).expect("the file must be readable"),
        );
    }
    contents
}

/// Checks that the cloud still has exactly these files.
pub(super) async fn assert_unchanged(
    cloud: &MockCloudTransport,
    before: &BTreeMap<String, Vec<u8>>,
) {
    let after = contents_of(cloud).await;
    let changed: Vec<&String> = before
        .keys()
        .chain(after.keys())
        .filter(|name| before.get(*name) != after.get(*name))
        .collect();
    assert!(changed.is_empty(), "changed in the cloud: {changed:?}");
}

/// Creates a vault on one device, syncs it, and fetches it on a second one.
pub(super) async fn create_vault_on_two_devices(tier: Tier) -> (VaultOnDisk, VaultOnDisk) {
    let first = create_vault_on_disk(tier).await;
    first
        .sync_with(&first.cloud)
        .await
        .expect("the first sync must work");
    let second = first.fetch_on_second_device().await;
    (first, second)
}

/// Puts exactly these files in the cloud.
pub(super) async fn restore(cloud: &MockCloudTransport, contents: &BTreeMap<String, Vec<u8>>) {
    let directory = temp_dir();
    let path = directory.path().join("file");
    for name in cloud.list_blobs("").await.expect("the cloud must answer") {
        cloud.delete_blob(&name).await.expect("it must be deleted");
    }
    for (name, bytes) in contents {
        std::fs::write(&path, bytes).expect("the file must be writable");
        cloud
            .upload_blob(&path, name)
            .await
            .expect("the file must be stored");
    }
}

/// What happens when a file is uploaded.
pub(super) enum Event {
    UploadFails,
    /// The file arrives, but the connection breaks before the cloud can say so.
    AnswerIsLost,
    /// Another device writes this to the cloud first.
    OtherDeviceSyncs(BTreeMap<String, Vec<u8>>),
}

/// A cloud where something happens when a file is uploaded to a path with `path_prefix`.
pub(super) struct CloudWithEvent {
    pub(super) cloud: MockCloudTransport,
    pub(super) path_prefix: &'static str,
    pub(super) event: Event,
}

#[async_trait]
impl CloudTransport for CloudWithEvent {
    async fn upload_blob(
        &self,
        local_path: &std::path::Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        if remote_path.starts_with(self.path_prefix) {
            match &self.event {
                Event::UploadFails => return Err(CloudTransportError::AuthenticationFailed),
                Event::AnswerIsLost => {
                    self.cloud.upload_blob(local_path, remote_path).await?;
                    return Err(CloudTransportError::AuthenticationFailed);
                }
                Event::OtherDeviceSyncs(contents) => restore(&self.cloud, contents).await,
            }
        }
        self.cloud.upload_blob(local_path, remote_path).await
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &std::path::Path,
    ) -> Result<(), CloudTransportError> {
        self.cloud.download_blob(remote_path, local_path).await
    }

    async fn delete_blob(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.delete_blob(remote_path).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        self.cloud.list_blobs(remote_prefix).await
    }
}

/// Syncs `outdated`, and checks that it is stopped and that the cloud stays as it is.
async fn assert_sync_is_stopped(outdated: &VaultOnDisk) {
    let before = contents_of(&outdated.cloud).await;
    let result = outdated.sync_with(&outdated.cloud).await;
    assert!(
        matches!(result, Err(SyncError::KeysChangedElsewhere)),
        "the sync must be stopped: {result:?}"
    );
    assert_unchanged(&outdated.cloud, &before).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_sync_is_stopped_after_a_password_change_on_another_device() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&first, &first.cloud, None)
        .await
        .expect("the password must change");

    assert_sync_is_stopped(&second).await;

    first
        .sync_with(&first.cloud)
        .await
        .expect("the device with the new password must still sync");
    assert_sync_is_stopped(&second).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_sync_is_stopped_after_a_key_file_change_on_another_device() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::Two).await;
    rotate_test_key_file(&first, &first.cloud)
        .await
        .1
        .expect("the key file must change");

    assert_sync_is_stopped(&second).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_sync_is_stopped_after_a_recovery_on_another_device() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let phrase = set_up_test_recovery(&first, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    first.session.lock().await;
    recover_test_vault(&first, &phrase, first.key_drive.join("unused.key"))
        .await
        .expect("the recovery must work");

    assert_sync_is_stopped(&second).await;
}

/// Changing the keys on the outdated device writes to the cloud too, and a new recovery phrase
/// replaces the header there.
#[tokio::test(flavor = "multi_thread")]
async fn test_key_changes_are_refused_after_a_key_change_on_another_device() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::Two).await;
    rotate_test_key_file(&first, &first.cloud)
        .await
        .1
        .expect("the key file must change");
    let in_cloud = contents_of(&first.cloud).await;
    let on_second = second.saved_header();

    let phrase = set_up_test_recovery(&second, TEST_PASSWORD).await;
    let (new_key_file, rotation) = rotate_test_key_file(&second, &second.cloud).await;

    for result in [phrase.map(|_| ()), rotation.map(|_| ())] {
        assert!(
            matches!(result, Err(AuthenticationError::KeysChangedElsewhere)),
            "the change must be refused: {result:?}"
        );
    }
    assert!(!new_key_file.exists(), "no key file may be left behind");
    assert_unchanged(&first.cloud, &in_cloud).await;
    assert_eq!(second.saved_header(), on_second);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_password_change_is_refused_after_a_password_change_on_another_device() {
    let _lock = ceremony_lock().await;
    let (outdated, other) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&other, &other.cloud, None)
        .await
        .expect("the password must change");
    let in_cloud = contents_of(&other.cloud).await;

    let result = change_test_password(&outdated, &outdated.cloud, None).await;

    assert!(
        matches!(result, Err(AuthenticationError::KeysChangedElsewhere)),
        "the change must be refused: {result:?}"
    );
    assert_unchanged(&other.cloud, &in_cloud).await;
    outdated.session.lock().await;
    outdated
        .unlock(TEST_PASSWORD, None)
        .await
        .expect("the old password must still open the vault here");
}

/// The recovery happens before the vault is open, so it can't be refused. It must leave the cloud
/// alone, and so must the sync that follows.
#[tokio::test(flavor = "multi_thread")]
async fn test_recovery_leaves_the_cloud_alone_after_a_password_change_on_another_device() {
    let _lock = ceremony_lock().await;
    let mut outdated = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&outdated, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    outdated.sync_with(&outdated.cloud).await.expect("sync");
    let other = outdated.fetch_on_second_device().await;
    change_test_password(&other, &other.cloud, None)
        .await
        .expect("the password must change");
    let in_cloud = contents_of(&other.cloud).await;

    outdated.session.lock().await;
    recover_test_vault(&outdated, &phrase, outdated.key_drive.join("unused.key"))
        .await
        .expect("the recovery must open the vault here");

    assert_unchanged(&other.cloud, &in_cloud).await;
    outdated.session = outdated
        .unlock(TEST_NEW_PASSWORD, None)
        .await
        .expect("the password from the recovery must open the vault");
    assert_eq!(cloud_needs_new_keys(&outdated.session).await, Some(true));
    assert_sync_is_stopped(&outdated).await;
}

/// The copy in the cloud is made before the upload is done. The device that fetches it must not be
/// told that the cloud still needs the new keys.
#[tokio::test(flavor = "multi_thread")]
async fn test_recovery_phrase_can_be_set_up_on_a_device_that_fetched_the_vault_after_a_key_change()
{
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::Two).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let (key_file, result) = rotate_test_key_file(&vault, &vault.cloud).await;
    result.expect("the key file must change");
    std::fs::rename(key_file, vault.key_file_path.as_ref().unwrap()).unwrap();

    let fetched = vault.fetch_on_second_device().await;

    assert_ne!(cloud_needs_new_keys(&fetched.session).await, Some(true));
    set_up_test_recovery(&fetched, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up without a sync first");
}

/// Both devices have a key change that the cloud should get. The first one to sync wins.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_is_stopped_when_both_devices_changed_the_password() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let full_cloud = FullCloud;
    change_test_password(&second, &full_cloud, None)
        .await
        .expect("the password must change while the upload fails");
    change_test_password(&first, &first.cloud, None)
        .await
        .expect("the password must change");

    assert_eq!(cloud_needs_new_keys(&second.session).await, Some(true));
    assert_sync_is_stopped(&second).await;
}

/// The device that changed the keys must still be able to repair the cloud.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_replaces_old_keys_after_changes_with_failed_uploads() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::Two).await;
    let full_cloud = FullCloud;
    for _ in 0..2 {
        let (key_file, result) = rotate_test_key_file(&first, &full_cloud).await;
        result.expect("the key file must change while the upload fails");
        std::fs::rename(key_file, first.key_file_path.as_ref().unwrap()).unwrap();
    }

    first
        .sync_with(&first.cloud)
        .await
        .expect("the sync must replace the old keys");

    assert_eq!(
        vault_header_in(&first.cloud).await.argon2_salt,
        first.saved_header().argon2_salt
    );
    assert_sync_is_stopped(&second).await;
}

/// If the repair of the cloud stops halfway, the header there has the new keys already. So the
/// other device is stopped, and the next sync finishes the repair. Nobody can fetch the vault until
/// then, so the other device must not be told to delete its copy.
#[tokio::test(flavor = "multi_thread")]
async fn test_repair_that_stops_halfway_keeps_the_old_device_out() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&first, &FullCloud, None)
        .await
        .expect("the password must change while the upload fails");
    let failing = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: MANIFEST_BACKUP_BLOB_NAME,
        event: Event::UploadFails,
    };
    let result = first.sync_with(&failing).await;
    assert!(
        matches!(result, Err(SyncError::PushManifestBackupFailed { .. })),
        "{result:?}"
    );

    let in_cloud = contents_of(&first.cloud).await;
    let sync = second.sync_with(&second.cloud).await;
    assert!(
        matches!(sync, Err(SyncError::KeyChangeUnfinishedElsewhere)),
        "{sync:?}"
    );
    let phrase = set_up_test_recovery(&second, TEST_PASSWORD).await;
    assert!(
        matches!(
            phrase,
            Err(AuthenticationError::KeyChangeUnfinishedElsewhere)
        ),
        "{phrase:?}"
    );
    assert_unchanged(&first.cloud, &in_cloud).await;

    first
        .sync_with(&first.cloud)
        .await
        .expect("the next sync must finish the repair");
    assert_sync_is_stopped(&second).await;
    first
        .sync_with(&first.cloud)
        .await
        .expect("the manifest must be readable again");
}

/// Uploading many files can take hours. The keys can change on another device meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_is_stopped_when_the_keys_change_during_the_upload() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    change_test_password(&first, &first.cloud, None)
        .await
        .expect("the password must change");
    let with_new_keys = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;
    let blob_name = add_waiting_file(&second).await;

    let result = second
        .sync_with(&CloudWithEvent {
            cloud: first.cloud.clone(),
            path_prefix: "vault/",
            event: Event::OtherDeviceSyncs(with_new_keys.clone()),
        })
        .await;

    assert!(
        matches!(result, Err(SyncError::KeysChangedElsewhere)),
        "{result:?}"
    );
    let mut expected = with_new_keys;
    let mut after = contents_of(&first.cloud).await;
    assert!(after.remove(&format!("vault/{blob_name}.blob")).is_some());
    expected.retain(|name, _| !name.starts_with("vault/"));
    assert!(after == expected, "only the new file may be added");
}

/// Adds a file that waits to be uploaded, and returns the name of its blob.
pub(super) async fn add_waiting_file(device: &VaultOnDisk) -> String {
    let store = device.open_store().await;
    let key_encryption_key = device
        .session
        .with_key_encryption_key(|key| KeyEncryptionKey::from_bytes(*key))
        .await
        .expect("the vault must be open");
    let pending = device.directory.join("staging").join("pending");
    std::fs::create_dir_all(&pending).expect("the folder must be created");
    let (node_id, _) = stage_one_file(&store, &key_encryption_key, &pending).await;
    let chunks = store.get_chunks(node_id).await.expect("the file is there");
    chunks[0].blob_name.clone()
}

/// Changes the password of `first`, and then syncs `second` with the old one. Its header must have been
/// deleted in the cloud by the user, who chose to keep that copy.
async fn keep_the_copy_with_the_old_password(first: &VaultOnDisk, second: &VaultOnDisk) {
    change_test_password(first, &first.cloud, None)
        .await
        .expect("the password must change");
    let header_was_deleted = first.cloud.delete_blob(VAULT_HEADER_BLOB_NAME).await;
    header_was_deleted.expect("the header must be deleted");
    add_waiting_file(second).await;
    second
        .sync_with(&second.cloud)
        .await
        .expect("the copy that the user chose must be uploaded");
}

/// The user can keep the copy with the old password. The device with the new one knows that password as
/// a replaced one, but the copy is newer than what it has seen.
#[tokio::test(flavor = "multi_thread")]
async fn test_copy_that_the_user_kept_is_not_replaced_by_the_device_with_the_new_password() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    keep_the_copy_with_the_old_password(&first, &second).await;
    let in_cloud = contents_of(&first.cloud).await;

    let recovery = set_up_test_recovery(&first, TEST_NEW_PASSWORD).await;
    assert!(
        matches!(recovery, Err(AuthenticationError::OldKeysSyncedElsewhere)),
        "{recovery:?}"
    );
    let sync = first.sync_with(&first.cloud).await;
    assert!(
        matches!(sync, Err(SyncError::OldKeysSyncedElsewhere)),
        "{sync:?}"
    );
    assert_unchanged(&first.cloud, &in_cloud).await;

    // The user can still choose the other copy.
    let header_was_deleted = first.cloud.delete_blob(VAULT_HEADER_BLOB_NAME).await;
    header_was_deleted.expect("the header must be deleted");
    first
        .sync_with(&first.cloud)
        .await
        .expect("the sync must replace the old keys");
    assert_sync_is_stopped(&second).await;
}

/// The keys change without a connection, and the other device syncs a new file before the change
/// reaches the cloud. That file isn't on the list of the first device.
#[tokio::test(flavor = "multi_thread")]
async fn test_files_synced_before_a_key_change_reaches_the_cloud_are_not_replaced() {
    let _lock = ceremony_lock().await;
    for with_phrase in [false, true] {
        let mut first = create_vault_on_disk(Tier::One).await;
        let phrase = set_up_test_recovery(&first, TEST_PASSWORD)
            .await
            .expect("the recovery phrase must be set up");
        first.sync_with(&first.cloud).await.expect("sync");
        let second = first.fetch_on_second_device().await;
        if with_phrase {
            first.session.lock().await;
            recover_test_vault_with(
                &first,
                &phrase,
                first.key_drive.join("unused.key"),
                &test_session_manager(),
                &FullCloud,
            )
            .await
            .expect("the phrase must open the vault");
            first.session = first
                .unlock(TEST_NEW_PASSWORD, None)
                .await
                .expect("the vault must open");
        } else {
            change_test_password(&first, &FullCloud, None)
                .await
                .expect("the password must change while the upload fails");
        }
        add_waiting_file(&second).await;
        second
            .sync_with(&second.cloud)
            .await
            .expect("the other device doesn't know about the change yet");
        let in_cloud = contents_of(&first.cloud).await;

        let result = first.sync_with(&first.cloud).await;

        assert!(
            matches!(result, Err(SyncError::OldKeysSyncedElsewhere)),
            "with_phrase={with_phrase}: {result:?}"
        );
        assert_unchanged(&first.cloud, &in_cloud).await;
    }
}

/// New keys replace the list of files in the cloud. A file that this device doesn't know yet would no
/// longer be on it.
#[tokio::test(flavor = "multi_thread")]
async fn test_key_changes_are_refused_when_the_cloud_has_newer_files() {
    let _lock = ceremony_lock().await;
    for tier in [Tier::One, Tier::Two] {
        let (first, second) = create_vault_on_two_devices(tier).await;
        add_waiting_file(&first).await;
        first.sync_with(&first.cloud).await.expect("sync");
        let in_cloud = contents_of(&first.cloud).await;
        let on_second = second.saved_header();

        let result = if tier == Tier::One {
            change_test_password(&second, &second.cloud, None).await
        } else {
            rotate_test_key_file(&second, &second.cloud).await.1
        };

        assert!(
            matches!(result, Err(AuthenticationError::CloudHasNewerFiles)),
            "{tier:?}: {result:?}"
        );
        assert_unchanged(&first.cloud, &in_cloud).await;
        assert_eq!(second.saved_header(), on_second);
    }
}

/// Setting up a recovery phrase only sends the header. After the user has deleted the one in the cloud,
/// it would not fit the rest there, and the phrase could not open it.
#[tokio::test(flavor = "multi_thread")]
async fn test_no_recovery_phrase_is_given_out_for_a_copy_with_other_keys() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&second, &second.cloud, None)
        .await
        .expect("the password must change");
    let header_was_deleted = first.cloud.delete_blob(VAULT_HEADER_BLOB_NAME).await;
    header_was_deleted.expect("the header must be deleted");
    let in_cloud = contents_of(&first.cloud).await;

    let recovery = set_up_test_recovery(&first, TEST_PASSWORD).await;

    assert!(
        matches!(recovery, Err(AuthenticationError::SyncNeeded)),
        "{recovery:?}"
    );
    assert_unchanged(&first.cloud, &in_cloud).await;
    first.sync_with(&first.cloud).await.expect("sync");
    set_up_test_recovery(&first, TEST_PASSWORD)
        .await
        .expect("after a sync the phrase must be given out");
}

/// Version 0.1.10 could send the files after a recovery, but not the header. The app can't tell that
/// from a change on another device, so the user must have a way out.
#[tokio::test(flavor = "multi_thread")]
async fn test_unfinished_change_of_an_older_version_can_be_repaired_by_the_user() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let old_header = contents_of(&vault.cloud)
        .await
        .remove(VAULT_HEADER_BLOB_NAME)
        .unwrap();
    change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must change");
    forget_replaced_salts(&vault).await;
    let mut in_cloud = contents_of(&vault.cloud).await;
    in_cloud.insert(VAULT_HEADER_BLOB_NAME.to_owned(), old_header);
    restore(&vault.cloud, &in_cloud).await;

    let result = vault.sync_with(&vault.cloud).await.unwrap_err();

    assert!(
        matches!(result, SyncError::KeyChangeUnfinishedElsewhere),
        "{result:?}"
    );
    assert!(
        IpcError::from(result)
            .to_string()
            .contains("Only if that doesn't work: delete vault-header.json"),
    );
    let header_was_deleted = vault.cloud.delete_blob(VAULT_HEADER_BLOB_NAME).await;
    header_was_deleted.expect("the header must be deleted");
    vault.sync_with(&vault.cloud).await.expect("sync");
    assert_eq!(
        vault_header_in(&vault.cloud).await.argon2_salt,
        vault.saved_header().argon2_salt
    );
}

/// A backup is normally older than the storage of the vault. If the user makes it the new storage,
/// it isn't the copy that this device saw last, and its old keys must still be replaced.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_with_old_keys_can_become_the_storage() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must change");

    let store = vault.open_store().await;
    insert_destination_session(&store, &destination("backup", false))
        .await
        .expect("the backup must be saved");
    set_primary_destination(&store, "backup")
        .await
        .expect("the backup must become the storage");
    vault
        .sync_with(&backup)
        .await
        .expect("the old keys in the backup must be replaced");

    assert_eq!(
        vault_header_in(&backup).await.argon2_salt,
        vault.saved_header().argon2_salt
    );
}

/// After an interrupted repair, the cloud has a new header, and the manifest that fits it is still
/// beside the old one. A recovery phrase that is set up then must open that copy.
#[tokio::test(flavor = "multi_thread")]
async fn test_recovery_phrase_from_after_an_interrupted_repair_opens_the_copy_in_the_cloud() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    let blob_name = add_waiting_file(&vault).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    change_test_password(&vault, &FullCloud, None)
        .await
        .expect("the password must change while the upload fails");
    let failing = CloudWithEvent {
        cloud: vault.cloud.clone(),
        path_prefix: MANIFEST_BACKUP_BLOB_NAME,
        event: Event::UploadFails,
    };
    let result = vault.sync_with(&failing).await;
    assert!(
        matches!(result, Err(SyncError::PushManifestBackupFailed { .. })),
        "{result:?}"
    );

    let phrase = set_up_test_recovery(&vault, TEST_NEW_PASSWORD)
        .await
        .expect("the phrase must be given out");

    vault.session.lock().await;
    let mut recovered = vault;
    recovered.session = test_session_manager();
    // The computer is lost, so the recovery fetches the vault from the cloud.
    std::fs::remove_file(&recovered.vault_db_path).expect("the database must be removed");
    recover_test_vault_with(
        &recovered,
        &phrase,
        recovered.key_drive.join("unused.key"),
        &recovered.session,
        &recovered.cloud,
    )
    .await
    .expect("the phrase must open the copy in the cloud");
    let store = recovered.open_store().await;
    let blobs = store.list_sync_chunks().await.expect("the list");
    assert!(blobs.iter().any(|blob| blob.blob_name == blob_name));
    assert_eq!(cloud_needs_new_keys(&recovered.session).await, Some(false));
    recovered
        .sync_with(&recovered.cloud)
        .await
        .expect("the cloud must have the keys from the recovery");
}

/// Versions up to 0.1.10 didn't save the old salt. So the app can't tell if the keys in the cloud are
/// older or newer, and stops. If the user deletes the header in the cloud, the vault here replaces
/// what is there.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_after_a_key_change_in_an_older_version_lets_the_user_choose() {
    let _lock = ceremony_lock().await;
    let (vault, outdated) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&vault, &FullCloud, None)
        .await
        .expect("the password must change while the upload fails");
    forget_replaced_salts(&vault).await;
    let blob_name = add_waiting_file(&vault).await;

    assert_sync_is_stopped(&vault).await;
    vault
        .cloud
        .delete_blob(VAULT_HEADER_BLOB_NAME)
        .await
        .expect("the header must be deleted");
    vault
        .sync_with(&vault.cloud)
        .await
        .expect("the sync must replace the old keys");

    assert_eq!(
        vault_header_in(&vault.cloud).await.argon2_salt,
        vault.saved_header().argon2_salt
    );
    let in_cloud = contents_of(&vault.cloud).await;
    assert!(in_cloud.contains_key(&format!("vault/{blob_name}.blob")));
    assert_sync_is_stopped(&outdated).await;
    vault
        .sync_with(&vault.cloud)
        .await
        .expect("the manifest must be readable again");
}

/// Leaves the database as versions up to 0.1.10 did after a key change.
async fn forget_replaced_salts(vault: &VaultOnDisk) {
    let connection = crate::storage::sqlcipher::open_sqlcipher(
        &vault.vault_db_path,
        &vault.sqlcipher_key().await,
    )
    .expect("the database must open");
    let removed = connection
        .execute(
            "DELETE FROM manifest_meta WHERE key = 'replaced_argon2_salts'",
            [],
        )
        .expect("the row must be removed");
    assert_eq!(removed, 1);
}

/// Copies the vault to a backup.
pub(super) async fn back_up(
    device: &VaultOnDisk,
    backup: &dyn CloudTransport,
) -> Result<u32, SyncError> {
    let staging = device.directory.join("staging");
    sync_to_destination(
        "backup",
        &HashSet::new(),
        backup,
        &device.cloud,
        &*device.open_store().await,
        &device.vault_db_path,
        &device.sqlcipher_key().await,
        &device.manifest_key().await,
        &device.vault_id,
        &device.saved_header(),
        &staging,
        &staging,
        true,
        &|_, _, _| {},
    )
    .await
    .map(|counts| counts.failed)
}

#[tokio::test(flavor = "multi_thread")]
async fn test_backup_gets_new_keys_but_not_old_ones() {
    let _lock = ceremony_lock().await;
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&first, &backup).await.expect("first backup"), 0);
    change_test_password(&first, &first.cloud, None)
        .await
        .expect("the password must change");

    assert_eq!(
        back_up(&first, &backup)
            .await
            .expect("the new keys must replace the old ones"),
        0
    );
    let in_backup = contents_of(&backup).await;
    let result = back_up(&second, &backup).await;

    assert!(
        matches!(result, Err(SyncError::BackupHasUnknownKeys)),
        "{result:?}"
    );
    assert_unchanged(&backup, &in_backup).await;
    assert_eq!(
        second
            .open_store()
            .await
            .get_backup_failure_counts()
            .await
            .unwrap(),
        [("backup".to_owned(), 1)],
        "the refused backup must not be shown as in sync"
    );
    assert_eq!(
        vault_header_in(&backup).await.argon2_salt,
        first.saved_header().argon2_salt
    );

    // The user can choose to replace it, without copying every file again.
    backup.delete_blob(VAULT_HEADER_BLOB_NAME).await.unwrap();
    assert_eq!(back_up(&second, &backup).await.expect("backup"), 0);
    assert_eq!(
        vault_header_in(&backup).await.argon2_salt,
        second.saved_header().argon2_salt
    );
    assert!(
        second
            .open_store()
            .await
            .get_backup_failure_counts()
            .await
            .unwrap()
            .is_empty()
    );
}

/// "Pull latest" can't read the cloud either, so it must say the same as a sync.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_after_a_password_change_on_another_device_says_so() {
    let _lock = ceremony_lock().await;
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&second, &second.cloud, None)
        .await
        .expect("the password must change");
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut first.session,
        test_session_manager(),
    ));
    state
        .swap_cloud_transport(Arc::new(first.cloud.clone()))
        .await;
    let app = tauri::test::mock_app();
    app.manage(state);

    let result = pull_and_reconcile(Channel::new(|_| Ok(())), app.state()).await;

    assert!(
        matches!(&result, Err(IpcError::InvalidInput(message))
            if message.starts_with("The cloud has this vault with another password or key file")),
        "{result:?}"
    );
}

/// A folder with unknown keys can be an old backup. The vault on this computer is then the good
/// one, so the user must not be told to delete it.
#[tokio::test(flavor = "multi_thread")]
async fn test_move_to_a_folder_with_unknown_keys_is_refused_as_a_backup() {
    let _lock = ceremony_lock().await;
    let (vault, other) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&other, &other.cloud, None)
        .await
        .expect("the password must change");
    let folder = other.cloud.clone();
    let before = contents_of(&folder).await;
    let staging = vault.directory.join("staging");

    let moved = copy_vault_to_new_primary(
        &MockCloudTransport::new(),
        &folder,
        &*vault.open_store().await,
        &[],
        &vault.vault_db_path,
        &vault.sqlcipher_key().await,
        &vault.manifest_key().await,
        &vault.vault_id,
        &vault.saved_header(),
        &staging,
        &Channel::new(|_| Ok(())),
    )
    .await;

    assert!(
        matches!(&moved, Err(IpcError::InvalidInput(message))
            if message.starts_with("A backup has this vault with another password")),
        "{moved:?}"
    );
    let missing_files = count_files_missing_from_backup(
        &*vault.open_store().await,
        &staging,
        &folder,
        &vault.saved_header(),
    )
    .await;
    assert!(
        matches!(missing_files, Err(SyncError::BackupHasUnknownKeys)),
        "it may not become the primary storage either: {missing_files:?}"
    );
    assert_unchanged(&folder, &before).await;
}

/// An older version could stop after the database had its new keys, but before the new header was in
/// place. Opening the vault finishes that change, and the next sync must repair the cloud.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_repairs_the_cloud_after_an_interrupted_change_in_an_older_version() {
    let _lock = ceremony_lock().await;
    for with_phrase in [false, true] {
        let mut vault = create_vault_on_disk(Tier::One).await;
        let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
            .await
            .expect("the recovery phrase must be set up");
        vault.sync_with(&vault.cloud).await.expect("sync");
        let old_header = vault.saved_header();
        change_test_password(&vault, &FullCloud, Some(phrase.as_bytes()))
            .await
            .expect("the password must change while the upload fails");
        forget_replaced_salts(&vault).await;
        undo_the_last_step(&vault, &old_header).await;
        vault.session.lock().await;

        if with_phrase {
            recover_test_vault(&vault, &phrase, vault.key_drive.join("unused.key"))
                .await
                .expect("the phrase must open the vault");
        }
        vault.session = vault
            .unlock(TEST_NEW_PASSWORD, None)
            .await
            .expect("the vault must open");
        vault
            .sync_with(&vault.cloud)
            .await
            .expect("the sync must replace the old keys");

        assert_eq!(
            vault_header_in(&vault.cloud).await.argon2_salt,
            vault.saved_header().argon2_salt
        );
    }
}

/// After the user has deleted the header in the cloud, another device would take the folder for an
/// empty one. Uploading the files can take hours, so the new header must be there before that.
#[tokio::test(flavor = "multi_thread")]
async fn test_deleted_header_is_replaced_before_the_files_are_uploaded() {
    let _lock = ceremony_lock().await;
    let (vault, outdated) = create_vault_on_two_devices(Tier::One).await;
    change_test_password(&vault, &FullCloud, None)
        .await
        .expect("the password must change while the upload fails");
    forget_replaced_salts(&vault).await;
    add_waiting_file(&vault).await;
    let header_was_deleted = vault.cloud.delete_blob(VAULT_HEADER_BLOB_NAME).await;
    header_was_deleted.expect("the header must be deleted");

    let failing = CloudWithEvent {
        cloud: vault.cloud.clone(),
        path_prefix: "vault/",
        event: Event::UploadFails,
    };
    let result = vault.sync_with(&failing).await;
    assert!(
        matches!(result, Err(SyncError::PushUploadFailed { .. })),
        "{result:?}"
    );

    let result = outdated.sync_with(&outdated.cloud).await;
    assert!(
        matches!(result, Err(SyncError::KeyChangeUnfinishedElsewhere)),
        "{result:?}"
    );
}

/// A cloud that checks, at every upload, if the vault has noted that the cloud needs the new keys.
struct CloudThatChecksTheNote<'a> {
    cloud: &'a MockCloudTransport,
    session: &'a SessionManager,
    noted: tokio::sync::Mutex<Vec<Option<bool>>>,
}

#[async_trait]
impl CloudTransport for CloudThatChecksTheNote<'_> {
    async fn upload_blob(
        &self,
        local_path: &std::path::Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        let noted = cloud_needs_new_keys(self.session).await;
        self.noted.lock().await.push(noted);
        self.cloud.upload_blob(local_path, remote_path).await
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &std::path::Path,
    ) -> Result<(), CloudTransportError> {
        self.cloud.download_blob(remote_path, local_path).await
    }

    async fn delete_blob(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.delete_blob(remote_path).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        self.cloud.list_blobs(remote_prefix).await
    }
}

/// The upload of new keys can stop halfway, for example when the vault is locked or the app closes.
/// Afterwards it is too late to note that, so the vault must know it before the upload begins.
#[tokio::test(flavor = "multi_thread")]
async fn test_key_changes_are_noted_before_they_are_uploaded() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    let cloud = |session| CloudThatChecksTheNote {
        cloud: &vault.cloud,
        session,
        noted: tokio::sync::Mutex::default(),
    };

    let password_change = cloud(&vault.session);
    change_test_password(&vault, &password_change, Some(phrase.as_bytes()))
        .await
        .expect("the password must change");
    assert_eq!(*password_change.noted.lock().await, [Some(true); 3]);
    assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(false));

    vault.session.lock().await;
    let session = test_session_manager();
    let recovery = cloud(&session);
    recover_test_vault_with(
        &vault,
        &phrase,
        vault.key_drive.join("unused.key"),
        &session,
        &recovery,
    )
    .await
    .expect("the recovery must work");
    assert_eq!(*recovery.noted.lock().await, [Some(true); 3]);
    assert_eq!(cloud_needs_new_keys(&session).await, Some(false));
}

/// The app tells the user to fetch the vault again after a key change on another device. That must
/// also work for a folder or drive, which has no login. There is no rclone here, so the command stops
/// when it connects.
#[tokio::test(flavor = "multi_thread")]
async fn test_vault_in_a_folder_can_be_fetched_with_the_password() {
    let _lock = ceremony_lock().await;
    let folder = temp_dir();
    for destination_type in ["local_path", "external_drive"] {
        let app = tauri::test::mock_app();
        app.manage(AppState::construct_default());

        let result = recover_vault_from_cloud(
            "correct horse battery staple".to_owned(),
            None,
            None,
            DestinationSessionConfig {
                label: "recovery".to_owned(),
                destination_type: destination_type.to_owned(),
                provider: String::new(),
                bucket: String::new(),
                region: String::new(),
                endpoint: String::new(),
                path_prefix: folder.path().to_string_lossy().into_owned(),
                rclone_config_blob: String::new(),
                is_primary: true,
                backup_mode: None,
            },
            Channel::new(|_| Ok(())),
            app.state(),
        )
        .await;

        assert!(
            matches!(result, Err(IpcError::CloudError(_) | IpcError::NotFound(_))),
            "a folder needs no login: {:?}",
            result.err()
        );
    }
}

/// A sync that started with the old keys finishes with them. A key change in between would leave the
/// cloud with a copy that the vault doesn't know.
#[tokio::test(flavor = "multi_thread")]
async fn test_keys_and_recovery_phrase_can_not_change_during_a_sync() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::Two).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let in_cloud = contents_of(&vault.cloud).await;
    let header = vault.saved_header();
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut vault.session,
        test_session_manager(),
    ));
    state
        .swap_cloud_transport(Arc::new(vault.cloud.clone()))
        .await;
    let app = tauri::test::mock_app();
    app.manage(state);
    let password = || String::from_utf8(TEST_PASSWORD.to_vec()).unwrap();
    let new_password = String::from_utf8(TEST_NEW_PASSWORD.to_vec()).unwrap();
    let key_file = vault.key_file_path.clone().unwrap();

    let state = app.state::<AppState>();
    let sync_is_running = state.sync_mutex.lock().await;
    let results = [
        change_password(
            password(),
            new_password,
            None,
            Some(key_file.clone()),
            app.state(),
        )
        .await
        .map(|_| ()),
        rotate_key_file(
            password(),
            key_file.clone(),
            vault.directory.join("new-key-file"),
            None,
            app.state(),
        )
        .await
        .map(|_| ()),
        setup_recovery(password(), Some(key_file), app.state())
            .await
            .map(|_| ()),
    ];
    drop(sync_is_running);

    for result in results {
        assert!(
            matches!(&result, Err(IpcError::InvalidInput(message))
                if message.starts_with("A sync is running")),
            "{result:?}"
        );
    }
    assert_unchanged(&vault.cloud, &in_cloud).await;
    assert_eq!(vault.saved_header(), header);
}

/// After a recovery from a backup, the storage of the vault can still have the old keys, and files that
/// the backup didn't have. There is no other device then, so the message must not claim that.
#[tokio::test(flavor = "multi_thread")]
async fn test_recovery_from_a_backup_does_not_replace_the_storage_without_asking() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    vault.sync_with(&vault.cloud).await.expect("sync");
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    let in_cloud = contents_of(&vault.cloud).await;
    vault.session.lock().await;
    let mut recovered = vault;
    recovered.session = test_session_manager();
    // The vault isn't on the computer any more, so the recovery fetches it from the backup.
    std::fs::remove_file(&recovered.vault_db_path).expect("the database must be removed");
    recover_test_vault_with(
        &recovered,
        &phrase,
        recovered.key_drive.join("unused.key"),
        &recovered.session,
        &backup,
    )
    .await
    .expect("the recovery must work");

    let result = recovered.sync_with(&recovered.cloud).await.unwrap_err();

    assert!(
        matches!(result, SyncError::OldKeysSyncedElsewhere),
        "{result:?}"
    );
    assert!(
        IpcError::from(result)
            .to_string()
            .contains("The cloud has another copy of this vault, with your old password"),
    );
    assert_unchanged(&recovered.cloud, &in_cloud).await;
}

/// The vault only forgets which copy it saw last when it really gets another storage. Otherwise a sync
/// could replace a copy that another device has synced.
#[tokio::test(flavor = "multi_thread")]
async fn test_failed_change_of_the_storage_keeps_the_last_seen_copy() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let store = vault.open_store().await;
    let last_seen = store.get_meta("last_seen_manifest").await.unwrap();
    assert!(last_seen.is_some());

    insert_destination_session(&store, &destination("storage", true))
        .await
        .expect("the storage must be saved");

    let failed_change = set_primary_destination(&store, "removed").await;
    let same_storage = set_primary_destination(&store, "storage").await;

    assert!(failed_change.is_err() && same_storage.is_ok());
    assert_eq!(
        store.get_meta("last_seen_manifest").await.unwrap(),
        last_seen
    );
}
