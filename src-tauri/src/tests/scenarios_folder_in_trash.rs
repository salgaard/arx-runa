//! Scenario tests: uploads that give no error, but that the storage doesn't show. On Google Drive, that
//! happens when the vault's folder was put in the trash while rclone was running (rule C6 of Decision-015).

use std::collections::BTreeMap;

use crate::auth::Tier;
use crate::auth::ceremonies::test_support::*;
use crate::storage::cloud::destination_session::{
    insert_destination_session, set_primary_destination,
};
use crate::storage::cloud::manifest_backup::ManifestBackupSyncError;
use crate::storage::cloud::mock::MockCloudTransport;
use crate::storage::cloud::{
    CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME,
};
use crate::storage::{MetadataStore, SyncError};
use crate::tests::scenarios_destinations::destination;
use crate::tests::scenarios_key_change::change_test_password;
use crate::tests::scenarios_two_devices::{
    CloudWithEvent, Event, add_waiting_file, assert_unchanged, contents_of,
    create_vault_on_two_devices, restore,
};
use crate::ui::error::IpcError;

/// Returns when the vault was synced, as far as it knows.
async fn last_synced_at(vault: &VaultOnDisk) -> Option<String> {
    let store = vault.open_store().await;
    store.get_meta("last_synced_at").await.unwrap()
}

/// Otherwise the file would be gone when the provider empties the trash.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_stays_on_this_computer_until_the_storage_shows_it() {
    let vault = create_vault_on_disk(Tier::One).await;
    let blob_name = add_waiting_file(&vault).await;
    let on_this_computer = vault
        .directory
        .join(format!("staging/pending/{blob_name}.blob"));
    let remote_path = format!("vault/{blob_name}.blob");

    vault.cloud.lose_uploads_to(Some("")).await;
    let result = vault.sync_with(&vault.cloud).await;

    assert!(
        matches!(
            &result,
            Err(SyncError::PushUploadFailed {
                source: CloudTransportError::UploadMissing
            })
        ),
        "{result:?}"
    );
    assert!(on_this_computer.exists(), "the only copy must stay");
    assert_eq!(last_synced_at(&vault).await, None);
    let message = IpcError::from(result.unwrap_err()).to_string();
    for expected in ["still on this computer", "sync again"] {
        assert!(message.contains(expected), "{message}");
    }

    vault.cloud.lose_uploads_to(None).await;
    vault.sync_with(&vault.cloud).await.expect("the next sync");
    assert!(contents_of(&vault.cloud).await.contains_key(&remote_path));
    assert!(!on_this_computer.exists());
}

/// A new name or a deleted file only changes the list, so there are no files to look for.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_is_not_done_until_the_storage_shows_the_list() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("the first sync");
    let store = vault.open_store().await;
    store.set_meta("last_synced_at", "1").await.unwrap();
    let before = contents_of(&vault.cloud).await;

    vault.cloud.lose_uploads_to(Some("")).await;
    let result = vault.sync_with(&vault.cloud).await;

    assert!(
        matches!(
            &result,
            Err(SyncError::PushManifestBackupFailed {
                source: ManifestBackupSyncError::Transport(CloudTransportError::UploadMissing)
            })
        ),
        "{result:?}"
    );
    assert_unchanged(&vault.cloud, &before).await;
    assert_eq!(last_synced_at(&vault).await.as_deref(), Some("1"));
    let message = IpcError::from(result.unwrap_err()).to_string();
    assert!(message.contains("still on this computer"), "{message}");

    vault.cloud.lose_uploads_to(None).await;
    vault.sync_with(&vault.cloud).await.expect("the next sync");
    let after = contents_of(&vault.cloud).await;
    assert_ne!(
        after[MANIFEST_BACKUP_BLOB_NAME],
        before[MANIFEST_BACKUP_BLOB_NAME]
    );
}

/// The user must be told that the cloud still has the old password.
#[tokio::test(flavor = "multi_thread")]
async fn test_new_password_is_not_in_the_cloud_until_the_storage_shows_it() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("the first sync");

    vault.cloud.lose_uploads_to(Some("")).await;
    let cloud_has_new_keys = change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must change on this computer");

    assert!(!cloud_has_new_keys);
    assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(true));

    vault.cloud.lose_uploads_to(None).await;
    vault.sync_with(&vault.cloud).await.expect("the next sync");
    assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(false));
}

/// Some providers need a moment until they show a new file. That isn't a failure.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_looks_again_when_the_storage_is_slow_to_show_a_file() {
    let vault = create_vault_on_disk(Tier::One).await;
    let blob_name = add_waiting_file(&vault).await;
    vault.cloud.show_nothing_for(2);

    vault.sync_with(&vault.cloud).await.expect("the sync");

    let blobs = vault.cloud.list_blobs("vault/").await.unwrap();
    assert_eq!(blobs, [format!("vault/{blob_name}.blob")]);
}

/// Nothing locks the cloud, so another device can send its list just after this one. The sync must not say
/// that it worked then, and the next one must find the other list.
#[tokio::test(flavor = "multi_thread")]
async fn test_list_that_another_device_replaces_at_once_is_not_taken_for_a_synced_one() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    let blob_name = add_waiting_file(&second).await;
    second.sync_with(&second.cloud).await.expect("sync");
    let of_second = contents_of(&second.cloud).await;
    restore(&first.cloud, &before).await;
    let cloud = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: MANIFEST_BACKUP_BLOB_NAME,
        event: Event::OtherDeviceSyncsAfterwards(of_second),
    };

    let result = first.sync_with(&cloud).await;

    assert!(
        matches!(result, Err(SyncError::PushManifestBackupFailed { .. })),
        "{result:?}"
    );
    let result = first.sync_with(&first.cloud).await;
    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    let blob_path = format!("vault/{blob_name}.blob");
    assert!(contents_of(&first.cloud).await.contains_key(&blob_path));
}

/// A cloud where the folder of the vault goes into the trash just before a file is uploaded to a path with
/// this prefix. rclone then makes a new, empty folder.
fn folder_goes_at(vault: &VaultOnDisk, path_prefix: &'static str) -> CloudWithEvent {
    CloudWithEvent {
        cloud: vault.cloud.clone(),
        path_prefix,
        event: Event::OtherDeviceSyncs(BTreeMap::new()),
    }
}

fn waits_here(vault: &VaultOnDisk, blob_name: &str) -> bool {
    let pending = vault.directory.join("staging/pending");
    pending.join(format!("{blob_name}.blob")).exists()
}

/// Returns a vault with a file that was synced, what the storage has then, and a new file that waits.
async fn synced_vault_with_a_new_file() -> (VaultOnDisk, BTreeMap<String, Vec<u8>>, String) {
    let vault = create_vault_on_disk(Tier::One).await;
    add_waiting_file(&vault).await;
    vault.sync_with(&vault.cloud).await.expect("the first sync");
    let store = vault.open_store().await;
    store.set_meta("last_synced_at", "1").await.unwrap();
    let synced = contents_of(&vault.cloud).await;
    let blob_name = add_waiting_file(&vault).await;
    (vault, synced, blob_name)
}

/// Syncs, and checks that the app says that the files are gone, and keeps the new file.
async fn assert_sync_finds_an_emptied_storage(
    vault: &VaultOnDisk,
    cloud: &dyn CloudTransport,
    new_file: &str,
) {
    let result = vault.sync_with(cloud).await;

    let message = IpcError::from(result.expect_err("the older file is gone")).to_string();
    for expected in [
        "no longer in its storage",
        "still on this computer",
        "trash",
        "your backup",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert!(waits_here(vault, new_file), "the only copy must stay");
    assert_eq!(last_synced_at(vault).await.as_deref(), Some("1"));
}

/// The user is told to delete the new folder. So the app may never use it, however often they sync before
/// that: its files must still be on this computer.
#[tokio::test(flavor = "multi_thread")]
async fn test_no_sync_uses_a_new_folder_in_place_of_the_one_in_the_trash() {
    let (vault, synced, new_file) = synced_vault_with_a_new_file().await;
    let cloud = folder_goes_at(&vault, "vault/");
    assert_sync_finds_an_emptied_storage(&vault, &cloud, &new_file).await;
    let new_folder = contents_of(&vault.cloud).await;
    for _ in 0..2 {
        assert_sync_finds_an_emptied_storage(&vault, &vault.cloud, &new_file).await;
        assert_unchanged(&vault.cloud, &new_folder).await;
    }

    restore(&vault.cloud, &synced).await;
    vault.sync_with(&vault.cloud).await.expect("the next sync");

    assert_eq!(vault.cloud.list_blobs("vault/").await.unwrap().len(), 2);
    assert!(!waits_here(&vault, &new_file));
}

/// The new keys are sent first, and they may not make the new folder look like the vault's.
#[tokio::test(flavor = "multi_thread")]
async fn test_folder_that_goes_while_new_keys_are_sent_is_noticed() {
    let (vault, synced, new_file) = synced_vault_with_a_new_file().await;
    vault.cloud.lose_uploads_to(Some("")).await;
    let change = change_test_password(&vault, &vault.cloud, None).await;
    assert!(!change.expect("the password must change"));
    vault.cloud.lose_uploads_to(None).await;

    let cloud = folder_goes_at(&vault, "manifest/manifest-backup-");
    assert_sync_finds_an_emptied_storage(&vault, &cloud, &new_file).await;
    let new_folder = contents_of(&vault.cloud).await;
    assert!(!new_folder.contains_key(VAULT_HEADER_BLOB_NAME));
    assert_sync_finds_an_emptied_storage(&vault, &vault.cloud, &new_file).await;

    restore(&vault.cloud, &synced).await;
    vault.sync_with(&vault.cloud).await.expect("the next sync");
    assert_eq!(vault.cloud.list_blobs("vault/").await.unwrap().len(), 2);
}

/// Somebody can delete only the list or the header. The files are still there, so the next sync repairs it.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_replaces_a_list_or_header_that_was_deleted() {
    for deleted in [MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME] {
        let (vault, _, new_file) = synced_vault_with_a_new_file().await;
        vault.cloud.delete_for_good(deleted).await.unwrap();

        vault.sync_with(&vault.cloud).await.expect("the sync");

        assert!(contents_of(&vault.cloud).await.contains_key(deleted));
        assert_eq!(vault.cloud.list_blobs("vault/").await.unwrap().len(), 2);
        assert!(!waits_here(&vault, &new_file));
    }
}

/// Nobody knows what the folder in the trash has, so it can't be checked if a new list would lose something.
#[tokio::test(flavor = "multi_thread")]
async fn test_password_does_not_change_while_the_storage_is_emptied() {
    let (vault, synced, _) = synced_vault_with_a_new_file().await;
    let header = vault.saved_header();
    restore(&vault.cloud, &BTreeMap::new()).await;

    let result = change_test_password(&vault, &vault.cloud, None).await;

    let message = IpcError::from(result.expect_err("the storage is empty")).to_string();
    assert!(message.contains("no longer in its storage"), "{message}");
    assert_eq!(vault.saved_header(), header);
    assert_unchanged(&vault.cloud, &BTreeMap::new()).await;

    restore(&vault.cloud, &synced).await;
    let change = change_test_password(&vault, &vault.cloud, None).await;
    assert!(change.expect("the password must change"));
}

/// If the files are gone for good, the user chooses another folder. Then the sync must work again.
#[tokio::test(flavor = "multi_thread")]
async fn test_another_storage_can_replace_an_emptied_one() {
    let (vault, _, new_file) = synced_vault_with_a_new_file().await;
    restore(&vault.cloud, &BTreeMap::new()).await;
    assert_sync_finds_an_emptied_storage(&vault, &vault.cloud, &new_file).await;

    let store = vault.open_store().await;
    for (name, is_primary) in [("emptied", true), ("new", false)] {
        insert_destination_session(&store, &destination(name, is_primary))
            .await
            .expect("the storage must be saved");
    }
    set_primary_destination(&store, "new")
        .await
        .expect("the new folder must become the storage");
    let new_storage = MockCloudTransport::new();
    for _ in 0..2 {
        vault.sync_with(&new_storage).await.expect("the sync");
    }

    let blobs = new_storage.list_blobs("vault/").await.unwrap();
    assert_eq!(blobs, [format!("vault/{new_file}.blob")]);
}

/// The upload of a large vault takes hours. The files that were sent before the folder went into the trash
/// aren't in the new one. Nothing was synced before, so the next sync can use that folder.
#[tokio::test(flavor = "multi_thread")]
async fn test_folder_that_goes_during_the_first_sync_takes_no_file_along() {
    let vault = create_vault_on_disk(Tier::One).await;
    let mut new_files = Vec::new();
    // Four are sent at the same time, so the fifth goes after another one has arrived.
    for _ in 0..5 {
        new_files.push(add_waiting_file(&vault).await);
    }

    let result = vault.sync_with(&folder_goes_at(&vault, "vault/")).await;

    let message = IpcError::from(result.expect_err("files are missing")).to_string();
    assert!(message.contains("still on this computer"), "{message}");
    assert!(new_files.iter().all(|file| waits_here(&vault, file)));
    let lists = vault.cloud.list_blobs("manifest/").await.unwrap();
    assert!(lists.is_empty(), "no list may name files that aren't there");

    vault.sync_with(&vault.cloud).await.expect("the next sync");
    assert_eq!(vault.cloud.list_blobs("vault/").await.unwrap().len(), 5);
}
